//! Native immediate-mode UI adapter. Owned by one recorder worker, never by a wry/DOM
//! renderer. Trusted native pickers deliver fresh OS-validated selections; saved
//! preferences are layout drafts and must never call approval methods automatically.
use crate::{CaptureGate, EngineCommand, NativeEngine, NativeEvent, ExternalPreviewBuffer};
use crate::gate::{AudioRoute,CameraDeviceLease,DisplayLease,Layer,LayerKind,Profile,Scene,Transition,WindowLease};
use std::{cell::UnsafeCell,collections::{HashMap,HashSet},path::{Path,PathBuf},ptr::NonNull,rc::Rc};
type R<T> = Result<T,String>;

/// Engine port also permits deterministic, device-free tests against the real
/// CaptureGate validation. Only NativeEngine is used for actual recording.
pub trait RecorderPort {
    fn submit(&mut self, gate:&mut CaptureGate, command:EngineCommand)->R<()>;
    fn revoke_and_stop(&mut self,gate:&mut CaptureGate)->R<()>;
}
impl RecorderPort for NativeEngine {
    fn submit(&mut self,g:&mut CaptureGate,c:EngineCommand)->R<()>{self.command(g,c)}
    fn revoke_and_stop(&mut self,g:&mut CaptureGate)->R<()>{self.revoke_all_and_stop(g)}
}

/// These identities are privileged: construct only from an explicit, current OS
/// selection confirmed on the native shell. A visible layer cannot fabricate one.
#[derive(Clone,Debug)]
pub enum ConfirmedSource {
    /// A web address typed and confirmed by the person; frames is a private folder.
    Browser{url:String,frames:PathBuf},
    Window(WindowLease),
    Display(DisplayLease),
    Camera(CameraDeviceLease),
    Asset(PathBuf),
    /// Local generated fixture only. An actual Browser renderer and separate
    /// navigation consent must be integrated before enabling website sources.
    LocalBrowserFixture(PathBuf),
}
#[derive(Clone,Debug,PartialEq,Eq,Hash)]
struct Key {scene:String,row:String}
impl Key {
    fn new(scene:&str,row:&str)->R<Self>{
        if !valid_key(scene)||!valid_key(row){return Err("Invalid scene or source key".into())}
        Ok(Self{scene:scene.into(),row:row.into()})
    }
}
fn valid_key(s:&str)->bool{!s.is_empty()&&s.len()<=48&&s.bytes().all(|x|x.is_ascii_alphanumeric()||matches!(x,b'_'|b'-'))}
#[derive(Clone)]
struct Binding {id:String,kind:LayerKind}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum ReplayPhase {Idle,Arming,Armed,Stopping,Failed}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum RecordingPhase {Idle,Starting,Recording,Stopping}
pub struct NativeUiRuntime {
    gate:CaptureGate, bindings:HashMap<Key,Binding>, serial:u64, generation:u64,
    current:Option<Scene>, active:HashSet<Key>, outgoing:HashSet<Key>, preview:bool,
    replay:ReplayPhase, recording:RecordingPhase, ready:bool, saving:bool, disarming:bool,
    poisoned:bool,
}
impl NativeUiRuntime {
    pub fn new(approved_output:&Path)->R<Self>{Ok(Self{
        gate:CaptureGate::new(approved_output)?,bindings:HashMap::new(),serial:0,generation:0,
        current:None,active:HashSet::new(),outgoing:HashSet::new(),preview:false,
        replay:ReplayPhase::Idle,recording:RecordingPhase::Idle,ready:false,saving:false,disarming:false,poisoned:false
    })}
    pub fn replay(&self)->ReplayPhase{self.replay}
    pub fn recording(&self)->RecordingPhase{self.recording}
    pub fn can_save(&self)->bool{!self.poisoned&&self.replay==ReplayPhase::Armed&&self.ready&&!self.saving}
    pub fn saving(&self)->bool{self.saving}
    /// Something was asked to end and the recorder has not confirmed it yet.
    pub fn stopping(&self)->bool{self.replay==ReplayPhase::Stopping||self.recording==RecordingPhase::Stopping}
    /// The clip writer reported a failure; capture itself is unaffected.
    pub fn save_failed(&mut self){self.saving=false;}
    pub fn preview_enabled(&self)->bool{self.preview}
    /// Worker-side access for the already-checked EndpointPicker and browser
    /// ticket methods. Do not pass this to untrusted IPC or deserialize authority.
    pub fn source_id(&self,scene:&str,row:&str)->Option<String>{self.bindings.get(&Key::new(scene,row).ok()?).map(|b|b.id.clone())}
    pub fn gate_mut(&mut self)->&mut CaptureGate{&mut self.gate}
    fn check(&self)->R<()>{if self.poisoned{Err("Recorder failed; close its worker before recovery".into())}else{Ok(())}}
    fn next_generation(&mut self)->R<u64>{
        self.generation=self.generation.checked_add(1).filter(|g|*g<=i64::MAX as u64).ok_or("Preview generation exhausted")?;
        Ok(self.generation)
    }
    pub fn discover(&mut self,port:&mut impl RecorderPort)->R<()>{self.check()?;port.submit(&mut self.gate,EngineCommand::EncoderOptions)}
    /// Do not reuse a row's previous authority when its device/file changes.
    /// If the row is live or is still on the outgoing side of a Fade, require
    /// the caller first to revoke it (which stops/disarms and clears all grants).
    pub fn approve_source(&mut self,scene:&str,row:&str,kind:LayerKind,pick:ConfirmedSource)->R<()>{
        self.check()?;
        let key=Key::new(scene,row)?;
        if self.active.contains(&key)||self.outgoing.contains(&key){return Err("Stop and revoke the active source before replacing it".into())}
        let next=self.serial.checked_add(1).ok_or("Source identity exhausted")?;
        let id=format!("{scene}/{row}/{next}");
        match (kind,pick){
            (LayerKind::Window|LayerKind::Game,ConfirmedSource::Window(w))=>self.gate.authorize_window(&id,w)?,
            (LayerKind::Display,ConfirmedSource::Display(d))=>self.gate.authorize_display(&id,d)?,
            (LayerKind::Camera,ConfirmedSource::Camera(c))=>self.gate.authorize_camera_device(&id,c)?,
            (LayerKind::Image|LayerKind::Media,ConfirmedSource::Asset(p))=>self.gate.authorize_asset(&id,kind,p)?,
            (LayerKind::Browser,ConfirmedSource::LocalBrowserFixture(p))=>self.gate.authorize_generated_browser(&id,p)?,
            (LayerKind::Browser,ConfirmedSource::Browser{url,frames})=>self.gate.authorize_browser(&id,&url,frames)?,
            _=>return Err("Confirmed source does not match this kind".into())
        }
        self.serial=next;
        if let Some(old)=self.bindings.insert(key,Binding{id,kind}){
            if !self.gate.forget_inactive_source(&old.id){self.poisoned=true;return Err("Prior source is still retained; stop recorder".into())}
        }
        Ok(())
    }
    /// Revocation is fail closed even across Fade. While live, no replacement
    /// source is selected, no retained replay can be silently saved, and preview
    /// is cleared. All physical selections then need renewed explicit approval.
    pub fn revoke_source(&mut self,port:&mut impl RecorderPort,scene:&str,row:&str)->R<()>{
        let k=Key::new(scene,row)?;
        if self.active.contains(&k)||self.outgoing.contains(&k){return self.invalidate(port)}
        if let Some(b)=self.bindings.remove(&k){
            if !self.gate.forget_inactive_source(&b.id){return self.invalidate(port)}
        }
        Ok(())
    }
    pub fn invalidate(&mut self,port:&mut impl RecorderPort)->R<()>{
        self.ready=false;self.saving=false;self.preview=false;self.disarming=false;
        self.current=None;self.active.clear();self.outgoing.clear();self.bindings.clear();
        self.replay=ReplayPhase::Stopping;self.recording=RecordingPhase::Stopping;
        if let Err(e)=port.revoke_and_stop(&mut self.gate){self.poisoned=true;self.replay=ReplayPhase::Failed;return Err(e)}
        let generation=self.next_generation()?;
        let idle=Scene{id:"native-idle".into(),preview_generation:generation,transition:Transition::Cut,layers:vec![]};
        if let Err(e)=port.submit(&mut self.gate,EngineCommand::Scene(idle)){self.poisoned=true;self.replay=ReplayPhase::Failed;return Err(e)}
        Ok(())
    }
    /// Accept a typed *layout only*. Discard the caller's preview generation and
    /// rewrite local IDs into scene-scoped, revisioned recorder identities.
    /// Hidden sources need no lease because they send no device handle.
    pub fn set_scene(&mut self,port:&mut impl RecorderPort,mut layout:Scene)->R<()>{
        self.check()?;
        if !valid_key(&layout.id)||layout.id=="native-idle"||layout.layers.len()>16{return Err("Invalid layout".into())}
        if self.stopping(){return Err("Wait for Stop to finish".into())}
        let mut seen=HashSet::new();
        let mut active=HashSet::new();
        for layer in &mut layout.layers{
            let key=Key::new(&layout.id,&layer.id)?;
            if !seen.insert(key.clone()){return Err("Duplicate source ID".into())}
            if !layer.visible || layer.kind==LayerKind::Text{
                layer.id=format!("{}/{}/draft",key.scene,key.row);
            }else{
                let b=self.bindings.get(&key).filter(|b|b.kind==layer.kind).ok_or("Select this source explicitly first")?;
                layer.id=b.id.clone();
            }
            if layer.visible{active.insert(key);}
        }
        let fade=matches!(layout.transition,Transition::Fade{..})
            && self.current.as_ref().is_some_and(|s|s.id!=layout.id);
        if matches!(layout.transition,Transition::Fade{..}) && self.current.is_none(){return Err("First scene must use Cut".into())}
        if fade&&active.is_empty(){return Err("Cannot fade to an empty program; use Cut".into())}
        if fade&&self.active.is_empty(){return Err("No outgoing scene; use Cut".into())}
        let preserve=self.current.as_ref().is_some_and(|old|same_preview_binding(old,&layout));
        layout.preview_generation=if preserve {self.generation}else{self.next_generation()?};
        port.submit(&mut self.gate,EngineCommand::Scene(layout.clone()))?;
        let previous=std::mem::replace(&mut self.active,active);
        self.outgoing=if fade{previous}else{HashSet::new()};
        self.current=Some(layout);
        if self.active.is_empty()&&self.preview{self.set_preview(port,false,1280,720,30)?;}
        Ok(())
    }
    pub fn set_preview(&mut self,port:&mut impl RecorderPort,enabled:bool,width:u32,height:u32,fps:u32)->R<()>{
        self.check()?;
        if enabled&&(width>1280||height>720){return Err("Native UI preview is bounded to 1280×720".into())}
        if enabled&&!self.preview{
            let mut current=self.current.clone().filter(|_|!self.active.is_empty()).ok_or("Select a source first")?;
            current.preview_generation=self.next_generation()?;current.transition=Transition::Cut;
            port.submit(&mut self.gate,EngineCommand::Scene(current.clone()))?;
            self.current=Some(current);self.outgoing.clear();
        }
        match port.submit(&mut self.gate,EngineCommand::Preview{enabled,max_w:width,max_h:height,fps}){
            Ok(())=>{self.preview=enabled;Ok(())},
            Err(e)=>{if !enabled{self.invalidate(port)?;}Err(e)}
        }
    }
    pub fn audio(&mut self,port:&mut impl RecorderPort,routes:Vec<AudioRoute>)->R<()>{self.check()?;port.submit(&mut self.gate,EngineCommand::Audio(routes))}
    /// A first capture needs a source. Replay and recording may join each other on an empty scene.
    fn nothing_to_start(&self)->bool{
        self.active.is_empty()&&(self.current.is_none()||self.replay==ReplayPhase::Idle&&self.recording==RecordingPhase::Idle)
    }
    pub fn arm(&mut self,port:&mut impl RecorderPort,profile:Profile)->R<()>{
        self.check()?;
        if self.replay!=ReplayPhase::Idle||!matches!(self.recording,RecordingPhase::Idle|RecordingPhase::Recording)||self.nothing_to_start(){return Err("Select a scene and wait for the recorder to be ready".into())}
        port.submit(&mut self.gate,EngineCommand::Arm(profile))?;
        self.replay=ReplayPhase::Arming;self.ready=false;Ok(())
    }
    pub fn start_recording(&mut self,port:&mut impl RecorderPort,profile:Profile)->R<()>{
        self.check()?;
        if self.recording!=RecordingPhase::Idle||!matches!(self.replay,ReplayPhase::Idle|ReplayPhase::Armed)||self.nothing_to_start(){return Err("Recorder is busy or has no source".into())}
        port.submit(&mut self.gate,EngineCommand::RecordStart(profile))?;
        self.recording=RecordingPhase::Starting;Ok(())
    }
    pub fn stop_recording(&mut self,port:&mut impl RecorderPort)->R<()>{
        if !matches!(self.recording,RecordingPhase::Starting|RecordingPhase::Recording){return Err("Recording is not running".into())}
        port.submit(&mut self.gate,EngineCommand::RecordStop)?;
        self.recording=RecordingPhase::Stopping;Ok(())
    }
    pub fn save(&mut self,port:&mut impl RecorderPort,part:crate::gate::Part)->R<()>{
        if !self.can_save(){return Err("Replay is not ready or another save is in progress".into())}
        port.submit(&mut self.gate,EngineCommand::Save(part))?;
        self.saving=true;Ok(())
    }
    /// Ends replay and empties its buffer. A running recording continues.
    pub fn stop_replay(&mut self,port:&mut impl RecorderPort)->R<()>{
        self.ready=false;
        if matches!(self.replay,ReplayPhase::Idle|ReplayPhase::Stopping){return Ok(())}
        if self.recording==RecordingPhase::Idle||self.poisoned{return self.stop(port)}
        if let Err(e)=port.submit(&mut self.gate,EngineCommand::Disarm){
            self.poisoned=true;self.replay=ReplayPhase::Failed;return Err(e)
        }
        self.replay=ReplayPhase::Stopping;self.disarming=true;Ok(())
    }
    /// Stop replay/recording, preserve explicitly chosen source layout. Source
    /// loss is different and must use invalidate()/revoke_source().
    pub fn stop(&mut self,port:&mut impl RecorderPort)->R<()>{
        self.ready=false;
        if self.recording==RecordingPhase::Stopping&&self.replay==ReplayPhase::Idle{return Ok(())}
        if self.replay==ReplayPhase::Idle&&self.recording==RecordingPhase::Idle{return Ok(())}
        // Only replay may be ending; a recording that still runs must end too.
        let runs=matches!(self.recording,RecordingPhase::Starting|RecordingPhase::Recording);
        if self.replay==ReplayPhase::Stopping&&!runs{return Ok(())}
        self.disarming=false;
        if let Err(e)=port.submit(&mut self.gate,EngineCommand::Stop){
            self.poisoned=true;self.replay=ReplayPhase::Failed;return Err(e)
        }
        // What was off stays off: ending replay must not look like ending a recording.
        if self.replay!=ReplayPhase::Idle{self.replay=ReplayPhase::Stopping}
        if self.recording!=RecordingPhase::Idle{self.recording=RecordingPhase::Stopping}
        Ok(())
    }
    /// Feed only events actually drained from the checked NativeEngine. A
    /// successful ABI command is dispatch, not evidence of a working recorder.
    pub fn observe(&mut self,port:&mut impl RecorderPort,event:&NativeEvent)->R<()>{
        let NativeEvent::Json(v)=event else{return Ok(())};
        match v["event"].as_str().unwrap_or_default(){
            "encoder_options"=>self.gate.update_encoder_options(v)?,
            "armed" if self.replay==ReplayPhase::Arming=>self.replay=ReplayPhase::Armed,
            "disarmed" if self.disarming=>{self.disarming=false;self.replay=ReplayPhase::Idle;},
            "replay_ready" if self.replay==ReplayPhase::Armed=>self.ready=v["ready"]==true,
            "saved"=>self.saving=false,
            "recording_started" if self.recording==RecordingPhase::Starting=>self.recording=RecordingPhase::Recording,
            "record_stopped"|"recorded"|"recording_error"=>self.recording=RecordingPhase::Idle,
            "idle"=>{if !self.poisoned{self.replay=ReplayPhase::Idle}self.recording=RecordingPhase::Idle;self.ready=false;self.saving=false;self.disarming=false;},
            "lost"=>self.invalidate(port)?,
            "fatal"=>{let result=self.invalidate(port);self.poisoned=true;self.replay=ReplayPhase::Failed;result?;},
            // One refused request or a failed save. What runs keeps running; when the
            // recorder really ends a capture it says so with "idle" or "fatal".
            "error"=>self.saving=false,
            _=>{}
        }
        Ok(())
    }
}
fn same_preview_binding(a:&Scene,b:&Scene)->bool{
    fn same(x:&Layer,y:&Layer)->bool{
        x.id==y.id&&x.kind==y.kind&&x.visible==y.visible&&x.text==y.text&&
        x.color==y.color&&x.font_size==y.font_size&&x.bg==y.bg&&
        x.capture_cursor==y.capture_cursor&&x.show_border==y.show_border&&
        x.loop_media==y.loop_media&&x.muted==y.muted&&x.playing==y.playing&&
        x.browser_w==y.browser_w&&x.browser_h==y.browser_h
    }
    a.id==b.id&&a.layers.len()==b.layers.len()&&a.layers.iter().zip(&b.layers).all(|(x,y)|same(x,y))
}

/// Bounded *native* preview, not a WebView buffer. The engine retains a lease
/// until destroy. Only the recorder worker reads it, after a valid completion
/// event and before ACK. Hand the owned frame to UI via a latest-only mailbox.
struct PreviewStorage(Box<[UnsafeCell<u8>]>);
struct PreviewLease(Rc<PreviewStorage>);
// SAFETY: stable heap allocation, retained by worker and by engine lease. No
// Rust references into data while C++ owns writes. The only read is gated by
// the exact engine's outstanding preview ticket, before releasing its ACK.
unsafe impl ExternalPreviewBuffer for PreviewLease {
    fn address(&self)->NonNull<u8>{NonNull::new(self.0.0.as_ptr().cast_mut().cast::<u8>()).expect("nonempty preview")}
    fn len(&self)->usize{self.0.0.len()}
}
pub struct NativePreview {storage:Rc<PreviewStorage>}
pub struct PreviewFrame{pub width:u32,pub height:u32,pub generation:u64,pub sequence:u64,pub rgba:Vec<u8>}
impl NativePreview {
    pub fn attach(engine:&mut NativeEngine)->R<Self>{
        let storage=Rc::new(PreviewStorage((0..1280*720*4).map(|_|UnsafeCell::new(0u8)).collect()));
        engine.attach_preview(Box::new(PreviewLease(storage.clone())))?;
        Ok(Self{storage})
    }
    /// Create preview storage while capture may already be running. Pair with
    /// `NativeEngine::detach_preview` so hidden windows hold no frame memory.
    pub fn reattach(engine:&mut NativeEngine)->R<Self>{
        let storage=Rc::new(PreviewStorage((0..1280*720*4).map(|_|UnsafeCell::new(0u8)).collect()));
        engine.reattach_preview(Box::new(PreviewLease(storage.clone())))?;
        Ok(Self{storage})
    }
    /// Returns an owned copy only after checking the generation/sequence, and
    /// ACKs even a valid but no-longer-presentable frame. The call must be made
    /// by the same worker that attached/storage and drained the event.
    pub fn drain_frame(&self,engine:&mut NativeEngine,event:&NativeEvent)->R<Option<PreviewFrame>>{
        let NativeEvent::Preview{w,h,seq,..}=*event else{return Ok(None)};
        let ticket=engine.preview_ticket().filter(|t|t.sequence()==seq).ok_or("Missing outstanding preview ticket")?;
        let n=(w as usize).checked_mul(h as usize).and_then(|p|p.checked_mul(4)).filter(|&n|n<=self.storage.0.len()).ok_or("Preview frame exceeds storage")?;
        let frame=if engine.preview_presentable(ticket){
            // SAFETY: callback completed, exact ticket is outstanding; native
            // does not write this allocation again until ACK. Copy now, own it.
            let rgba=unsafe{std::slice::from_raw_parts(self.storage.0.as_ptr().cast::<u8>(), n)}.to_vec();
            Some(PreviewFrame{width:w,height:h,generation:ticket.generation(),sequence:seq,rgba})
        }else{None};
        engine.ack_preview_ticket(ticket)?;
        Ok(frame)
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use serde_json::{Value,json};
    #[derive(Default)]struct Fake {commands:Vec<Value>,reject_stop:bool}
    impl RecorderPort for Fake{
        fn submit(&mut self,g:&mut CaptureGate,c:EngineCommand)->R<()>{let p=g.prepare(&c)?;self.commands.push(p.value);g.commit(p.effect);Ok(())}
        fn revoke_and_stop(&mut self,g:&mut CaptureGate)->R<()>{g.revoke_all();if self.reject_stop{return Err("mock teardown failure".into())}self.submit(g,EngineCommand::Stop)?;self.submit(g,EngineCommand::Preview{enabled:false,max_w:1280,max_h:720,fps:30})}
    }
    fn runtime()->NativeUiRuntime{NativeUiRuntime::new(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap()}
    fn layer(id:&str,kind:LayerKind)->Layer{let mut l=Layer::new(id,kind);l.visible=true;l}
    fn scene(id:&str,kind:LayerKind)->Scene{Scene{id:id.into(),preview_generation:999,transition:Transition::Cut,layers:vec![layer("row",kind)]}}
    fn event(r:&mut NativeUiRuntime,p:&mut Fake,v:Value){r.observe(p,&NativeEvent::Json(v)).unwrap()}
    fn encoder(r:&mut NativeUiRuntime,p:&mut Fake){event(r,p,json!({"event":"encoder_options","options":[{"id":"auto"},{"id":"fixture-hardware"}]}));}
    fn win()->ConfirmedSource{ConfirmedSource::Window(WindowLease{hwnd:8,pid:90,process_birth_filetime:10})}
    #[test]fn all_non_text_rows_need_exact_fresh_scene_scoped_grants(){
        let mut r=runtime();let mut p=Fake::default();
        for kind in [LayerKind::Game,LayerKind::Window,LayerKind::Display,LayerKind::Camera,LayerKind::Image,LayerKind::Media,LayerKind::Browser]{assert!(r.set_scene(&mut p,scene("a",kind)).is_err());}
        assert!(p.commands.is_empty());
        r.approve_source("a","row",LayerKind::Window,win()).unwrap();
        assert!(r.set_scene(&mut p,scene("b",LayerKind::Window)).is_err());
        assert!(r.set_scene(&mut p,scene("a",LayerKind::Game)).is_err());
        r.set_scene(&mut p,scene("a",LayerKind::Window)).unwrap();
        assert_eq!(p.commands.last().unwrap()["plan"]["layers"][0]["hwnd"],"8");
        assert_eq!(p.commands.last().unwrap()["plan"]["previewGeneration"],1);
        assert!(r.approve_source("a","row",LayerKind::Window,win()).is_err());
    }
    #[test]fn one_save_requires_confirmed_arm_and_readiness(){
        let mut r=runtime();let mut p=Fake::default();
        r.set_scene(&mut p,scene("a",LayerKind::Text)).unwrap();
        assert!(r.arm(&mut p,Profile::default()).is_err());
        encoder(&mut r,&mut p);r.arm(&mut p,Profile::default()).unwrap();
        assert_eq!(r.replay(),ReplayPhase::Arming);assert!(r.save(&mut p,Default::default()).is_err());
        event(&mut r,&mut p,json!({"event":"armed"}));assert!(r.save(&mut p,Default::default()).is_err());
        event(&mut r,&mut p,json!({"event":"replay_ready","ready":true}));assert!(r.can_save());
        r.save(&mut p,Default::default()).unwrap();assert!(r.save(&mut p,Default::default()).is_err());
        assert_eq!(p.commands.iter().filter(|v|v["cmd"]=="save").count(),1);
        event(&mut r,&mut p,json!({"event":"saved"}));r.save(&mut p,Default::default()).unwrap();
        r.stop(&mut p).unwrap();event(&mut r,&mut p,json!({"event":"armed"}));
        assert!(!r.can_save());event(&mut r,&mut p,json!({"event":"idle"}));assert_eq!(r.replay(),ReplayPhase::Idle);
    }
    #[test]fn replay_joins_and_leaves_a_running_recording(){
        let mut r=runtime();let mut p=Fake::default();
        r.set_scene(&mut p,scene("a",LayerKind::Text)).unwrap();encoder(&mut r,&mut p);
        r.start_recording(&mut p,Profile::default()).unwrap();
        assert!(r.arm(&mut p,Profile::default()).is_err());
        event(&mut r,&mut p,json!({"event":"recording_started"}));
        r.arm(&mut p,Profile::default()).unwrap();
        event(&mut r,&mut p,json!({"event":"armed"}));event(&mut r,&mut p,json!({"event":"replay_ready","ready":true}));
        assert!(r.can_save());r.stop_replay(&mut p).unwrap();
        assert_eq!(p.commands.last().unwrap()["cmd"],"disarm");
        assert!(!r.can_save());assert_eq!(r.recording(),RecordingPhase::Recording);
        event(&mut r,&mut p,json!({"event":"disarmed"}));assert_eq!(r.replay(),ReplayPhase::Idle);
        r.arm(&mut p,Profile::default()).unwrap();r.stop_replay(&mut p).unwrap();
        // A full stop right after still reaches the recording, and waits for the recorder.
        r.stop(&mut p).unwrap();assert_eq!(p.commands.last().unwrap()["cmd"],"stop");
        event(&mut r,&mut p,json!({"event":"disarmed"}));assert_eq!(r.replay(),ReplayPhase::Stopping);
        event(&mut r,&mut p,json!({"event":"idle"}));assert_eq!(r.replay(),ReplayPhase::Idle);
        // Without a recording, turning replay off is a normal stop.
        r.arm(&mut p,Profile::default()).unwrap();r.stop_replay(&mut p).unwrap();
        assert_eq!(p.commands.last().unwrap()["cmd"],"stop");
    }
    #[test]fn outgoing_revocation_during_fade_stops_instead_of_substitution(){
        let mut r=runtime();let mut p=Fake::default();
        r.approve_source("a","row",LayerKind::Window,win()).unwrap();
        r.set_scene(&mut p,scene("a",LayerKind::Window)).unwrap();
        let mut b=scene("b",LayerKind::Text);b.transition=Transition::Fade{ms:500};r.set_scene(&mut p,b).unwrap();
        assert_eq!(p.commands.last().unwrap()["plan"]["transition"],"fade");
        r.revoke_source(&mut p,"a","row").unwrap();assert_eq!(r.replay(),ReplayPhase::Stopping);
        assert_eq!(p.commands.last().unwrap()["plan"]["layers"],json!([]));
        assert!(r.save(&mut p,Default::default()).is_err());event(&mut r,&mut p,json!({"event":"idle"}));
        assert!(r.set_scene(&mut p,scene("a",LayerKind::Window)).is_err());
    }
    #[test]fn preview_generations_preserve_geometry_and_fence_reopen(){
        let mut r=runtime();let mut p=Fake::default();
        let mut a=scene("a",LayerKind::Text);r.set_scene(&mut p,a.clone()).unwrap();
        a.layers[0].crop=[5.,10.,15.,20.];r.set_scene(&mut p,a.clone()).unwrap();
        assert_eq!(p.commands.last().unwrap()["plan"]["previewGeneration"],1);
        assert_eq!(p.commands.last().unwrap()["plan"]["layers"][0]["cropT"],15.);
        r.set_preview(&mut p,true,1280,720,30).unwrap();let g=r.generation;
        r.set_preview(&mut p,false,1280,720,30).unwrap();r.set_preview(&mut p,true,1280,720,30).unwrap();
        assert!(r.generation>g);
        assert!(r.set_preview(&mut p,true,1920,1080,30).is_err());
    }
    #[test]fn an_error_does_not_end_a_running_replay(){
        let mut r=runtime();let mut p=Fake::default();
        encoder(&mut r,&mut p);r.set_scene(&mut p,scene("a",LayerKind::Text)).unwrap();r.arm(&mut p,Profile::default()).unwrap();
        event(&mut r,&mut p,json!({"event":"armed"}));event(&mut r,&mut p,json!({"event":"replay_ready","ready":true}));
        r.save(&mut p,Default::default()).unwrap();let sent=p.commands.len();
        event(&mut r,&mut p,json!({"event":"error","message":"disk full"}));
        assert!(r.can_save());assert_eq!(r.replay(),ReplayPhase::Armed);assert_eq!(p.commands.len(),sent);
        event(&mut r,&mut p,json!({"event":"idle"}));assert_eq!(r.replay(),ReplayPhase::Idle);
        r.arm(&mut p,Profile::default()).unwrap(); // and it can start again
    }
    #[test]fn fail_closed_on_source_loss_and_failed_revoke(){
        let mut r=runtime();let mut p=Fake::default();
        encoder(&mut r,&mut p);r.set_scene(&mut p,scene("a",LayerKind::Text)).unwrap();r.arm(&mut p,Profile::default()).unwrap();
        p.reject_stop=true;assert!(r.observe(&mut p,&NativeEvent::Json(json!({"event":"lost"}))).is_err());
        assert_eq!(r.replay(),ReplayPhase::Failed);assert!(r.save(&mut p,Default::default()).is_err());
        assert!(r.set_scene(&mut p,scene("b",LayerKind::Text)).is_err());
    }
    #[test]fn invalid_transition_or_kind_rejected_and_no_ambient_encoder(){
        let mut r=runtime();let mut p=Fake::default();
        let mut a=scene("a",LayerKind::Text);a.transition=Transition::Fade{ms:500};assert!(r.set_scene(&mut p,a).is_err());
        assert!(r.approve_source("a","row",LayerKind::Window,ConfirmedSource::Camera(CameraDeviceLease{name:"fake".into(),index:0,symbolic_link:"fixture".into()})).is_err());
        r.set_scene(&mut p,scene("a",LayerKind::Text)).unwrap();
        encoder(&mut r,&mut p);
        event(&mut r,&mut p,json!({"event":"encoder_options","options":[{"id":"auto"}]}));
        assert!(r.arm(&mut p,Profile::default()).is_err());
    }
    #[test]fn direct_record_has_observed_lifecycle_and_cannot_duplicate(){
        let mut r=runtime();let mut p=Fake::default();
        encoder(&mut r,&mut p);r.set_scene(&mut p,scene("a",LayerKind::Text)).unwrap();
        r.start_recording(&mut p,Profile::default()).unwrap();assert_eq!(r.recording(),RecordingPhase::Starting);
        assert!(r.start_recording(&mut p,Profile::default()).is_err());
        event(&mut r,&mut p,json!({"event":"recording_started"}));assert_eq!(r.recording(),RecordingPhase::Recording);
        r.stop_recording(&mut p).unwrap();assert!(r.stop_recording(&mut p).is_err());
        event(&mut r,&mut p,json!({"event":"recorded"}));assert_eq!(r.recording(),RecordingPhase::Idle);
    }
}
