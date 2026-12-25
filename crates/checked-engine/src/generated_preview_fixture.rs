//! Test-only C ABI producer. No DLL, device, OS source or encoder is loaded.
//! A real NativeEngine owns the callback queue, ticket gate, buffer and ACK.
use super::*;
use serde_json::json;
use std::ffi::CString;

struct State{user:*mut c_void,ptr:*mut u8,cap:usize,seq:u64,acked:u64,overlay:Option<Vec<u8>>,overlay_slot:Option<String>}
unsafe extern "C" fn denied_create(_:EventCallback,_:PreviewCallback,_:*mut c_void,_:*mut *mut c_void)->i32{1}
unsafe extern "C" fn send(raw:*mut c_void,p:*const c_char,n:u32)->i32{
 if raw.is_null()||p.is_null()||n>65536{return 1}
 let h=unsafe{&mut*raw.cast::<State>()};let bytes=unsafe{std::slice::from_raw_parts(p.cast::<u8>(),n as usize)};
 let Ok(v)=serde_json::from_slice::<Value>(bytes)else{return 1};
 match v["cmd"].as_str(){
  Some("scene")=>{
   let Some(g)=v["plan"]["previewGeneration"].as_u64() else{return 1};
   let msg=json!({"event":"preview_reset","generation":g,"minSeq":h.seq+1}).to_string();
   let Ok(msg)=CString::new(msg)else{return 1};
   unsafe{native_event(msg.as_ptr(),h.user)};0
  }
  Some("browser_frame") if h.overlay_slot.is_some() && v["id"].as_str()==h.overlay_slot.as_deref()=>{
   let Some(path)=v["path"].as_str()else{return 1};let path=std::path::Path::new(path);
   if !path.file_name().and_then(|p|p.to_str()).is_some_and(|p|p.starts_with("rc-frame-")&&p.ends_with(".png"))||h.overlay.is_some(){return 1}
   let Ok(f)=std::fs::File::open(path)else{return 1};if !f.metadata().is_ok_and(|m|m.len()<=2*1024*1024){return 1}
   let mut data=Vec::new();if std::io::Read::read_to_end(&mut std::io::Read::take(f,2*1024*1024+1),&mut data).is_err()||data.len()>2*1024*1024{return 1}
   h.overlay=Some(data);0
  }
  Some("preview"|"stop")=>0,
  _=>1, // No arm, record, audio activation, source discovery or save.
 }
}
unsafe extern "C" fn attach(raw:*mut c_void,p:*mut u8,cap:u32)->i32{
 if raw.is_null()||p.is_null()||cap<MIN_BUFFER as u32{return 1}
 let h=unsafe{&mut*raw.cast::<State>()};h.ptr=p;h.cap=cap as usize;0
}
unsafe extern "C" fn ack(raw:*mut c_void)->i32{
 if raw.is_null(){return 1}let h=unsafe{&mut*raw.cast::<State>()};
 if h.acked>=h.seq{return 1}h.acked=h.seq;0
}
unsafe extern "C" fn close(raw:*mut *mut c_void)->i32{
 if raw.is_null(){return 1}let p=unsafe{*raw};if p.is_null(){return 1}
 unsafe{drop(Box::from_raw(p.cast::<State>()));*raw=std::ptr::null_mut();}0
}
unsafe extern "C" fn err(p:*mut c_char,n:u32)->u32{if !p.is_null()&&n>0{unsafe{*p=0;}}1}
unsafe extern "C" fn list(_:*mut c_void,_:*mut *mut c_char)->i32{1}
unsafe extern "C" fn free(_:*mut c_char){}
/// This owner exposes only generated test scenes. Its real NativeEngine cannot
/// be swapped out or extracted; the native handle always belongs to State.
pub struct GeneratedOwner{engine:NativeEngine,gate:CaptureGate,generation:u64}
impl GeneratedOwner{
 pub fn new(lease:Box<dyn ExternalPreviewBuffer>,isolated_output:&std::path::Path)->R<Self>{
  let gate=CaptureGate::new(isolated_output)?;let delivery=preview::Delivery::new()?;
  let mut ctx=Box::new(CallbackContext::default());
  let h=Box::new(State{user:(&mut*ctx as *mut CallbackContext).cast(),ptr:std::ptr::null_mut(),cap:0,seq:0,acked:0,overlay:None,overlay_slot:None});
  let api=Api{create:denied_create,send,set_preview:attach,ack,destroy:close,error_copy:err,list_audio:list,list_cameras:list,free};
  let mut engine=NativeEngine{_lib:None,api,native:Box::into_raw(h).cast(),ctx:Some(ctx),preview:None,capture_busy:false,
   replay_requested:false,record_requested:false,record_stopping:false,stopping:false,fatal_seen:false,exact_camera_identity:false,session_profile:None,delivery,_thread_affine:PhantomData};
  engine.attach_preview(lease)?;
  Ok(Self{engine,gate,generation:0})
 }
 pub fn select(&mut self,g:u64)->R<()>{
  if g!=self.generation+1||g>2{return Err("Unexpected generated scene".into())}
  let mut text=gate::Layer::new("fixture-only",gate::LayerKind::Text);text.visible=true;
  self.engine.command(&mut self.gate,EngineCommand::Scene(gate::Scene{id:"test".into(),preview_generation:g,transition:gate::Transition::Cut,layers:vec![text]}))?;
  if !matches!(self.engine.try_event()?,Some(NativeEvent::Json(v)) if v["event"]=="preview_reset"&&v["generation"]==g){return Err("Generated fence missing".into())}
  self.engine.command(&mut self.gate,EngineCommand::Preview{enabled:true,max_w:320,max_h:180,fps:15})?;
  self.generation=g;Ok(())
 }
 pub fn publish(&mut self)->R<(PreviewTicket,u32,u32)>{
  let g=self.generation;if !(1..=2).contains(&g){return Err("No generated scene".into())}
  if self.engine.context()?.pending_seq.load(Ordering::Acquire)!=0{return Err("Renderer still owns the frame".into())}
  // Same fixed initialized address as attached; NativeEngine owns the lease
  // until checked destroy. No other fixture writer exists, and the previous
  // native ACK (below) must be present BEFORE a new memory write.
  let state=unsafe{&mut*self.engine.native.cast::<State>()};
  let (w,h)=(320usize,180usize);
  if state.acked!=state.seq||state.cap<w*h*4||state.ptr.is_null(){return Err("Generated mapping not writable".into())}
  for y in 0..h{for x in 0..w{
   let color:[u8;4]=if (64..256).contains(&x)&&(48..132).contains(&y){if g==1{[0,255,0,255]}else{[255,0,255,255]}}else{[24,24,24,255]};
   unsafe{std::ptr::copy_nonoverlapping(color.as_ptr(),state.ptr.add((w*y+x)*4),4);}
  }}
  state.seq+=1;let seq=state.seq;
  unsafe{native_preview(w as u32,h as u32,seq,seq as i64,state.user);}
  let Some(NativeEvent::Preview{w,h,seq,..})=self.engine.try_event()? else{return Err("Generated callback was not delivered".into())};
  let t=self.engine.preview_ticket().ok_or("Generated ticket missing")?;
  if t.sequence()!=seq||t.generation()!=g||!self.engine.preview_presentable(t){return Err("Wrong generated ticket".into())}
  Ok((t,w,h))
 }
 pub fn finish(&mut self,t:PreviewTicket)->R<()>{
  if !self.engine.preview_presentable(t){return Err("Renderer returned stale generated ticket".into())}
  self.engine.command(&mut self.gate,EngineCommand::Preview{enabled:false,max_w:320,max_h:180,fps:15})?;
  if self.engine.preview_presentable(t){return Err("Hidden generated ticket still presentable".into())}
  self.engine.ack_preview_ticket(t)?;
  if self.engine.ack_preview_ticket(t).is_ok(){return Err("Duplicate generated ticket accepted".into())}Ok(())
 }
 pub fn close(self)->R<()>{self.engine.close()}
}

/// Feature-only fake native handle for the retained UI's generated Browser flow.
/// Cannot publish or expose a real source lease or load the recorder DLL.
pub struct BrowserFixtureOwner{inner:GeneratedOwner,slot:String,retired:bool}
struct FixtureBuffer(Box<[std::cell::UnsafeCell<u8>]>);
unsafe impl ExternalPreviewBuffer for FixtureBuffer{
 fn address(&self)->NonNull<u8>{NonNull::new(self.0[0].get()).expect("allocated fixed buffer")}
 fn len(&self)->usize{self.0.len()}
}
impl BrowserFixtureOwner{
 pub fn open(root:&std::path::Path,slot:&str,generation:u64)->R<Self>{
  let root=std::fs::canonicalize(root).map_err(|e|e.to_string())?;let work=std::fs::canonicalize(project_root()?.join(".work")).map_err(|e|e.to_string())?;
  if root==work || !root.starts_with(&work)||generation==0||generation>i64::MAX as u64{return Err("Requires an existing private test root and fresh scene generation".into())}
  // The fake engine's existing checked preview interface requires a lease even
  // though this overlay-only fixture never performs a preview-buffer write.
  let mem=Box::new(FixtureBuffer((0..MIN_BUFFER).map(|_|std::cell::UnsafeCell::new(0)).collect::<Vec<_>>().into_boxed_slice()));
  let mut inner=GeneratedOwner::new(mem,&root)?;inner.gate.authorize_generated_browser(slot,&root)?;
  let mut l=gate::Layer::new(slot,gate::LayerKind::Browser);l.visible=true;l.browser_w=320;l.browser_h=180;
  unsafe{&mut *inner.engine.native.cast::<State>()}.overlay_slot=Some(slot.into());
  inner.engine.command(&mut inner.gate,EngineCommand::Scene(gate::Scene{id:"generated-ui".into(),preview_generation:generation,transition:gate::Transition::Cut,layers:vec![l]}))?;
  if !matches!(inner.engine.try_event()?,Some(NativeEvent::Json(v)) if v["event"]=="preview_reset" && v["generation"]==generation){return Err("Generated browser scene generation not confirmed".into())}
  inner.engine.command(&mut inner.gate,EngineCommand::Preview{enabled:true,max_w:320,max_h:180,fps:15})?;
  Ok(Self{inner,slot:slot.into(),retired:false})
 }
 pub fn ticket(&mut self)->R<gate::browser_frames::BrowserFrameTicket>{
  if self.retired{return Err("Overlay retired".into())}
  self.inner.engine.request_browser_frame(&mut self.inner.gate,&self.slot)
 }
 pub fn accept(&mut self,mut s:gate::browser_frames::BrowserSnapshot)->R<Vec<u8>>{
  if self.retired{return Err("Overlay retired".into())}
  s.normalize_generated_css_chart()?;
  self.inner.engine.submit_browser_snapshot(&mut self.inner.gate,s)?;
  unsafe{&mut *self.inner.engine.native.cast::<State>()}.overlay.take().ok_or("No generated overlay dispatched".into())
 }
 pub fn cancel(&mut self)->R<()>{
  if self.retired{return Ok(())}self.retired=true;
  self.inner.engine.revoke_all_and_stop(&mut self.inner.gate)
 }
}
impl Drop for BrowserFixtureOwner{fn drop(&mut self){let _=self.cancel();}}
