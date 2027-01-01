//! Trusted host authorization model. Never expose authorization methods or a
//! native handle to WebView renderer script. The Windows host populates leases
//! only after an explicit picker action and independent OS identity validation.
pub mod endpoints;
pub mod scene_loss;
pub mod browser_frames;
#[cfg(test)] mod scene_admission_tests;
use serde_json::{Value,json};
use std::{collections::{HashMap,HashSet},fs,path::{Path,PathBuf}};
type R<T> = Result<T,String>;

#[derive(Clone,Debug,PartialEq,Eq)]
pub struct WindowLease { pub hwnd:u64,pub pid:u32,pub process_birth_filetime:u64 }
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct DisplayLease { pub hmonitor:u64,pub device:String,pub left:i32,pub top:i32,pub right:i32,pub bottom:i32 }
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct CameraLease { pub name:String,pub index:u32 }
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct CameraDeviceLease {pub name:String,pub index:u32,pub symbolic_link:String}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Flow { Render,Capture }
impl Flow { fn as_str(self)->&'static str { match self {Self::Render=>"render",Self::Capture=>"capture"} } }
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum LayerKind { Game,Window,Display,Camera,Text,Image,Media,Browser,/// A game controller, drawn by the recorder. `text` says how, `color` what lights up.
 Pad }
impl LayerKind { fn as_str(self)->&'static str { match self {Self::Game=>"game",Self::Window=>"window",Self::Display=>"display",Self::Camera=>"camera",Self::Text=>"text",Self::Image=>"image",Self::Media=>"media",Self::Browser=>"browser",Self::Pad=>"pad"} }
 /// Drawn by the recorder itself, so there is nothing to allow.
 pub fn is_drawn(self)->bool{matches!(self,Self::Text|Self::Pad)} }
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum FitMode { Contain,Cover,Fill }
impl FitMode { fn as_str(self)->&'static str { match self {Self::Contain=>"contain",Self::Cover=>"cover",Self::Fill=>"fill"} } }
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Blend { Normal,Add,Screen,Multiply,Lighten,Darken }
impl Blend { pub const ALL:[Self;6]=[Self::Normal,Self::Add,Self::Screen,Self::Multiply,Self::Lighten,Self::Darken]; }
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Transition { Cut,Fade{ms:u32} }

#[derive(Clone,Debug,PartialEq)]
pub struct Layer {
 pub id:String,pub kind:LayerKind,pub visible:bool,pub locked:bool,
 pub capture_cursor:bool,pub show_border:bool,pub opacity:f32,
 pub pos_x:f32,pub pos_y:f32,pub scale:f32,
 /// Percent removed in native order: left, right, top, bottom.
 pub crop:[f32;4],pub fit:FitMode,
 pub text:String,pub font_size:f32,pub color:String,pub bg:bool,
 pub loop_media:bool,pub muted:bool,pub playing:bool,pub browser_w:u32,pub browser_h:u32,
 /// Percent of the canvas height; 0 follows `scale`.
 pub scale_y:f32,
 /// Clockwise degrees around the middle of the box.
 pub rotation:f32,pub flip_h:bool,pub flip_v:bool,pub sharp:bool,pub blend:Blend,
 /// Each -100 to 100, 0 leaves the picture as it is.
 pub brightness:f32,pub contrast:f32,pub saturation:f32,
 /// What the person calls it; only kept with clips, for the editor.
 pub name:String,
}
impl Layer {
 pub fn new(id:impl Into<String>,kind:LayerKind)->Self {
  Self {id:id.into(),kind,visible:false,locked:false,capture_cursor:true,show_border:false,
        opacity:100.,pos_x:0.,pos_y:0.,scale:100.,crop:[0.;4],fit:FitMode::Contain,text:String::new(),
        font_size:34.,color:"#ffffff".into(),bg:true,loop_media:true,muted:true,playing:true,browser_w:800,browser_h:600,
        scale_y:0.,rotation:0.,flip_h:false,flip_v:false,sharp:false,blend:Blend::Normal,brightness:0.,contrast:0.,saturation:0.,name:String::new()}
 }
}
impl Transition {
 /// Validate the UI request without silent unknown→Cut or narrowing a large duration.
 /// Caller verifies that present JSON fields actually have string / unsigned integer types.
 pub fn from_ui(name:Option<&str>,duration_ms:Option<u64>)->Result<Self,String>{
  if duration_ms.is_some_and(|ms| !(50..=1000).contains(&ms)){return Err("Transition duration must be 50 through 1000 ms".into())}
  match name.unwrap_or("cut"){
   "cut"=>Ok(Self::Cut),
   "fade"=>Ok(Self::Fade{ms:duration_ms.unwrap_or(250) as u32}),
   _=>Err("Unrecognized transition; choose Cut or Fade".into()),
  }
 }
}
/// Native keeps one mutable texture source per layer ID across both sides of a fade.
/// Geometry is per-scene and can legitimately differ; texture-producing settings cannot.
#[derive(Debug,Clone,PartialEq)]pub(crate) enum FadeSource {
 Text(String,u32,String,bool), Window(LayerKind,bool,bool), Media(bool,bool,bool),
 Browser(u32,u32), Camera(String), Fixed(LayerKind),
}
impl FadeSource {fn of(l:&Layer)->Self{match l.kind{
 LayerKind::Text|LayerKind::Pad=>Self::Text(l.text.clone(),l.font_size.to_bits(),l.color.to_ascii_lowercase(),l.bg),
 LayerKind::Window|LayerKind::Game=>Self::Window(l.kind,l.capture_cursor,l.show_border),
 LayerKind::Media=>Self::Media(l.loop_media,l.playing,l.muted),
 LayerKind::Camera=>Self::Camera(l.text.clone()),
 LayerKind::Browser=>Self::Browser(l.browser_w,l.browser_h),k=>Self::Fixed(k),
}}}
#[derive(Clone,Debug)]
pub struct Scene { pub id:String,pub preview_generation:u64,pub transition:Transition,pub layers:Vec<Layer> }
#[derive(Clone,Debug)]
pub struct AudioRoute { pub id:String,pub label:String,pub gain_db:f32,pub muted:bool,pub enabled:bool,/// Noise filter: 0 off, 1 light, 2 strong.
 pub filter:u8 }
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct Profile { pub native_size:bool,pub width:u32,pub height:u32,pub fps:u32,pub bitrate_mbps:u32,pub replay_ms:u32,pub encoder_id:String,
 /// Keeps the replay in a private temporary file instead of memory.
 pub on_drive:bool,
 /// A recording begins with what the replay holds.
 pub with_replay:bool,
 /// Also keeps what lies over the game apart, so it can be moved later.
 pub parts:bool }
impl Default for Profile { fn default()->Self {Self{native_size:false,width:1920,height:1080,fps:60,bitrate_mbps:16,replay_ms:30000,encoder_id:"auto".into(),on_drive:false,with_replay:false,parts:false}} }

/// Which part of the replay a clip gets. The default is everything that is kept.
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub struct Part { /// Only the last moments; 0 is all.
 pub last_ms:u32,/// Keeps going this long after the press.
 pub after_ms:u32,/// Nothing that an earlier clip already has.
 pub fresh:bool }
#[derive(Clone,Debug)]
pub enum EngineCommand {
 EncoderOptions,Status,/// Meters for the chosen sound devices while nothing records.
 Watch(bool),/// The virtual camera that other programs can show.
 CameraOut(bool),Scene(Scene),Audio(Vec<AudioRoute>),
 Preview {enabled:bool,max_w:u32,max_h:u32,fps:u32},
 Arm(Profile),RecordStart(Profile),RecordStop,Save(Part),Stop,
 /// Ends replay only; a running recording continues.
 Disarm,
 /// Writes a PNG with this plain file name into the clip folder: the whole picture, or one source.
 Screenshot{name:String,layer:Option<String>},

}
#[derive(Clone,Debug)]
enum SourceLease {
 Window(WindowLease),Display(DisplayLease),Camera(CameraLease),CameraDevice(CameraDeviceLease),
 Asset{kind:LayerKind,path:PathBuf},Browser{url:String,frame_root:PathBuf},
}
#[derive(Clone,Debug)]
struct Revision<T>{rev:u64,value:T}
#[derive(Clone,Debug)]
struct AudioLease{endpoint:String,flow:Flow}
type Fingerprint=Vec<(String,u64)>;
type AudioFingerprint=Vec<(String,u64,String)>;
pub(crate) enum Effect { None,Scene{generation:u64,id:String,active:Fingerprint,crossfade:Vec<FadeSource>,hold_outgoing:bool},Audio(AudioFingerprint) }
pub(crate) struct Prepared{pub value:Value,pub effect:Effect}

pub struct CaptureGate {
 output_dir:PathBuf, revision:u64, browser_jobs:browser_frames::Jobs, owner:std::sync::Arc<()>, outgoing:Fingerprint,
 layers:HashMap<String,Revision<SourceLease>>, audio:HashMap<String,Revision<AudioLease>>,
 scene_gen:u64,scene_id:Option<String>,crossfade:Vec<FadeSource>,active:Fingerprint,active_audio:AudioFingerprint,encoders:HashSet<String>,
}
fn valid_str(s:&str,max:usize)->bool{!s.is_empty()&&s.len()<=max&&!s.contains('\0')}
fn valid_num(v:f32,min:f32,max:f32)->bool{v.is_finite()&&v>=min&&v<=max}
fn local_native_path(path:&Path)->R<String>{
 let s=path.to_str().ok_or("non-Unicode path")?;
 let path=s.strip_prefix(r"\\?\").unwrap_or(s);
 let b=path.as_bytes();
 if b.len()<3||!b[0].is_ascii_alphabetic()||b[1]!=b':'||b[2]!=b'\\'||!valid_str(path,2048){
  return Err("local canonical drive path required".into());
 }
 Ok(path.into())
}
fn canonical_local(path:&Path,directory:bool)->R<PathBuf>{
 let p=fs::canonicalize(path).map_err(|_|"approved path not found")?;
 local_native_path(&p)?;
 if (directory&&!p.is_dir())||(!directory&&!p.is_file()){return Err("approved path type incorrect".into())}
 Ok(p)
}
fn unchanged(p:&Path,directory:bool)->R<String>{
 if canonical_local(p,directory)?!=p{return Err("approved path identity changed".into())}
 local_native_path(p)
}
impl CaptureGate {
 /// Pass only the trusted host/user-approved, already existing clip directory.
 /// Do not instantiate from a renderer-supplied path.
 pub fn new(approved_output_dir:impl AsRef<Path>)->R<Self>{
  Ok(Self{output_dir:canonical_local(approved_output_dir.as_ref(),true)?,revision:0,browser_jobs:Default::default(),owner:std::sync::Arc::new(()),outgoing:Vec::new(),
      layers:HashMap::new(),audio:HashMap::new(),scene_gen:0,scene_id:None,crossfade:Vec::new(),active:Vec::new(),active_audio:Vec::new(),
      encoders:HashSet::new()})
 }
 fn next_rev(&mut self)->R<u64>{self.revision=self.revision.checked_add(1).ok_or("lease generation exhausted")?;Ok(self.revision)}
 fn grant(&mut self,layer_id:&str,value:SourceLease)->R<()>{
  if !valid_str(layer_id,128){return Err("invalid source ID".into())}
  let rev=self.next_rev()?;self.browser_jobs.forget(layer_id);self.layers.insert(layer_id.into(),Revision{rev,value});Ok(())
 }
 /// Trusted host only: HWND/PID/process birth must come from a fresh real picker,
 /// not from renderer preferences. Native engine also rechecks this identity.
 pub fn authorize_window(&mut self,id:&str,lease:WindowLease)->R<()>{
  if lease.hwnd==0||lease.pid==0||lease.process_birth_filetime==0{return Err("window identity incomplete".into())}
  self.grant(id,SourceLease::Window(lease))
 }
 pub fn authorize_display(&mut self,id:&str,lease:DisplayLease)->R<()>{
  if lease.hmonitor==0||!valid_str(&lease.device,256)||lease.left>=lease.right||lease.top>=lease.bottom{return Err("display identity incomplete".into())}
  self.grant(id,SourceLease::Display(lease))
 }
 pub fn authorize_camera(&mut self,id:&str,lease:CameraLease)->R<()>{
  if !valid_str(&lease.name,512)||lease.index>1024{return Err("camera selection invalid".into())}
  self.grant(id,SourceLease::Camera(lease))
 }
 pub fn authorize_camera_device(&mut self,id:&str,lease:CameraDeviceLease)->R<()>{
  if !valid_str(&lease.name,512)||lease.index>1024||!valid_str(&lease.symbolic_link,8192){return Err("invalid exact camera identity".into())}
  self.grant(id,SourceLease::CameraDevice(lease))
 }
 /// Retire a grant only once neither the incoming nor outgoing program uses it.
 pub fn forget_inactive_source(&mut self,id:&str)->bool{
  if self.active.iter().chain(&self.outgoing).any(|(s,_)|s==id){return false}
  self.browser_jobs.forget(id);self.layers.remove(id);true
 }
 /// Pass the exact path returned by a trusted native file picker.
 pub fn authorize_asset(&mut self,id:&str,kind:LayerKind,path:impl AsRef<Path>)->R<()>{
  if !matches!(kind,LayerKind::Image|LayerKind::Media){return Err("asset kind invalid".into())}
  let path=canonical_local(path.as_ref(),false)?;
  self.grant(id,SourceLease::Asset{kind,path})
 }
 /// Generated local HTML only. This reserved origin is a native scene binding key,
 /// never a URL for the host to resolve. An external URL needs a separate
 /// explicit consent/navigation policy before it can become an enabled source.
 pub fn authorize_generated_browser(&mut self,id:&str,frame_root:impl AsRef<Path>)->R<()>{
  let frame_root=canonical_local(frame_root.as_ref(),true)?;
  self.grant(id,SourceLease::Browser{url:"https://generated-overlay.invalid/local-fixture".into(),frame_root})
 }
 /// The URL is selected explicitly by the native studio UI. The recorder uses it
 /// as a texture identity; the isolated WebView owns navigation and pixels.
 pub fn authorize_browser(&mut self,id:&str,url:&str,frame_root:impl AsRef<Path>)->R<()>{
  if !valid_str(url,4096)||!url.starts_with("https://")&&!url.starts_with("http://"){return Err("invalid browser source URL".into())}
  let frame_root=canonical_local(frame_root.as_ref(),true)?;
  self.grant(id,SourceLease::Browser{url:url.into(),frame_root})
 }
 /// Endpoint and flow are obtained from the real native device list and a fresh
 /// explicit user selection; stored preferences alone never grant permission.
 fn authorize_audio(&mut self,id:&str,endpoint:&str,flow:Flow)->R<()>{
  if !valid_str(id,128)||!valid_str(endpoint,1024){return Err("audio identity invalid".into())}
  let rev=self.next_rev()?;
  self.audio.insert(id.into(),Revision{rev,value:AudioLease{endpoint:endpoint.into(),flow}});Ok(())
 }
 /// Host must immediately issue Stop and replace/disable preview when revoking
 /// an active source or route. These methods invalidate subsequent arming.
 #[cfg(test)] fn revoke_source(&mut self,id:&str){self.layers.remove(id);}
 pub fn revoke_audio(&mut self,id:&str){self.audio.remove(id);}
 pub fn revoke_all(&mut self){self.browser_jobs.revoke_all();self.layers.clear();self.audio.clear();self.active.clear();self.outgoing.clear();self.crossfade.clear();self.scene_id=None;self.active_audio.clear();}
 /// Only pass an encoder_options event obtained from the actual native owner.
 pub fn update_encoder_options(&mut self,event:&Value)->R<()>{
  if event["event"]!="encoder_options"{return Err("not an encoder discovery event".into())}
  // A refresh replaces the previous inventory, including when discovery failed.
  // "auto" is a policy, not an available encoder in its own right.
  self.encoders.clear();
  if event.get("error").is_some_and(|v|!v.is_null()){return Ok(())}
  let entries=event["options"].as_array().ok_or("encoder options missing")?;
  let mut ids=HashSet::new();
  for v in entries{
   let id=v["id"].as_str().filter(|s|valid_str(s,4096)).ok_or("bad encoder ID")?;
   if !ids.insert(id.to_owned()){return Err("duplicate encoder ID".into())}
  }
  if ids.iter().any(|id|id!="auto"){self.encoders=ids;}
  Ok(())
 }
 fn scene_current(&self)->bool{
  !self.active.is_empty()&&self.active.iter().chain(&self.outgoing).all(|(id,rev)|*rev==0||self.layers.get(id).is_some_and(|l|l.rev==*rev))
 }
 fn audio_current(&self)->bool{
  self.active_audio.iter().all(|(id,rev,_)|self.audio.get(id).is_some_and(|l|l.rev==*rev))
 }
 fn profile(&self,p:&Profile,cmd:&str)->R<Value>{
  // An empty scene that was chosen records black; one that was revoked does not count.
  let blank=self.active.is_empty()&&self.outgoing.is_empty()&&self.scene_id.as_deref().is_some_and(|s|s!="native-idle");
  if !(blank||self.scene_current())||!self.audio_current(){return Err("explicit current source/audio selection required".into())}
  if !(64..=3840).contains(&p.width)||!(64..=3840).contains(&p.height)||p.width%2!=0||p.height%2!=0
    ||!matches!(p.fps,30|60)||!(2..=80).contains(&p.bitrate_mbps)||!(5000..=1_860_000).contains(&p.replay_ms){return Err("This size, frame rate, bitrate or replay length cannot be recorded. Choose another in Settings, Recording.".into())}
  if !self.encoders.contains(&p.encoder_id){return Err("No video encoder is ready on this PC. Check Settings, Recording.".into())}
  Ok(json!({"cmd":cmd,"nativeSize":p.native_size,"width":p.width,"height":p.height,"fps":p.fps,
   "bitrateMbps":p.bitrate_mbps,"replayMs":p.replay_ms,"encoderId":p.encoder_id,"onDrive":p.on_drive,"withReplay":p.with_replay,"parts":p.parts,
   "outDir":unchanged(&self.output_dir,true)?}))
 }
 fn scene(&self,scene:&Scene)->R<Prepared>{
  if !valid_str(&scene.id,128)||scene.layers.len()>16||scene.preview_generation<self.scene_gen||scene.preview_generation>i64::MAX as u64{return Err("scene identity/generation invalid".into())}
  let (transition,fade_ms)=match scene.transition{Transition::Cut=>("cut",250),Transition::Fade{ms} if (50..=1000).contains(&ms)=>("fade",ms),_=>return Err("fade duration invalid".into())};
  let mut seen=HashSet::new();let mut active=Vec::new();let mut layers=Vec::new();let mut crossfade=Vec::new();
  for l in &scene.layers {
   if !valid_str(&l.id,128)||!seen.insert(l.id.clone())||!valid_num(l.opacity,0.,100.)||
    !valid_num(l.pos_x,-150.,150.)||!valid_num(l.pos_y,-150.,150.)||!valid_num(l.scale,1.,400.)||
    !valid_num(l.scale_y,0.,400.)||!valid_num(l.rotation,-360.,360.)||[l.brightness,l.contrast,l.saturation].iter().any(|v|!valid_num(*v,-100.,100.))||
    l.crop.iter().any(|v|!valid_num(*v,0.,90.))||l.crop[0]+l.crop[1]>95.||l.crop[2]+l.crop[3]>95.||
    l.text.len()>8192||l.text.contains('\0')||!valid_num(l.font_size,8.,200.)||
    l.color.len()!=7||!l.color.starts_with('#')||!l.color.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)||
    !(64..=3840).contains(&l.browser_w)||!(64..=2160).contains(&l.browser_h) {
    return Err("source geometry/properties invalid".into());
   }
   let mut value=json!({"id":l.id,"kind":l.kind.as_str(),"visible":l.visible,"locked":l.locked,
    "captureCursor":l.capture_cursor,"showBorder":l.show_border,"opacity":l.opacity,
    "posX":l.pos_x,"posY":l.pos_y,"scale":l.scale,"cropL":l.crop[0],"cropR":l.crop[1],"cropT":l.crop[2],"cropB":l.crop[3],"fitMode":l.fit.as_str(),
    "text":l.text,"fontSize":l.font_size,"color":l.color,"bg":l.bg,"loop":l.loop_media,"muted":l.muted,"playing":l.playing,
    "browserW":l.browser_w,"browserH":l.browser_h,
    "scaleY":l.scale_y,"rotation":l.rotation,"flipH":l.flip_h,"flipV":l.flip_v,"sharp":l.sharp,"blend":l.blend as u8,
    "brightness":l.brightness,"contrast":l.contrast,"saturation":l.saturation,"name":l.name.chars().filter(|c|!c.is_control()).take(60).collect::<String>()});
   if l.visible {
    crossfade.push(FadeSource::of(l));
    if l.kind.is_drawn() { active.push((l.id.clone(),0)); }
    else {
     let lease=self.layers.get(&l.id).ok_or("visible source requires a fresh trusted picker lease")?;
     match (&lease.value,l.kind){
      (SourceLease::Window(w),LayerKind::Game|LayerKind::Window)=>{
       value["hwnd"]=json!(w.hwnd.to_string());value["pid"]=json!(w.pid);
       value["processBirthFiletime"]=json!(w.process_birth_filetime.to_string());
      }
      (SourceLease::Display(d),LayerKind::Display)=>{
       value["hmonitor"]=json!(d.hmonitor.to_string());value["monitorDevice"]=json!(d.device);
       value["monitorLeft"]=json!(d.left);value["monitorTop"]=json!(d.top);
       value["monitorRight"]=json!(d.right);value["monitorBottom"]=json!(d.bottom);
      }
      (SourceLease::Camera(c),LayerKind::Camera)=>{value["cameraName"]=json!(c.name);value["cameraIndex"]=json!(c.index);}
      (SourceLease::CameraDevice(c),LayerKind::Camera)=>{value["cameraName"]=json!(c.name);value["cameraIndex"]=json!(c.index);value["cameraSymbolicLink"]=json!(c.symbolic_link);}
      (SourceLease::Asset{kind,path},requested) if *kind==requested=>{value["filePath"]=json!(unchanged(path,false)?);}
      (SourceLease::Browser{url,..},LayerKind::Browser)=>{value["url"]=json!(url);}
      _=>return Err("source kind does not match trusted lease".into()),
     }
     active.push((l.id.clone(),lease.rev));
    }
   }
   layers.push(value);
  }
  let switching=self.scene_id.as_ref().is_some_and(|id|id!=&scene.id);
  let hold_outgoing=matches!(scene.transition,Transition::Fade{..}) && self.scene_id.as_deref()!=Some(scene.id.as_str());
  if hold_outgoing{
   if !self.scene_current()||self.scene_id.is_none(){return Err("No current outgoing grants for Fade; choose Cut".into())}
   for ((id,_),incoming) in active.iter().zip(&crossfade){
    if let Some(i)=self.active.iter().position(|(old,_)|old==id){
     if self.crossfade.get(i)!=Some(incoming){return Err("A shared layer changes its texture during Fade. Use distinct layer IDs or Cut.".into())}
    }
   }
  }
  if (switching||active!=self.active)&&scene.preview_generation==self.scene_gen{return Err("changed source bindings require a new preview generation".into())}
  Ok(Prepared{value:json!({"cmd":"scene","plan":{"sceneId":scene.id,"previewGeneration":scene.preview_generation,"transition":transition,"fadeMs":fade_ms,"layers":layers}}),
   effect:Effect::Scene{generation:scene.preview_generation,id:scene.id.clone(),active,crossfade,hold_outgoing}})
 }
 fn audio_plan(&self,routes:&[AudioRoute])->R<Prepared>{
  if routes.len()>8{return Err("too many audio routes".into())}
  let mut active=Vec::new();let mut channels=Vec::new();let mut ids=HashSet::new();let mut endpoints=HashSet::new();
  for r in routes{
   if !valid_str(&r.id,128)||!ids.insert(r.id.clone())||!valid_str(&r.label,256)||!valid_num(r.gain_db,-60.,12.){return Err("audio route invalid".into())}
   if !r.enabled{continue}
   let lease=self.audio.get(&r.id).ok_or("audio route requires explicit fresh selection")?;
   if !endpoints.insert(lease.value.endpoint.clone()){return Err("duplicate audio endpoint".into())}
   channels.push(json!({"id":r.id,"endpoint":lease.value.endpoint,"label":r.label,"flow":lease.value.flow.as_str(),"gainDb":r.gain_db,"muted":r.muted,"enabled":true,"filter":r.filter.min(2)}));
   active.push((r.id.clone(),lease.rev,r.label.clone()));
  }
  Ok(Prepared{value:json!({"cmd":"audio","channels":channels}),effect:Effect::Audio(active)})
 }
 pub(crate) fn prepare(&self,command:&EngineCommand)->R<Prepared>{
  let value=match command{
   EngineCommand::EncoderOptions=>json!({"cmd":"encoder_options"}),
   EngineCommand::Status=>json!({"cmd":"status"}),
   EngineCommand::Watch(on)=>json!({"cmd":"watch","on":on}),
   EngineCommand::CameraOut(on)=>json!({"cmd":"camera_out","on":on}),
   EngineCommand::Scene(scene)=>return self.scene(scene),
   EngineCommand::Audio(routes)=>return self.audio_plan(routes),
   EngineCommand::Preview{enabled,max_w,max_h,fps}=>{
    if *enabled&&!self.scene_current(){return Err("preview requires explicit current source selection".into())}
    if !(320..=1920).contains(max_w)||!(180..=1080).contains(max_h)||!(1..=60).contains(fps){return Err("preview profile exceeds bounded buffer".into())}
    json!({"cmd":"preview","enabled":enabled,"maxW":max_w,"maxH":max_h,"fps":fps})
   }
   EngineCommand::Arm(p)=>self.profile(p,"arm")?,
   EngineCommand::RecordStart(p)=>self.profile(p,"record_start")?,
   EngineCommand::RecordStop=>json!({"cmd":"record_stop"}),
   EngineCommand::Save(_) if (!self.active.is_empty()||!self.outgoing.is_empty())&&!self.scene_current()=>return Err("video source changed; stop before saving".into()),
   EngineCommand::Save(_) if !self.audio_current()=>return Err("audio source changed; stop before saving".into()),
   EngineCommand::Save(p)=>{
    if p.last_ms>1_860_000||p.after_ms>60_000{return Err("This clip length cannot be saved".into())}
    json!({"cmd":"save","outDir":unchanged(&self.output_dir,true)?,"lastMs":p.last_ms,"afterMs":p.after_ms,"fresh":p.fresh})
   }
   EngineCommand::Stop=>json!({"cmd":"stop"}),
   EngineCommand::Disarm=>json!({"cmd":"disarm"}),
   EngineCommand::Screenshot{name,layer}=>{
    if name.len()>120||!name.ends_with(".png")||!name.bytes().all(|b|b.is_ascii_alphanumeric()||b"-_ .".contains(&b))||name.starts_with('.'){return Err("invalid picture name".into())}
    if !self.scene_current(){return Err("choose a source first".into())}
    if layer.as_ref().is_some_and(|l|!self.active.iter().any(|(id,_)|id==l)){return Err("that source is not showing".into())}
    let folder=PathBuf::from(unchanged(&self.output_dir,true)?);
    let path=folder.join(name);
    if path.exists(){return Err("a picture with this name already exists".into())}
    json!({"cmd":"screenshot","path":path.to_str().ok_or("clip folder name is not readable")?,"layer":layer.as_deref().unwrap_or("")})
   }

  };
  Ok(Prepared{value,effect:Effect::None})
 }
 pub(crate) fn preserves_audio_topology(&self,effect:&Effect)->bool{
  // New tracks may follow the running ones; those stay as they are.
  match effect { Effect::Audio(active)=>active.starts_with(&self.active_audio), _=>true }
 }
 pub(crate) fn commit(&mut self,effect:Effect){
  match effect{Effect::None=>{},Effect::Scene{generation,id,active,crossfade,hold_outgoing}=>{
    self.browser_jobs.scene_changed(&active);self.scene_gen=generation;self.scene_id=Some(id);
    // The ABI lacks a fade-complete signal: retain outgoing ownership until another
    // accepted scene supersedes the fade. Never release it on a wall-clock timer.
    let old=std::mem::replace(&mut self.active,active);self.outgoing=if hold_outgoing{old}else{Vec::new()};self.crossfade=crossfade;
   },
   Effect::Audio(active)=>self.active_audio=active}
 }
}
#[cfg(test)]
mod tests{
 use super::*;
 fn temp_gate()->CaptureGate { CaptureGate::new(env!("CARGO_MANIFEST_DIR")).unwrap() }
 #[test] fn mock_active_window_lease_and_revoke(){
  let mut gate=temp_gate();
  let mut l=Layer::new("w",LayerKind::Window);l.visible=true;
  let mut scene=Scene{id:"test".into(),preview_generation:1,transition:Transition::Cut,layers:vec![l]};
  assert!(gate.prepare(&EngineCommand::Scene(scene.clone())).is_err());
  gate.authorize_window("w",WindowLease{hwnd:987,pid:123,process_birth_filetime:133456789012345678}).unwrap();
  let p=gate.prepare(&EngineCommand::Scene(scene.clone())).unwrap();
  assert_eq!(p.value["plan"]["layers"][0]["processBirthFiletime"],"133456789012345678");
  gate.commit(p.effect);
  gate.update_encoder_options(&json!({"event":"encoder_options","options":[{"id":"auto"},{"id":"test-hw"}]})).unwrap();
  let profile=gate.prepare(&EngineCommand::Arm(Profile::default())).unwrap();
  assert_eq!(profile.value["cmd"],"arm");assert_eq!(profile.value["outDir"].as_str().unwrap(), local_native_path(&gate.output_dir).unwrap());
  gate.revoke_source("w");
  assert!(gate.prepare(&EngineCommand::Arm(Profile::default())).is_err());
  scene.layers[0].visible=false;scene.preview_generation=2;
  let p=gate.prepare(&EngineCommand::Scene(scene)).unwrap();assert!(p.value["plan"]["layers"][0].get("hwnd").is_none());
 }
 #[test] fn a_controller_needs_no_device(){
  let mut gate=temp_gate();
  let mut l=Layer::new("p",LayerKind::Pad);l.visible=true;l.text="xbox shell=#112233".into();
  let scene=|l:&Layer|EngineCommand::Scene(Scene{id:"x".into(),preview_generation:1,transition:Transition::Cut,layers:vec![l.clone()]});
  let p=gate.prepare(&scene(&l)).unwrap();assert_eq!(p.value["plan"]["layers"][0]["kind"],"pad");
  l.text="a".repeat(8193);assert!(gate.prepare(&scene(&l)).is_err());
 }
 #[test] fn mock_audio_and_encoder_selection(){
  let mut gate=temp_gate();let r=AudioRoute{id:"a".into(),label:"Game".into(),gain_db:0.,muted:false,enabled:true,filter:0};
  assert!(gate.prepare(&EngineCommand::Audio(vec![r.clone()])).is_err());
  gate.authorize_audio("a","synthetic-endpoint",Flow::Render).unwrap();
  let p=gate.prepare(&EngineCommand::Audio(vec![r])).unwrap();assert_eq!(p.value["channels"][0]["endpoint"],"synthetic-endpoint");gate.commit(p.effect);
  let mut l=Layer::new("text",LayerKind::Text);l.visible=true;
  let p=gate.prepare(&EngineCommand::Scene(Scene{id:"x".into(),preview_generation:1,transition:Transition::Cut,layers:vec![l]})).unwrap();gate.commit(p.effect);
  let mut profile=Profile{encoder_id:"not-detected".into(),..Default::default()};
  assert!(gate.prepare(&EngineCommand::Arm(profile.clone())).is_err());
  gate.update_encoder_options(&json!({"event":"encoder_options","options":[{"id":"hardware-backed","name":"test"}]})).unwrap();
  profile.encoder_id="hardware-backed".into();assert!(gate.prepare(&EngineCommand::Arm(profile.clone())).is_ok());
  gate.revoke_audio("a");assert!(gate.prepare(&EngineCommand::Arm(profile)).is_err());
 }
 #[test] fn mock_display_and_source_generation(){
  let mut gate=temp_gate();gate.authorize_display("d",DisplayLease{hmonitor:4,device:"FIXTURE".into(),left:-1920,top:0,right:0,bottom:1080}).unwrap();
  let mut l=Layer::new("d",LayerKind::Display);l.visible=true;
  let mut s=Scene{id:"x".into(),preview_generation:1,transition:Transition::Cut,layers:vec![l]};
  let p=gate.prepare(&EngineCommand::Scene(s.clone())).unwrap();assert_eq!(p.value["plan"]["layers"][0]["monitorLeft"],-1920);gate.commit(p.effect);
  gate.authorize_display("d",DisplayLease{hmonitor:5,device:"OTHER".into(),left:0,top:0,right:1920,bottom:1080}).unwrap();
  assert!(gate.prepare(&EngineCommand::Scene(s.clone())).is_err());
  s.preview_generation=2;assert!(gate.prepare(&EngineCommand::Scene(s)).is_ok());
 }
 #[test] fn busy_audio_topology_distinguishes_label_and_gain(){
  let mut gate=temp_gate();gate.authorize_audio("a","endpoint",Flow::Render).unwrap();
  let route=AudioRoute{id:"a".into(),label:"Game".into(),gain_db:0.,muted:false,enabled:true,filter:0};
  let p=gate.prepare(&EngineCommand::Audio(vec![route.clone()])).unwrap();gate.commit(p.effect);
  let altered=gate.prepare(&EngineCommand::Audio(vec![AudioRoute{gain_db:-6.,muted:true,..route.clone()}])).unwrap();
  assert!(gate.preserves_audio_topology(&altered.effect));
  let renamed=gate.prepare(&EngineCommand::Audio(vec![AudioRoute{label:"Changed".into(),..route}])).unwrap();
  assert!(!gate.preserves_audio_topology(&renamed.effect));
  gate.authorize_audio("b","second",Flow::Capture).unwrap();
  let (a,b)=(AudioRoute{id:"a".into(),label:"Game".into(),gain_db:0.,muted:false,enabled:true,filter:0},AudioRoute{id:"b".into(),label:"Mic".into(),gain_db:0.,muted:false,enabled:true,filter:0});
  let more=gate.prepare(&EngineCommand::Audio(vec![a.clone(),b.clone()])).unwrap();
  assert!(gate.preserves_audio_topology(&more.effect));
  for wrong in [vec![b.clone(),a],vec![b],vec![]]{
   let p=gate.prepare(&EngineCommand::Audio(wrong)).unwrap();assert!(!gate.preserves_audio_topology(&p.effect));
  }
 }
 #[test] fn auto_requires_discovered_hardware_and_failed_refresh_revokes_stale_options(){
  let mut gate=temp_gate();
  let mut l=Layer::new("fixture",LayerKind::Text);l.visible=true;
  let s=Scene{id:"s".into(),preview_generation:1,transition:Transition::Cut,layers:vec![l]};
  let p=gate.prepare(&EngineCommand::Scene(s)).unwrap();gate.commit(p.effect);
  let arm=EngineCommand::Arm(Profile::default());
  let manual=EngineCommand::Arm(Profile{encoder_id:"test-hw".into(),..Default::default()});
  assert!(gate.prepare(&arm).is_err());
  let healthy=json!({"event":"encoder_options","options":[{"id":"auto"},{"id":"test-hw"}]});
  for event in [json!({"event":"encoder_options","options":[]}),
                json!({"event":"encoder_options","options":[{"id":"auto"}]}),
                json!({"event":"encoder_options","options":[{"id":"auto"},{"id":"test-hw"}],"error":"offline"}),
                json!({"event":"encoder_options","options":[{"id":"auto"},{}]}),
                json!({"event":"encoder_options","options":[{"id":"test-hw"},{"id":"test-hw"}]})]{
   gate.update_encoder_options(&healthy).unwrap();
   assert!(gate.prepare(&arm).is_ok()&&gate.prepare(&manual).is_ok());
   let _=gate.update_encoder_options(&event);
   assert!(gate.prepare(&arm).is_err()&&gate.prepare(&manual).is_err());
  }
 }
 #[test] fn no_raw_paths_no_duplicate_audio(){
  let mut gate=temp_gate();
  let mut l=Layer::new("asset",LayerKind::Image);l.visible=true;
  assert!(gate.prepare(&EngineCommand::Scene(Scene{id:"x".into(),preview_generation:1,transition:Transition::Cut,layers:vec![l]})).is_err());
  assert!(gate.authorize_asset("asset",LayerKind::Image,Path::new(r"Z:\no-such-file")).is_err());
  let r=AudioRoute{id:"a".into(),label:"A".into(),gain_db:0.,muted:false,enabled:true,filter:0};
  let r2=AudioRoute{id:"b".into(),..r.clone()};
  gate.authorize_audio("a","same",Flow::Capture).unwrap();gate.authorize_audio("b","same",Flow::Capture).unwrap();
  assert!(gate.prepare(&EngineCommand::Audio(vec![r,r2])).is_err());
 }
}
