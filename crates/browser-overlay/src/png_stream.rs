//! Bounded output IStream for ICoreWebView2::CapturePreview (not a file/URL).
use replay_release_engine::gate::browser_frames::{BrowserSnapshot,BrowserFrameTicket};
use std::{ffi::c_void,io::Write as _,sync::{Arc,Mutex}};
use windows::Win32::System::Com::*;
use windows_core::{implement, Error, HRESULT, Ref, Result as WinResult};
const OK:HRESULT=HRESULT(0);
const INVALID:HRESULT=HRESULT(0x80030001u32 as i32);
const FULL:HRESULT=HRESULT(0x80030070u32 as i32);
const DENY:HRESULT=HRESULT(0x80030005u32 as i32);
pub struct State{sink:Option<BrowserSnapshot>,length:u64,position:u64,cancelled:bool}
pub type Output=Arc<Mutex<State>>;
pub fn start(t:BrowserFrameTicket)->(IStream,Output){
    let s=Arc::new(Mutex::new(State{sink:Some(t.bounded_sink()),length:0,position:0,cancelled:false}));
    let stream:IStream=BoundedStream{s:Arc::clone(&s)}.into();(stream,s)
}
pub fn finish(s:&Output)->Result<BrowserSnapshot,String>{
    let mut s=s.lock().map_err(|_|"Overlay stream failed")?;let frame=s.sink.take().ok_or("Duplicate WebView completion")?;
    if s.cancelled||s.length==0{return Err("Overlay stream was cancelled or empty".into())}Ok(frame)
}
#[implement(IStream)]
struct BoundedStream{s:Output}
impl ISequentialStream_Impl for BoundedStream_Impl{
    fn Read(&self,_:*mut c_void,_:u32,n:*mut u32)->HRESULT{if !n.is_null(){unsafe{*n=0}}DENY}
    fn Write(&self,p:*const c_void,count:u32,written:*mut u32)->HRESULT{
        if !written.is_null(){unsafe{*written=0}}if p.is_null()&&count>0{return INVALID}
        let Ok(mut s)=self.s.lock()else{return DENY};
        if s.cancelled||s.position!=s.length{return DENY}
        let Some(sink)=s.sink.as_mut()else{return DENY};
        let data=if count==0{&[]}else{unsafe{std::slice::from_raw_parts(p.cast::<u8>(),count as usize)}};
        if sink.write_all(data).is_err(){s.cancelled=true;return FULL}
        s.length+=count as u64;s.position=s.length;if !written.is_null(){unsafe{*written=count}}OK
    }
}
impl IStream_Impl for BoundedStream_Impl{
    fn Seek(&self,off:i64,how:STREAM_SEEK,pos:*mut u64)->WinResult<()>{
        let mut s=self.s.lock().map_err(|_|Error::from_hresult(DENY))?;
        let start=match how.0{0=>0,1=>s.position,2=>s.length,_=>return Err(Error::from_hresult(INVALID))};
        let Some(next)=start.checked_add_signed(off).filter(|n|*n<=s.length)else{return Err(Error::from_hresult(INVALID))};
        s.position=next;if !pos.is_null(){unsafe{*pos=next}}Ok(())
    }
    fn SetSize(&self,n:u64)->WinResult<()>{let s=self.s.lock().map_err(|_|Error::from_hresult(DENY))?;if n==s.length{Ok(())}else{Err(Error::from_hresult(INVALID))}}
    fn CopyTo(&self,_:Ref<IStream>,_:u64,_:*mut u64,_:*mut u64)->WinResult<()>{Err(Error::from_hresult(INVALID))}
    fn Commit(&self,_:&STGC)->WinResult<()>{Ok(())}
    fn Revert(&self)->WinResult<()>{Err(Error::from_hresult(INVALID))}
    fn LockRegion(&self,_:u64,_:u64,_:&LOCKTYPE)->WinResult<()>{Err(Error::from_hresult(INVALID))}
    fn UnlockRegion(&self,_:u64,_:u64,_:u32)->WinResult<()>{Err(Error::from_hresult(INVALID))}
    fn Stat(&self,stat:*mut STATSTG,_:&STATFLAG)->WinResult<()>{
        if stat.is_null(){return Err(Error::from_hresult(INVALID))}let s=self.s.lock().map_err(|_|Error::from_hresult(DENY))?;
        unsafe{stat.write(STATSTG{r#type:2,cbSize:s.length,..Default::default()})};Ok(())
    }
    fn Clone(&self)->WinResult<IStream>{Err(Error::from_hresult(INVALID))}
}

