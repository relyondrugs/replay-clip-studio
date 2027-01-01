use replay_release_engine::{NativeEngine,NativeEvent,ExternalPreviewBuffer,CaptureGate,EngineCommand};
use replay_release_engine::gate::{Scene,Transition,Profile};
use std::{cell::UnsafeCell,ptr::NonNull,sync::{Arc,atomic::{AtomicBool,Ordering}},time::Duration};
#[link(name="ole32")]
unsafe extern "system" {fn CoInitializeEx(reserved:*mut core::ffi::c_void,flags:u32)->i32;fn CoUninitialize();}
struct IdleFixtureBuffer{bytes:Box<[UnsafeCell<u8>]>,dropped:Arc<AtomicBool>}
unsafe impl ExternalPreviewBuffer for IdleFixtureBuffer{
 fn address(&self)->NonNull<u8>{NonNull::new(self.bytes.as_ptr().cast::<u8>() as *mut u8).unwrap()}
 fn len(&self)->usize{self.bytes.len()}
}
impl Drop for IdleFixtureBuffer{fn drop(&mut self){self.dropped.store(true,Ordering::Release);}}
fn wait_json(engine:&mut NativeEngine,kind:&str,pred:impl Fn(&serde_json::Value)->bool)->Result<serde_json::Value,String>{
 match engine.wait_event(|e|matches!(e,NativeEvent::Json(v) if v["event"]==kind&&pred(v)),Duration::from_secs(8))?{
  NativeEvent::Json(v)=>Ok(v),_=>Err("unexpected preview event".into()),
 }
}
fn worker()->Result<(),String>{
 let mut engine=NativeEngine::open_port_shim()?;
 let idle=replay_release_engine::project_root()?.join(".work/idle"); std::fs::create_dir_all(&idle).map_err(|e|e.to_string())?; let mut gate=CaptureGate::new(&idle)?;
 let ready=wait_json(&mut engine,"ready",|_|true)?;println!("MTA native ready: {}",ready["gpu"]);
 let dropped=Arc::new(AtomicBool::new(false));
 let buf=IdleFixtureBuffer{bytes:(0..1280*720*4).map(|_|UnsafeCell::new(0)).collect::<Vec<_>>().into_boxed_slice(),dropped:dropped.clone()};
 engine.attach_preview(Box::new(buf))?;
 assert!(!dropped.load(Ordering::Acquire));
 assert!(engine.ack_preview(1).is_err());
 println!("PASS external buffer lease retained and unsolicited ACK rejected");
 engine.command(&mut gate,EngineCommand::EncoderOptions)?;
 let opts=wait_json(&mut engine,"encoder_options",|_|true)?;
 gate.update_encoder_options(&opts)?;
 let rows=opts["options"].as_array().ok_or("missing real encoder options")?;
 assert!(rows.len()>=2);println!("Hardware encoder options: {:?}",rows.iter().map(|r|r["name"].as_str().unwrap_or("")).collect::<Vec<_>>());
 println!("PASS checked v2 native hardware options");
 engine.command(&mut gate,EngineCommand::Scene(Scene{id:"empty-proof".into(),preview_generation:42,transition:Transition::Cut,layers:vec![]}))?;
 let reset=wait_json(&mut engine,"preview_reset",|v|v["generation"]==42)?;
 assert!(reset["minSeq"].as_u64().is_some_and(|n|n>=1));
 println!("PASS empty preview generation fence, no active source");
 engine.command(&mut gate,EngineCommand::Status)?;
 let st=wait_json(&mut engine,"status",|_|true)?;
 for k in ["armed","replayReady","recording","recordStarting","recordStopping","hasAudio"]{assert_eq!(st[k],false);}
 assert!(engine.command(&mut gate,EngineCommand::Arm(Profile::default())).is_err()); // host gate blocks before native
 println!("PASS idle readiness false; unselected Arm blocked by host gate");
 engine.command(&mut gate,EngineCommand::Save(Default::default()))?;
 let e=wait_json(&mut engine,"error",|_|true)?;
 assert!(e["message"].as_str().unwrap_or("").contains("Replay buffer"));
 println!("PASS premature native save rejected");
 engine.close()?;
 assert!(dropped.load(Ordering::Acquire));
 println!("PASS checked teardown releases buffer token after native worker joins");
 Ok(())
}
fn run()->Result<(),String>{
 // Explicitly verify the shim refuses WebView2's STA. No engine is created.
 let hr=unsafe{CoInitializeEx(std::ptr::null_mut(),2)};
 if hr<0{return Err(format!("STA test setup failed {hr}"))}
 let result=NativeEngine::open_port_shim();
 unsafe{CoUninitialize()}
 match result{Err(e) if e.contains("MTA")=>println!("PASS native engine refuses STA owner before initialization"),Err(e)=>return Err(e),Ok(_)=>return Err("unexpected native engine on STA".into())}
 std::thread::spawn(worker).join().map_err(|_|"MTA proof worker panicked")?
}
fn main(){if let Err(e)=run(){eprintln!("FAIL {e}");std::process::exit(1);}}
