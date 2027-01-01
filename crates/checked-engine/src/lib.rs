#![cfg(windows)]
//! Checked native engine owner for a dedicated Rust MTA worker. No capture
//! starts automatically. Renderer requests pass through trusted CaptureGate.
pub mod gate;
pub mod native_ui;
#[cfg(feature="generated-preview-fixture")]
#[doc(hidden)]
pub mod generated_preview_fixture;
mod preview;
mod shim_integrity;
pub use preview::PreviewTicket;
pub use gate::{CaptureGate,EngineCommand};
use libloading::os::windows::{Library,LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,LOAD_LIBRARY_SEARCH_SYSTEM32};
use serde_json::Value;
use std::{
 collections::VecDeque,ffi::{CStr,c_char,c_void},fs,marker::PhantomData,
 panic::{AssertUnwindSafe,catch_unwind},path::PathBuf,ptr::NonNull,rc::Rc,
 sync::{Condvar,Mutex,atomic::{AtomicBool,AtomicU64,AtomicUsize,Ordering}},
 time::{Duration,Instant},
};
type R<T>=Result<T,String>;
const EVENT_LIMIT:usize=1024;
/// Level and time reports nobody has read yet. Older ones are out of date, never an error.
const REPORTS_KEPT:usize=4;
const MIN_BUFFER:usize=1280*720*4;
const MAX_BUFFER:usize=1920*1080*4;
type EventCallback=unsafe extern "C" fn(*const c_char,*mut c_void);
type PreviewCallback=unsafe extern "C" fn(u32,u32,u64,i64,*mut c_void);
type Version=unsafe extern "C" fn()->u32;
type SetPad=unsafe extern "C" fn(*const PadShare);
type SetAdapter=unsafe extern "C" fn(*const c_char,u32)->i32;
type Create=unsafe extern "C" fn(EventCallback,PreviewCallback,*mut c_void,*mut *mut c_void)->i32;
type Send=unsafe extern "C" fn(*mut c_void,*const c_char,u32)->i32;
type SetPreview=unsafe extern "C" fn(*mut c_void,*mut u8,u32)->i32;
type Ack=unsafe extern "C" fn(*mut c_void)->i32;
type Destroy=unsafe extern "C" fn(*mut *mut c_void)->i32;
type ErrorCopy=unsafe extern "C" fn(*mut c_char,u32)->u32;
type List=unsafe extern "C" fn(*mut c_void,*mut *mut c_char)->i32;
type Free=unsafe extern "C" fn(*mut c_char);
#[derive(Debug,Clone)]
pub enum NativeEvent { Json(Value), Preview{w:u32,h:u32,seq:u64,qpc:i64} }
#[derive(Default)]
struct CallbackContext{
 events:Mutex<VecDeque<NativeEvent>>,changed:Condvar,failed:AtomicBool,
 preview_cap:AtomicUsize,pending_seq:AtomicU64,
 why:std::sync::OnceLock<&'static str>,
 wake:std::sync::OnceLock<Box<dyn Fn()+std::marker::Send+Sync>>,
}
impl CallbackContext{
 fn fail(&self,why:&'static str){let _=self.why.set(why);self.failed.store(true,Ordering::Release);self.ring();}
 fn reason(&self)->String{format!("The recorder stopped: {}",self.why.get().unwrap_or(&"unknown reason"))}
 fn ring(&self){self.changed.notify_all();if let Some(w)=self.wake.get(){w()}}
 fn push(&self,event:NativeEvent){
  let Ok(mut q)=self.events.lock() else{self.fail("its reports could not be read");return};
  let report=|e:&NativeEvent|matches!(e,NativeEvent::Json(v) if v["event"]=="status");
  if report(&event)&&q.iter().filter(|e|report(e)).count()>=REPORTS_KEPT&&let Some(i)=q.iter().position(report){q.remove(i);}
  if q.len()>=EVENT_LIMIT{drop(q);self.fail("too many reports were waiting");return}
  q.push_back(event);drop(q);self.ring();
 }
 fn pop(&self)->R<Option<NativeEvent>>{
  if self.failed.load(Ordering::Acquire){return Err(self.reason())}
  Ok(self.events.lock().map_err(|_|"event queue poisoned")?.pop_front())
 }
 fn preview(&self,w:u32,h:u32,seq:u64,qpc:i64){
  let n=(w as usize).checked_mul(h as usize).and_then(|n|n.checked_mul(4));
  if w==0||w>1920||h==0||h>1080||seq==0||qpc<=0||n.is_none_or(|n|n>self.preview_cap.load(Ordering::Acquire))||
    self.pending_seq.compare_exchange(0,seq,Ordering::AcqRel,Ordering::Acquire).is_err(){
    self.fail("a preview picture came at the wrong time");return;
  }
  self.push(NativeEvent::Preview{w,h,seq,qpc});
 }
 fn release_pending(&self,seq:u64)->R<()>{
  if seq==0||self.pending_seq.compare_exchange(seq,0,Ordering::AcqRel,Ordering::Acquire).is_err(){
   self.fail("a preview picture was returned twice");return Err("stale or duplicate native preview ACK".into())
  }
  Ok(())
 }
}
unsafe extern "C" fn native_event(raw:*const c_char,user:*mut c_void){
 if user.is_null(){return}
 // SAFETY: checked owner retains context through native destroy.
 let ctx=unsafe{&*user.cast::<CallbackContext>()};
 if catch_unwind(AssertUnwindSafe(||{
  if raw.is_null(){ctx.fail("it sent an empty report");return}
  let bytes=unsafe{CStr::from_ptr(raw)}.to_bytes();
  match serde_json::from_slice::<Value>(bytes){Ok(v) if v.is_object()=>ctx.push(NativeEvent::Json(v)),_=>ctx.fail("it sent a report that could not be read")}
 })).is_err(){ctx.fail("reading its report failed")}
}
unsafe extern "C" fn native_preview(w:u32,h:u32,seq:u64,qpc:i64,user:*mut c_void){
 if user.is_null(){return}
 let ctx=unsafe{&*user.cast::<CallbackContext>()};
 if catch_unwind(AssertUnwindSafe(||ctx.preview(w,h,seq,qpc))).is_err(){ctx.fail("taking a preview picture failed")}
}
#[derive(Clone,Copy)]
struct Api{
 create:Create,send:Send,set_preview:SetPreview,ack:Ack,destroy:Destroy,error_copy:ErrorCopy,
 list_audio:List,list_cameras:List,free:Free,
}
fn classify_preview(delivery:&mut preview::Delivery,event:&NativeEvent)->R<bool>{
 match event{
  NativeEvent::Json(v) if v["event"]=="preview_reset"=>{
   v["generation"].as_u64().zip(v["minSeq"].as_u64()).ok_or_else(||"malformed native preview fence".to_owned())
    .and_then(|(g,n)|delivery.reset(g,n)).map(|()|true)
  }
  NativeEvent::Json(v) if matches!(v["event"].as_str(),Some("lost"|"fatal"))=>{
   delivery.set_visible(false);Ok(true)
  }
  NativeEvent::Preview{seq,..}=>delivery.frame(*seq).map(|t|t.is_some()),
  _=>Ok(true)
 }
}
impl Api{
 fn error(&self,code:i32)->String{
  let mut bytes=[0u8;1024];
  unsafe{(self.error_copy)(bytes.as_mut_ptr().cast::<c_char>(),bytes.len() as u32);}
  let end=bytes.iter().position(|x|*x==0).unwrap_or(bytes.len());
  format!("native ABI error {code}: {}",String::from_utf8_lossy(&bytes[..end]))
 }
 fn checked(&self,code:i32)->R<()>{if code==0{Ok(())}else{Err(self.error(code))}}
}
/// Resolve only this project from the executable, never a sibling checkout or the CWD.
pub fn project_root()->Result<PathBuf,String>{
 let exe=std::env::current_exe().and_then(fs::canonicalize).map_err(|e|e.to_string())?;
 for dir in exe.ancestors().skip(1).take(12){
    let tag=dir.join("REPLAY-NATIVE-CANDIDATE");
    if fs::symlink_metadata(&tag).is_ok_and(|m|m.is_file() && !m.file_type().is_symlink() && m.len()==69)
      && fs::read(&tag).is_ok_and(|b|b==b"Isolated native egui development candidate. Never a public release.\r\n"){return Ok(dir.to_path_buf())}
 }
 Err("Rust project runtime not found next to this build; use this project's launcher.".into())
}
/// The one-file build writes the recorder to the user's own app folder once. It is
/// checked against the pinned hash again every time before it is loaded.
#[cfg(feature="embedded")]
fn shim_path()->R<PathBuf>{
 static DLL:&[u8]=include_bytes!("../../../native/abi-v2/replay_compositor_v2.dll");
 let base=std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir,PathBuf::from);
 let dir=base.join("Replay Clip Studio Native").join("app");
 fs::create_dir_all(&dir).map_err(|e|format!("Cannot create the app folder: {e}"))?;
 let dir=fs::canonicalize(&dir).map_err(|e|e.to_string())?;
 let path=dir.join(shim_integrity::file_name());
 if shim_integrity::pin_checked_shim(&path).is_err(){
    let part=dir.join(format!("recorder-{}.part",std::process::id()));
    fs::write(&part,DLL).and_then(|()|fs::rename(&part,&path)).map_err(|e|format!("Cannot unpack the recorder: {e}"))?;
    for e in fs::read_dir(&dir).into_iter().flatten().flatten(){
        // Recorders of earlier versions. One in use stays until next time.
        if e.file_name().to_string_lossy().starts_with("recorder-")&&e.path()!=path{let _=fs::remove_file(e.path());}
    }
 }
 Ok(path)
}
#[cfg(not(feature="embedded"))]
fn shim_path()->R<PathBuf>{
 let path=project_root()?.join("native/abi-v2/replay_compositor_v2.dll");
 let canonical=fs::canonicalize(&path).map_err(|e|e.to_string())?;
 if canonical!=path||!canonical.is_absolute()||!canonical.is_file(){return Err("port shim path mismatch".into())}
 Ok(canonical)
}
/// # Safety
/// Implementor certifies stable, writable external memory for the full engine
/// lifetime. The UI retains the actual WebView2 COM SharedBuffer on its STA;
/// only the address/token crosses to the engine MTA. The token MUST prevent UI
/// release/Close until native destroy completes and the MTA worker is joined.
/// Do not move the COM object across apartments. Native may write after ACK;
/// UI reads exactly its outstanding frame before ACK. Never alias with Rust
/// slices/references. The engine owns the token until successful teardown.
pub unsafe trait ExternalPreviewBuffer:'static{
 fn address(&self)->NonNull<u8>;
 fn len(&self)->usize;
}

/// One dedicated MTA owner thread; !Send/!Sync after construction. Send
/// commands to its worker, never move the owner itself to the WebView STA.
pub struct NativeEngine{
 _lib:Option<Library>,api:Api,native:*mut c_void,
 ctx:Option<Box<CallbackContext>>,preview:Option<Box<dyn ExternalPreviewBuffer>>,
 capture_busy:bool,replay_requested:bool,record_requested:bool,record_stopping:bool,stopping:bool,
 fatal_seen:bool,exact_camera_identity:bool,session_profile:Option<gate::Profile>,delivery:preview::Delivery,
 _thread_affine:PhantomData<Rc<()>>,
}
/// What the game controller does, for the recorder to draw. Plain numbers only.
#[repr(C)]
pub struct PadShare{
 /// Buttons, then the two triggers from bit 32, then `THERE` and `SONY`.
 pub keys:std::sync::atomic::AtomicU64,
 /// Left x, left y, right x, right y, 16 bits each.
 pub sticks:std::sync::atomic::AtomicU64,
 /// Goes up each time the recorder looks.
 pub asked:std::sync::atomic::AtomicU64,
}
impl PadShare{pub const THERE:u64=1<<48;pub const SONY:u64=1<<49;}
/// Lives as long as the program, so the recorder may always look at it.
pub static PAD:PadShare=PadShare{keys:std::sync::atomic::AtomicU64::new(0),sticks:std::sync::atomic::AtomicU64::new(0),asked:std::sync::atomic::AtomicU64::new(0)};
/// What a camera offers, as JSON: `modes` [width, height, frames, per seconds, format] and
/// `knobs`. Opens the camera for a moment, so only for a person who asked. May block.
pub fn camera_info(link:&str)->R<String>{
 type Info=unsafe extern "C" fn(*const c_char,u32,*mut *mut c_char)->i32;
 let path=shim_path()?;
 let pinned=shim_integrity::pin_checked_shim(&path)?;
 let lib=unsafe{Library::load_with_flags(&path,LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR|LOAD_LIBRARY_SEARCH_SYSTEM32)}.map_err(|e|e.to_string())?;
 drop(pinned);
 let why=|e:libloading::Error|e.to_string();
 // SAFETY: the pinned library exports these with exactly these types.
 unsafe{
  let info:Info=*lib.get(b"rc_v2_camera_info\0").map_err(why)?;
  let free:Free=*lib.get(b"rc_v2_free_string\0").map_err(why)?;
  let error:ErrorCopy=*lib.get(b"rc_v2_copy_last_error\0").map_err(why)?;
  let mut raw=std::ptr::null_mut();
  let code=info(link.as_ptr().cast(),link.len() as u32,&mut raw);
  if code==0&&!raw.is_null(){
   let text=std::ffi::CStr::from_ptr(raw).to_string_lossy().into_owned();
   free(raw);
   return Ok(text)
  }
  let mut b=[0u8;1024];
  error(b.as_mut_ptr().cast(),b.len() as u32);
  Err(String::from_utf8_lossy(b.split(|c|*c==0).next().unwrap_or_default()).into_owned())
 }
}
/// One controller by itself, drawn by the recorder's own code, for the window where it
/// is customized. No recorder runs for it. Keep it on one thread.
pub struct PadView{
 draw:unsafe extern "C" fn(*const c_char,u32,u32,i32,i32,u32,*mut u8,u32)->i32,
 pick:unsafe extern "C" fn(f32,f32)->i32,close:unsafe extern "C" fn(),error:ErrorCopy,_lib:Library,_one_thread:PhantomData<Rc<()>>,
}
impl PadView{
 pub fn open()->R<Self>{
  let path=shim_path()?;
  let pinned=shim_integrity::pin_checked_shim(&path)?;
  let lib=unsafe{Library::load_with_flags(&path,LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR|LOAD_LIBRARY_SEARCH_SYSTEM32)}.map_err(|e|e.to_string())?;
  drop(pinned);
  let why=|e:libloading::Error|e.to_string();
  // SAFETY: the pinned library exports these with exactly these types.
  unsafe{
   (*lib.get::<SetPad>(b"rc_v2_set_pad\0").map_err(why)?)(&PAD);
   Ok(Self{draw:*lib.get(b"rc_v2_pad_view\0").map_err(why)?,pick:*lib.get(b"rc_v2_pad_pick\0").map_err(why)?,
    close:*lib.get(b"rc_v2_pad_close\0").map_err(why)?,error:*lib.get(b"rc_v2_copy_last_error\0").map_err(why)?,_lib:lib,_one_thread:PhantomData})
  }
 }
 /// `width` in steps of 96; two thirds as high. Pixels are RGBA with the color already
 /// multiplied by alpha. A `still` one shows a design that nobody touches.
 pub fn draw(&self,text:&str,lit:[u8;3],back:bool,still:bool,width:u32)->R<Vec<u8>>{
  let mut px=vec![0u8;(width*(width*2/3)*4) as usize];
  let lit=u32::from(lit[0])<<16|u32::from(lit[1])<<8|u32::from(lit[2]);
  // SAFETY: the buffer has the size that is passed along.
  let code=unsafe{(self.draw)(text.as_ptr().cast(),text.len() as u32,lit,back.into(),still.into(),width,px.as_mut_ptr(),px.len() as u32)};
  if code==0{return Ok(px)}
  let mut b=[0u8;1024];
  unsafe{(self.error)(b.as_mut_ptr().cast(),b.len() as u32)};
  Err(String::from_utf8_lossy(b.split(|c|*c==0).next().unwrap_or_default()).into_owned())
 }
 /// The part at a place from 0 to 1 of the last picture, the single piece of it, and
 /// whether it is the PlayStation one.
 pub fn part(&self,x:f32,y:f32)->Option<(usize,usize,bool)>{
  let n=unsafe{(self.pick)(x,y)};
  (n>=0).then(||(n as usize&255,(n as usize>>8)&255,n>=65536))
 }
}
impl Drop for PadView{fn drop(&mut self){unsafe{(self.close)()}}}
/// Same encoder settings; only the replay length may differ.
fn joins(running:&gate::Profile,wanted:&gate::Profile)->bool{gate::Profile{replay_ms:running.replay_ms,on_drive:running.on_drive,with_replay:running.with_replay,parts:running.parts,..wanted.clone()}==*running}
impl NativeEngine{
 pub fn open_port_shim()->R<Self>{Self::open_on("")}
 /// `adapter` is an id from the engine's own `ready` event; empty is automatic.
 pub fn open_on(adapter:&str)->R<Self>{
  let delivery=preview::Delivery::new()?;
  let path=shim_path()?;
  let pinned=shim_integrity::pin_checked_shim(&path)?;
  let lib=unsafe{Library::load_with_flags(&path,LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR|LOAD_LIBRARY_SEARCH_SYSTEM32)}.map_err(|e|e.to_string())?;
  drop(pinned);
  let version=unsafe{*lib.get::<Version>(b"rc_abi_version\0").map_err(|e|e.to_string())?};
  if unsafe{version()}!=2{return Err("unexpected native ABI version".into())}
  let api=unsafe{Api{
   create:*lib.get(b"rc_v2_create\0").map_err(|e|e.to_string())?,
   send:*lib.get(b"rc_v2_send_json\0").map_err(|e|e.to_string())?,
   set_preview:*lib.get(b"rc_v2_set_preview_buffer\0").map_err(|e|e.to_string())?,
   ack:*lib.get(b"rc_v2_ack_preview\0").map_err(|e|e.to_string())?,
   destroy:*lib.get(b"rc_v2_destroy\0").map_err(|e|e.to_string())?,
   error_copy:*lib.get(b"rc_v2_copy_last_error\0").map_err(|e|e.to_string())?,
   list_audio:*lib.get(b"rc_v2_list_audio_devices_json\0").map_err(|e|e.to_string())?,
   list_cameras:*lib.get(b"rc_v2_list_cameras_json\0").map_err(|e|e.to_string())?,
   free:*lib.get(b"rc_v2_free_string\0").map_err(|e|e.to_string())?,
  }};
  let pick=unsafe{*lib.get::<SetAdapter>(b"rc_v2_set_adapter\0").map_err(|e|e.to_string())?};
  unsafe{(*lib.get::<SetPad>(b"rc_v2_set_pad\0").map_err(|e|e.to_string())?)(&PAD)};
  api.checked(unsafe{pick(adapter.as_ptr().cast(),adapter.len() as u32)})?;
  let mut ctx=Box::new(CallbackContext::default());let mut native=std::ptr::null_mut();
  let code=unsafe{(api.create)(native_event,native_preview,(&mut *ctx as *mut CallbackContext).cast(),&mut native)};
  if code!=0 {
   let error=api.error(code);
   if !native.is_null(){std::mem::forget(ctx);std::mem::forget(lib);}
   return Err(error);
  }
  if native.is_null(){return Err("native create succeeded without a handle".into())}
  Ok(Self{_lib:Some(lib),api,native,ctx:Some(ctx),preview:None,capture_busy:false,
   replay_requested:false,record_requested:false,record_stopping:false,stopping:false,
   fatal_seen:false,exact_camera_identity:false,session_profile:None,delivery,_thread_affine:PhantomData})
 }
 /// Called from the recorder's own threads whenever something waits in try_event.
 /// Must return at once. Can be set once.
 pub fn on_event(&self,wake:impl Fn()+std::marker::Send+Sync+'static){if let Ok(c)=self.context(){let _=c.wake.set(Box::new(wake));}}
 fn context(&self)->R<&CallbackContext>{if self.native.is_null(){return Err("engine closed".into())}self.ctx.as_deref().ok_or("engine closed".into())}
 fn healthy(&self)->bool{!self.native.is_null()&&self.ctx.as_ref().is_some_and(|c|!c.failed.load(Ordering::Acquire))}
 /// Attach once before requesting preview. Lease retained even on attachment
 /// error, since native might already have accepted the pointer.
 pub fn attach_preview(&mut self,lease:Box<dyn ExternalPreviewBuffer>)->R<()>{
  if self.preview.is_some()||self.capture_busy||!self.healthy(){return Err("preview attachment unavailable".into())}
  let cap=lease.len();
  if !(MIN_BUFFER..=MAX_BUFFER).contains(&cap){return Err("preview buffer capacity invalid".into())}
  let ptr=lease.address().as_ptr();
  self.preview=Some(lease);
  self.context()?.preview_cap.store(cap,Ordering::Release);
  let code=unsafe{(self.api.set_preview)(self.native,ptr,cap as u32)};
  if code!=0{self.context()?.fail("the preview could not be connected");}
  self.api.checked(code)
 }
 /// Safely detach the external preview buffer while preview is stopped (even if
 /// capture/replay buffering is active). Releases the old lease only after C++
 /// clears pv_ptr under pv_mu.
 pub fn detach_preview(&mut self,gate:&mut CaptureGate)->R<()>{
  if self.preview.is_none(){return Ok(())}
  if !self.healthy(){return Err("unhealthy engine owner".into())}
  let _=self.command(gate,EngineCommand::Preview{enabled:false,max_w:1280,max_h:720,fps:30});
  if self.context()?.pending_seq.load(Ordering::Acquire)!=0{return Err("preview frame still pending".into())}
  let code=unsafe{(self.api.set_preview)(self.native,std::ptr::null_mut(),0)};
  if code!=0{self.context()?.fail("the preview could not be connected");return self.api.checked(code)}
  self.context()?.preview_cap.store(0,Ordering::Release);
  self.preview=None;
  Ok(())
 }
 /// Reattach a fresh external preview buffer after detach_preview (allowed
 /// while capture/replay buffering is active so the UI can restore cleanly).
 pub fn reattach_preview(&mut self,lease:Box<dyn ExternalPreviewBuffer>)->R<()>{
  if self.preview.is_some()||!self.healthy(){return Err("preview reattach unavailable".into())}
  if self.context()?.pending_seq.load(Ordering::Acquire)!=0{return Err("preview frame still pending".into())}
  let cap=lease.len();
  if !(MIN_BUFFER..=MAX_BUFFER).contains(&cap){return Err("preview buffer capacity invalid".into())}
  let ptr=lease.address().as_ptr();
  self.context()?.preview_cap.store(cap,Ordering::Release);
  let code=unsafe{(self.api.set_preview)(self.native,ptr,cap as u32)};
  if code!=0{self.context()?.fail("the preview could not be connected");return self.api.checked(code)}
  self.preview=Some(lease);
  Ok(())
 }
 pub fn has_preview(&self)->bool{self.preview.is_some()}
 /// Ticket for the just-dequeued frame. Keep this Rust token in the host and
 /// return it after the renderer finishes reading OR confirms discard.
 pub fn preview_ticket(&self)->Option<PreviewTicket>{self.healthy().then(||self.delivery.outstanding()).flatten()}
 pub fn preview_presentable(&self,t:PreviewTicket)->bool{self.healthy()&&self.delivery.presentable(t)}
 pub fn ack_preview_ticket(&mut self,t:PreviewTicket)->R<()>{
  if !self.healthy(){return Err("unhealthy preview owner".into())}
  self.delivery.release(t)?;
  self.release_native_frame(t.sequence())
 }
 /// Same-owner synchronous compatibility. Never join async renderer replies
 /// across engine generations by raw sequence; use ack_preview_ticket for those.
 pub fn ack_preview(&mut self,seq:u64)->R<()>{
  let t=self.preview_ticket().filter(|t|t.sequence()==seq).ok_or("undelivered, stale or duplicate preview ACK")?;
  self.ack_preview_ticket(t)
 }
 fn release_native_frame(&mut self,seq:u64)->R<()>{
  self.context()?.release_pending(seq)?;
  let code=unsafe{(self.api.ack)(self.native)};
  if code!=0{self.context()?.fail("the preview could not be connected");}
  self.api.checked(code)
 }
 fn dispatch_checked_value(&self,value:&Value)->R<()>{
  let bytes=value.to_string().into_bytes();
  let len=u32::try_from(bytes.len()).map_err(|_|"native command too large")?;
  if len>256*1024{return Err("native command too large".into())}
  let code=unsafe{(self.api.send)(self.native,bytes.as_ptr().cast(),len)};
  self.api.checked(code)
 }
 pub fn command(&mut self,gate:&mut CaptureGate,command:EngineCommand)->R<()>{
  if self.native.is_null(){return Err("engine closed".into())}
  if (!self.healthy()||self.fatal_seen)&&!matches!(command,EngineCommand::Stop|EngineCommand::Preview{enabled:false,..}){
   return Err(self.context()?.reason())
  }
  match &command{
   // Replay may join a running recording, never a capture that is ending.
   EngineCommand::Arm(_) if self.capture_busy&&(!self.record_requested||self.record_stopping||self.stopping||self.replay_requested)=>
      return Err("capture already starting or active".into()),
   EngineCommand::Arm(p) if self.capture_busy&&!self.session_profile.as_ref().is_some_and(|s|joins(s,p))=>
      return Err("Replay must use the quality of the running recording. Stop recording to change it.".into()),
   EngineCommand::RecordStart(_) if self.record_requested||self.record_stopping||self.stopping||
      (self.capture_busy&&!self.replay_requested)=>return Err("recording already starting or stopping".into()),
   EngineCommand::RecordStart(p) if self.replay_requested&&!self.session_profile.as_ref().is_some_and(|s|joins(s,p))=>
      return Err("recording must use the already armed encoder profile".into()),
   EngineCommand::Preview{enabled:true,..} if self.preview.is_none()=>return Err("attach trusted preview storage first".into()),
   EngineCommand::Preview{enabled:true,..}=>self.delivery.can_enable()?,
   _=>{}
  }
  if matches!(command,EngineCommand::Arm(_)|EngineCommand::RecordStart(_)){self.recheck_audio_before_start(gate)?;}
  let prepared=gate.prepare(&command)?;
  if !self.exact_camera_identity && prepared.value["plan"]["layers"].as_array().is_some_and(|layers|layers.iter().any(|l|l.get("cameraSymbolicLink").is_some())){
   return Err("This recorder cannot bind an exact camera identity. Use the qualified Rust Studio build.".into());
  }
  if self.capture_busy&&!gate.preserves_audio_topology(&prepared.effect){return Err("stop capture before removing or changing sound".into())}
  self.dispatch_checked_value(&prepared.value)?;
  gate.commit(prepared.effect);
  // ABI success means dispatched, not that a device or encoder actually started.
  match command{
   EngineCommand::Scene(s)=>self.delivery.request_scene(s.preview_generation),
   EngineCommand::Preview{enabled,..}=>{if !enabled{gate.browser_jobs_cancel();}self.delivery.set_visible(enabled)},
   EngineCommand::Arm(p)=>{self.capture_busy=true;self.replay_requested=true;self.session_profile=Some(p);}
   EngineCommand::RecordStart(p)=>{self.capture_busy=true;self.record_requested=true;if self.session_profile.is_none(){self.session_profile=Some(p);}}
   EngineCommand::RecordStop=>{self.record_stopping=self.record_requested;}
   EngineCommand::Stop=>{gate.browser_jobs_cancel();self.stopping=self.capture_busy;}
   _=>{}
  }
  Ok(())
 }
 pub fn revoke_all_and_stop(&mut self,gate:&mut CaptureGate)->R<()>{
  gate.revoke_all();
  let stop=self.command(gate,EngineCommand::Stop);
  let off=self.command(gate,EngineCommand::Preview{enabled:false,max_w:1280,max_h:720,fps:30});
  stop.and(off)
 }
 /// Nothing is wanted any more, but the encoder has not said "idle" yet. Some graphics
 /// drivers (AMD) take a moment to close it.
 pub fn winding_down(&self)->bool{self.capture_busy&&!self.replay_requested&&!self.record_requested}
 fn observe(&mut self,event:&NativeEvent){
  let NativeEvent::Json(v)=event else{return};
  match v["event"].as_str().unwrap_or(""){
   "ready"=>self.exact_camera_identity=v["exactCameraIdentity"]==true,
   "idle"|"fatal"=>{self.capture_busy=false;self.replay_requested=false;self.record_requested=false;self.record_stopping=false;self.stopping=false;self.session_profile=None;if v["event"]=="fatal"{self.fatal_seen=true;}}
   "lost"=>{self.replay_requested=false;self.record_requested=false;self.record_stopping=false;self.stopping=self.capture_busy;}
   "armed"=>{self.capture_busy=true;self.replay_requested=true;}
   "disarmed"=>self.replay_requested=false,
   "record_starting"|"recording_started"=>{self.capture_busy=true;self.record_requested=true;}
   "recorded"|"record_stopped"|"recording_error"=>{self.record_requested=false;self.record_stopping=false;}
   "record_stopping"=>self.record_stopping=true,
   _=>{}
  }
 }
 pub fn try_event(&mut self)->R<Option<NativeEvent>>{
  for _ in 0..EVENT_LIMIT{
   let Some(event)=self.context()?.pop()? else{return Ok(None)};
   let decision=classify_preview(&mut self.delivery,&event);
   match decision{
    Ok(true)=>{self.observe(&event);return Ok(Some(event));}
    Ok(false)=>if let NativeEvent::Preview{seq,..}=event{
     // Never exposed to the UI, so the native buffer can be recycled now.
     self.release_native_frame(seq)?;
    },
    Err(e)=>{self.context()?.fail("the preview lost its place");return Err(e);}
   }
  }
  Ok(None)
 }
 /// Used by isolated tests only. UI actor should drain every event with try_event.
 pub fn wait_event(&mut self,predicate:impl Fn(&NativeEvent)->bool,timeout:Duration)->R<NativeEvent>{
  let deadline=Instant::now()+timeout;
  loop{
   while let Some(event)=self.try_event()?{
    if predicate(&event){return Ok(event)}
    if let NativeEvent::Preview{seq,..}=&event{self.ack_preview(*seq)?;}
    if let NativeEvent::Json(v)=&event{if v["event"]=="fatal"{return Err(format!("native fatal: {v}"))}}
   }
   let ctx=self.context()?;
   let guard=ctx.events.lock().map_err(|_|"event queue poisoned")?;
   let now=Instant::now();if now>=deadline{return Err("native event timed out".into())}
   let (_guard,_)=ctx.changed.wait_timeout_while(guard,deadline-now,|q|q.is_empty()&&!ctx.failed.load(Ordering::Acquire))
    .map_err(|_|"event queue poisoned")?;
  }
 }
 fn list(&mut self,which:List)->R<Value>{
  if self.native.is_null()||!self.healthy(){return Err("engine unavailable".into())}
  let mut raw=std::ptr::null_mut();
  let code=unsafe{which(self.native,&mut raw)};
  let owned=(!raw.is_null()).then_some(NativeString{raw,free:self.api.free});
  self.api.checked(code)?;
  owned.ok_or("native list missing".into()).and_then(|s:NativeString|s.parse())
 }
 /// Explicit metadata enumeration; neither method activates a device.
 pub fn list_audio_devices(&mut self)->R<Value>{self.list(self.api.list_audio)}
 pub fn list_cameras(&mut self)->R<Value>{self.list(self.api.list_cameras)}
 pub fn close(mut self)->R<()>{self.shutdown()}
 /// For a recorder that no longer answers: tells it to end by itself and lets go without
 /// waiting. Its memory stays, because its threads may still use it.
 pub fn abandon(mut self){
  if self.native.is_null(){return}
  let _=self.dispatch_checked_value(&serde_json::json!({"cmd":"abandon"}));
  self.leak_failed_shutdown();
 }
 fn leak_failed_shutdown(&mut self){
  // Failed foreign teardown may retain pointers. Leak rather than free memory
  // or unload executable code while native workers could still exist.
  if let Some(value)=self.ctx.take(){std::mem::forget(value)}
  if let Some(value)=self.preview.take(){std::mem::forget(value)}
  if let Some(value)=self._lib.take(){std::mem::forget(value)}
  self.native=std::ptr::null_mut();
 }
 fn shutdown(&mut self)->R<()>{
  if self.native.is_null(){return Ok(())}
  let code=unsafe{(self.api.destroy)(&mut self.native)};
  if code!=0||!self.native.is_null(){
   let error=if code!=0{self.api.error(code)}else{"native destroy did not consume ownership".into()};
   self.leak_failed_shutdown();return Err(error)
  }
  Ok(())
 }
}
impl Drop for NativeEngine{fn drop(&mut self){let _=self.shutdown();}}
struct NativeString{raw:*mut c_char,free:Free}
impl NativeString{
 fn parse(&self)->R<Value>{
  let bytes=unsafe{CStr::from_ptr(self.raw)}.to_bytes();
  serde_json::from_slice(bytes).map_err(|e|e.to_string())
 }
}
impl Drop for NativeString{fn drop(&mut self){unsafe{(self.free)(self.raw)}}}
#[cfg(test)]
mod tests{
 use super::*;use std::ffi::CString;
 #[test] fn c_callbacks_obey_fences_and_hold_until_consumed(){
  let mut ctx=Box::new(CallbackContext::default());let ptr=(&mut *ctx as *mut CallbackContext).cast();
  ctx.preview_cap.store(MIN_BUFFER,Ordering::Release);
  let mut fence=preview::Delivery::new().unwrap();fence.request_scene(5);fence.set_visible(true);
  unsafe{native_preview(320,180,1,100,ptr);}
  assert!(!classify_preview(&mut fence,&ctx.pop().unwrap().unwrap()).unwrap());ctx.release_pending(1).unwrap();
  let reset=CString::new(r#"{"event":"preview_reset","generation":5,"minSeq":2}"#).unwrap();
  unsafe{native_event(reset.as_ptr(),ptr);native_preview(320,180,2,102,ptr);}
  assert!(classify_preview(&mut fence,&ctx.pop().unwrap().unwrap()).unwrap());
  assert!(classify_preview(&mut fence,&ctx.pop().unwrap().unwrap()).unwrap());
  let ticket=fence.outstanding().unwrap();assert_eq!(ticket.sequence(),2);assert!(fence.presentable(ticket));
  let lost=CString::new(r#"{"event":"lost"}"#).unwrap();unsafe{native_event(lost.as_ptr(),ptr);}
  assert!(classify_preview(&mut fence,&ctx.pop().unwrap().unwrap()).unwrap());
  assert!(!fence.presentable(ticket));assert_eq!(ctx.pending_seq.load(Ordering::Acquire),2);
  fence.release(ticket).unwrap();ctx.release_pending(ticket.sequence()).unwrap();
  assert_eq!(ctx.pending_seq.load(Ordering::Acquire),0);assert!(fence.release(ticket).is_err());
 }
 #[test]fn invalid_preview_dimensions_and_time_are_rejected_before_presenting(){
  for (w,h,qpc) in [(1921,100,20),(320,1081,20),(320,180,0)]{
   let mut ctx=Box::new(CallbackContext::default());ctx.preview_cap.store(MAX_BUFFER,Ordering::Release);
   let ptr=(&mut *ctx as *mut CallbackContext).cast();unsafe{native_preview(w,h,1,qpc,ptr);}
   assert!(ctx.pop().is_err());assert_eq!(ctx.pending_seq.load(Ordering::Acquire),0);
  }
 }
 #[test]fn full_hd_requires_full_buffer(){
  for cap in [MIN_BUFFER,MAX_BUFFER]{
   let ctx=CallbackContext::default();ctx.preview_cap.store(cap,Ordering::Release);
   ctx.preview(1920,1080,1,1);
   assert_eq!(ctx.pop().is_ok(),cap==MAX_BUFFER);
  }
 }
 #[test]fn queue_and_preview_backpressure(){
  let ctx=CallbackContext::default();ctx.preview_cap.store(MIN_BUFFER,Ordering::Release);
  ctx.preview(1280,720,7,4);
  assert!(matches!(ctx.pop().unwrap(),Some(NativeEvent::Preview{seq:7,..})));
  assert!(ctx.pending_seq.compare_exchange(8,0,Ordering::AcqRel,Ordering::Acquire).is_err());
  assert!(ctx.pending_seq.compare_exchange(7,0,Ordering::AcqRel,Ordering::Acquire).is_ok());
  ctx.preview(1280,720,8,5);ctx.preview(1280,720,9,6);
  assert!(ctx.failed.load(Ordering::Acquire),"duplicate outstanding frame must fail closed");
 }
 #[test]fn callback_json_and_bounded_queue(){
  let mut ctx=Box::new(CallbackContext::default());let ptr=(&mut *ctx as *mut CallbackContext).cast();
  let msg=CString::new(r#"{"event":"idle"}"#).unwrap();
  for _ in 0..EVENT_LIMIT{unsafe{native_event(msg.as_ptr(),ptr)}}
  assert!(!ctx.failed.load(Ordering::Acquire));unsafe{native_event(msg.as_ptr(),ptr)};
  assert!(ctx.failed.load(Ordering::Acquire));assert_eq!(ctx.events.lock().unwrap().len(),EVENT_LIMIT);
 }
 #[test]fn copy_free_even_on_parse_failure(){
  static FREES:AtomicUsize=AtomicUsize::new(0);
  unsafe extern "C" fn free_fake(p:*mut c_char){let _=unsafe{CString::from_raw(p)};FREES.fetch_add(1,Ordering::AcqRel);}
  let value=NativeString{raw:CString::new("[1,2]").unwrap().into_raw(),free:free_fake};
  assert_eq!(value.parse().unwrap(),serde_json::json!([1,2]));drop(value);
  let invalid=NativeString{raw:CString::new("not JSON").unwrap().into_raw(),free:free_fake};
  assert!(invalid.parse().is_err());drop(invalid);
  assert_eq!(FREES.load(Ordering::Acquire),2);
 }
}
