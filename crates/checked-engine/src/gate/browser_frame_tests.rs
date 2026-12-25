use super::*;
use crate::gate::{EngineCommand,Layer,LayerKind,Scene,Transition};
include!("browser_fixture_bytes.rs");
struct Workspace(PathBuf);
impl Workspace{fn new()->Self{let root=crate::project_root().unwrap().join(".work/tests");fs::create_dir_all(&root).unwrap();let p=root.join(format!("browser-fixture-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));fs::create_dir(&p).unwrap();Self(p)}}
impl Drop for Workspace{fn drop(&mut self){let _=fs::remove_dir(&self.0);}}
fn layer(id:&str,w:u32,h:u32)->Layer{let mut l=Layer::new(id,LayerKind::Browser);l.visible=true;l.browser_w=w;l.browser_h=h;l}
fn set(g:&mut CaptureGate,n:u64,layers:Vec<Layer>){let c=EngineCommand::Scene(Scene{id:"fixture".into(),preview_generation:n,transition:Transition::Cut,layers});let p=g.prepare(&c).unwrap();g.commit(p.effect);}
fn grant(g:&mut CaptureGate,p:&Path,id:&str){g.authorize_generated_browser(id,p).unwrap();}
#[test]fn actual_local_html_raster_is_pinned_for_dispatch_and_released_on_error(){
    let dir=Workspace::new();let mut g=CaptureGate::new(&dir.0).unwrap();grant(&mut g,&dir.0,"a");set(&mut g,1,vec![layer("a",W,H)]);
    let t=g.begin_browser_frame("a").unwrap();let root=g.take_browser_frame(&t).unwrap();assert_eq!(t.dimensions(),(W,H));
    assert!(g.take_browser_frame(&t).is_err(),"no replays of a previously used frame");
    for accepted in [true,false]{
        let r=dispatch_generated_png(&t,&root,FIXTURE,|p|{
            assert_eq!(p.parent().unwrap(),root);assert_eq!(fs::read(p).unwrap(),FIXTURE);
            assert!(OpenOptions::new().write(true).open(p).is_err());assert!(fs::remove_file(p).is_err());
            if accepted{Ok(())}else{Err("injected native refusal".into())}
        });
        assert_eq!(r.is_ok(),accepted);assert_eq!(fs::read_dir(&root).unwrap().count(),0,"no stale frame copies");
    }
}
#[test]fn rejected_and_replaced_work_never_reaches_a_new_surface(){
    let dir=Workspace::new();let mut g=CaptureGate::new(&dir.0).unwrap();let l=layer("a",W,H);grant(&mut g,&dir.0,"a");set(&mut g,1,vec![l.clone()]);
    let old=g.begin_browser_frame("a").unwrap();assert!(g.begin_browser_frame("a").is_err());
    set(&mut g,2,vec![l.clone()]);let fresh=g.begin_browser_frame("a").unwrap();
    let mut other=CaptureGate::new(&dir.0).unwrap();assert!(!other.cancel_browser_frame(&fresh));assert!(!g.cancel_browser_frame(&old));assert!(g.take_browser_frame(&old).is_err());
    grant(&mut g,&dir.0,"a");assert!(g.take_browser_frame(&fresh).is_err(),"same ID new grant");
    drop(old);drop(fresh);set(&mut g,3,vec![l]);let t=g.begin_browser_frame("a").unwrap();g.revoke_all();
    assert!(g.take_browser_frame(&t).is_err());assert!(g.begin_browser_frame("a").is_err());
}
#[test]fn cancelled_inflight_callbacks_still_hold_count_and_byte_budget_until_released(){
    let dir=Workspace::new();let mut g=CaptureGate::new(&dir.0).unwrap();for id in ["a","b","c"]{grant(&mut g,&dir.0,id)}
    let l=vec![layer("a",W,H),layer("b",W,H),layer("c",W,H)];set(&mut g,1,l.clone());
    let a=g.begin_browser_frame("a").unwrap();let b=g.begin_browser_frame("b").unwrap();
    assert!(g.cancel_browser_frame(&a));assert!(g.cancel_browser_frame(&b));set(&mut g,2,l);
    assert!(g.begin_browser_frame("c").is_err());drop(a);let c=g.begin_browser_frame("c").unwrap();drop((b,c));
    set(&mut g,3,vec![layer("a",3840,2160),layer("b",W,H)]);let big=g.begin_browser_frame("a").unwrap();
    assert_eq!(big.max_png_bytes(),PNG_LIMIT);assert!(g.begin_browser_frame("b").is_err());drop(big);
    assert!(g.begin_browser_frame("b").is_ok());
}
#[test]fn malformed_dimensions_oversized_buffers_and_surprising_formats_rejected_before_spooling(){
    let dir=Workspace::new();let mut g=CaptureGate::new(&dir.0).unwrap();grant(&mut g,&dir.0,"a");set(&mut g,1,vec![layer("a",W,H)]);let t=g.begin_browser_frame("a").unwrap();
    let trybad=|p:&[u8]|{assert!(dispatch_generated_png(&t,&dir.0,p,|_|panic!("bad frame reached ABI")).is_err());assert_eq!(fs::read_dir(&dir.0).unwrap().count(),0);};
    for i in [0,11,14,19,23,24,25,26,27,28,FIXTURE.len()-1]{let mut p=FIXTURE.to_vec();p[i]^=0xff;trybad(&p);}
    let mut no_data=FIXTURE[..33].to_vec();no_data.extend_from_slice(&FIXTURE[FIXTURE.len()-12..]);trybad(&no_data);
    let mut invalid_chunk=FIXTURE.to_vec();invalid_chunk[33..37].copy_from_slice(&u32::MAX.to_be_bytes());trybad(&invalid_chunk);
    trybad(&FIXTURE[..40]);trybad(&vec![0u8;t.max_png_bytes()+1]);
}
#[test]fn preexisting_spool_is_never_replaced_even_when_private_root_reused(){
    let dir=Workspace::new();let mut g=CaptureGate::new(&dir.0).unwrap();grant(&mut g,&dir.0,"a");set(&mut g,1,vec![layer("a",W,H)]);let t=g.begin_browser_frame("a").unwrap();let root=g.take_browser_frame(&t).unwrap();
    let dest=root.join(format!("rc-frame-{}-{}.png",std::process::id(),t.serial));fs::write(&dest,b"keep").unwrap();
    assert!(dispatch_generated_png(&t,&root,FIXTURE,|_|panic!("collision reached decoder")).is_err());
    assert_eq!(fs::read(&dest).unwrap(),b"keep");fs::remove_file(dest).unwrap();
}

#[test]
#[ignore = "Compile the separate fixture with tests/browser-overlay/Test-NativeRead.ps1; no GPU or capture."]
fn exact_native_cpu_reader_can_decode_during_the_checked_dispatch(){
    let root=crate::project_root().unwrap();let tool=root.join(".work/browser-overlay-wic/native-read.exe");
    let dir=Workspace::new();let mut g=CaptureGate::new(&dir.0).unwrap();grant(&mut g,&dir.0,"fixture");
    set(&mut g,1,vec![layer("fixture",W,H)]);let t=g.begin_browser_frame("fixture").unwrap();let r=g.take_browser_frame(&t).unwrap();
    dispatch_generated_png(&t,&r,FIXTURE,|p|{
        let out=std::process::Command::new(&tool).arg(p).output().map_err(|e|e.to_string())?;
        if !out.status.success() || !String::from_utf8_lossy(&out.stdout).contains("NATIVE_CPU_WIC_READ_OK 320x180"){return Err("Existing native CPU reader failed".into());}
        print!("{}",String::from_utf8_lossy(&out.stdout));Ok(())
    }).unwrap();
    assert_eq!(fs::read_dir(&r).unwrap().count(),0);
}


#[test]fn bounded_sink_reports_overflow_on_first_byte_past_reservation_and_never_retains_it(){
    let dir=Workspace::new();let mut g=CaptureGate::new(&dir.0).unwrap();grant(&mut g,&dir.0,"a");set(&mut g,1,vec![layer("a",64,64)]);
    let t=g.begin_browser_frame("a").unwrap();let limit=t.max_png_bytes();let mut io=t.bounded_sink();
    assert!(io.bytes.is_empty());io.write_all(&vec![0u8;limit]).unwrap();assert!(io.write(&[1]).is_err());assert!(io.failed);
    assert_eq!(io.bytes.len(),limit);assert!(io.bytes.capacity()<=limit);assert!(io.write(&[]).is_err());
}
