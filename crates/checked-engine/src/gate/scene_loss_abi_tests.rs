//! An in-process mock of the ABI owner; no DLL is loaded or device touched.
use super::*;
use crate::{Api, CallbackContext, EventCallback, PreviewCallback, preview};
use crate::gate::{Layer, LayerKind, Scene, Transition, WindowLease};
use std::{ffi::{c_char,c_void},marker::PhantomData};

struct Calls { log: Vec<&'static str>, fail_stop: bool }
unsafe extern "C" fn send(p:*mut c_void, data:*const c_char, n:u32)->i32 {
    let trace=unsafe{&mut *p.cast::<Calls>()};
    let bytes=unsafe{std::slice::from_raw_parts(data.cast::<u8>(),n as usize)};
    let Ok(v)=serde_json::from_slice::<serde_json::Value>(bytes) else{return -9};
    match v["cmd"].as_str() {
        Some("stop")=>{trace.log.push("stop");if trace.fail_stop{-1}else{0}},
        Some("preview") if v["enabled"]==false =>{trace.log.push("preview-off");0},
        Some("browser_frame") if v["id"]=="local"=>{
            let Some(path)=v["path"].as_str() else{return -9};
            if !std::fs::read(path).is_ok_and(|b|b.starts_with(b"\x89PNG") && b.len()>50){return -9;}
            trace.log.push("browser-frame");0
        },
        _=>{trace.log.push("unexpected");-9}
    }
}
unsafe extern "C" fn destroy(pp:*mut *mut c_void)->i32 {
    let p=unsafe{*pp};unsafe{(*p.cast::<Calls>()).log.push("destroy");*pp=std::ptr::null_mut();}0
}
unsafe extern "C" fn create(_:EventCallback,_:PreviewCallback,_:*mut c_void,_:*mut *mut c_void)->i32{-9}
unsafe extern "C" fn buf(_:*mut c_void,_:*mut u8,_:u32)->i32{-9}
unsafe extern "C" fn ack(_:*mut c_void)->i32{-9}
unsafe extern "C" fn err(_:*mut c_char,_:u32)->u32{0}
unsafe extern "C" fn list(_:*mut c_void,_:*mut *mut c_char)->i32{-9}
unsafe extern "C" fn free(_:*mut c_char){}
fn owner(trace:&mut Calls)->NativeEngine {
    NativeEngine{
        _lib:None, api:Api{create,send,set_preview:buf,ack,destroy,error_copy:err,list_audio:list,list_cameras:list,free},
        native:(trace as *mut Calls).cast(), ctx:Some(Box::new(CallbackContext::default())), preview:None,
        capture_busy:true,replay_requested:true,record_requested:false,record_stopping:false,
        stopping:false,fatal_seen:false,exact_camera_identity:false,session_profile:None,delivery:preview::Delivery::new().unwrap(),_thread_affine:PhantomData,
    }
}

#[test]fn mid_fade_loss_uses_actual_dispatch_hides_outstanding_ticket_then_joins_even_if_stop_fails(){
    for fail_stop in [false,true]{
        let mut trace=Calls{log:vec![],fail_stop};
        let mut e=owner(&mut trace);
        let mut g=CaptureGate::new(env!("CARGO_MANIFEST_DIR")).unwrap();
        g.authorize_window("old", WindowLease{hwnd:41,pid:17,process_birth_filetime:22}).unwrap();
        let token=g.source_watch("old").unwrap();
        for (n,id,kind,key,tr) in [(1,"a",LayerKind::Window,"old",Transition::Cut),(2,"b",LayerKind::Text,"new",Transition::Fade{ms:500})] {
            let mut l=Layer::new(key,kind);l.visible=true;
            let p=g.prepare(&EngineCommand::Scene(Scene{id:id.into(),preview_generation:n,transition:tr,layers:vec![l]})).unwrap();g.commit(p.effect);
        }
        e.delivery.request_scene(2);e.delivery.reset(2,1).unwrap();e.delivery.set_visible(true);
        let ticket=e.delivery.frame(1).unwrap().unwrap();assert!(e.preview_presentable(ticket));
        let r=e.source_revoked(&mut g,&token);
        if fail_stop{assert!(r.is_err())}else{assert_eq!(r.unwrap(),SourceLoss::OwnerClosed);}
        assert_eq!(trace.log,["stop","preview-off","destroy"]);
        assert!(!e.preview_presentable(ticket));assert!(e.preview_ticket().is_none());assert!(e.ack_preview_ticket(ticket).is_err());
        assert!(e.try_event().is_err());assert!(e.command(&mut g,EngineCommand::Save(Default::default())).is_err());assert!(g.source_watch("old").is_none());
        drop(e);assert_eq!(trace.log.len(),3);
    }
}


#[test]fn browser_renderer_output_requires_current_demand_and_a_single_fresh_completion(){
    mod pixels { include!("browser_fixture_bytes.rs"); pub(super) fn raster()->(&'static [u8],u32,u32){(FIXTURE,W,H)} }
    let (png,w,h)=pixels::raster();let mut trace=Calls{log:vec![],fail_stop:false};
    let mut e=owner(&mut trace);e.replay_requested=false;e.capture_busy=false;
    let root=crate::project_root().unwrap().join(".work/tests");
    std::fs::create_dir_all(&root).unwrap();
    let root=root.join(format!("browser-dispatch-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir(&root).unwrap();let mut g=CaptureGate::new(&root).unwrap();
    let configure=|g:&mut CaptureGate,n|{
        g.authorize_generated_browser("local",&root).unwrap();let mut l=Layer::new("local",LayerKind::Browser);l.visible=true;l.browser_w=w;l.browser_h=h;
        let p=g.prepare(&EngineCommand::Scene(Scene{id:"local-test".into(),preview_generation:n,transition:Transition::Cut,layers:vec![l]})).unwrap();g.commit(p.effect);
    };
    configure(&mut g,1);
    assert!(e.request_browser_frame(&mut g,"local").is_err());e.delivery.set_visible(true);
    let old=e.request_browser_frame(&mut g,"local").unwrap();
    e.command(&mut g,EngineCommand::Preview{enabled:false,max_w:320,max_h:180,fps:15}).unwrap();
    assert!(e.submit_browser_frame(&mut g,old,png).is_err());
    e.delivery.request_scene(2);e.delivery.set_visible(true);
    let frame=e.request_browser_frame(&mut g,"local").unwrap();
    let mut sink=frame.clone().bounded_sink();for part in png.chunks(64){std::io::Write::write_all(&mut sink,part).unwrap();}
    e.submit_browser_snapshot(&mut g,sink).unwrap();assert!(e.submit_browser_frame(&mut g,frame,png).is_err());
    let bad=e.request_browser_frame(&mut g,"local").unwrap();assert!(e.submit_browser_frame(&mut g,bad,b"invalid").is_err());
    assert!(e.request_browser_frame(&mut g,"local").is_err());configure(&mut g,2);
    let t=e.request_browser_frame(&mut g,"local").unwrap();let over=t.max_png_bytes()+1;
    let mut bad=t.bounded_sink();assert!(std::io::Write::write_all(&mut bad,&vec![0;over]).is_err());
    assert!(e.submit_browser_snapshot(&mut g,bad).is_err());assert!(e.request_browser_frame(&mut g,"local").is_err());drop(e);
    assert_eq!(trace.log,["preview-off","browser-frame","destroy"]);std::fs::remove_dir(&root).unwrap();
}
