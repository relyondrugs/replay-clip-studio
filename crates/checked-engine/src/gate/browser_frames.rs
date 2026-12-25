//! Trusted overlay producer only. Renderer script cannot supply an OS path or token.
use super::{CaptureGate, FadeSource, SourceLease, R};
use crate::{NativeEngine, shim_integrity::pin_parent_chain};
use std::{collections::HashMap,fs::{self,OpenOptions},io::{Read,Write},os::windows::fs::{OpenOptionsExt,MetadataExt},path::{Path,PathBuf},sync::{Arc,atomic::{AtomicU64,Ordering}}};
static NEXT:AtomicU64=AtomicU64::new(1);
const PNG_LIMIT:usize=16*1024*1024;
const SHARE_READ:u32=1;
const OPEN_REPARSE:u32=0x0020_0000;

struct Flight { slot:String, serial:u64, budget:usize, valid:bool, held:std::sync::Weak<()> }
#[derive(Default)]
pub(super) struct Jobs { flights:Vec<Flight>, failed:HashMap<String,u64> }
impl Jobs {
    pub(super) fn cancel_all(&mut self){for f in &mut self.flights{f.valid=false;}}
    pub(super) fn revoke_all(&mut self){self.cancel_all();self.failed.clear();}
    pub(super) fn forget(&mut self,id:&str){for f in &mut self.flights{if f.slot==id{f.valid=false;}}self.failed.remove(id);}
    pub(super) fn scene_changed(&mut self,active:&[(String,u64)]){
        self.cancel_all();self.failed.retain(|id,n|active.iter().any(|(s,r)|s==id&&r==n));
    }
}

/// Keep on the trusted host, not in saved layouts or the renderer. No reusable
/// path, URL, raw Windows handle, or independent grant is encoded here.
#[derive(Debug,Clone)]
pub struct BrowserFrameTicket {owner:Arc<()>, _hold:Arc<()>,slot:String,rev:u64,scene:u64,serial:u64,w:u32,h:u32}
impl BrowserFrameTicket{
    pub fn dimensions(&self)->(u32,u32){(self.w,self.h)}
    /// Maximum bytes the host may accept from CapturePreviewAsync. Use a
    /// bounded sink; an already-allocated unbounded Vec is not an input limit.
    pub fn max_png_bytes(&self)->usize{png_budget(self.w,self.h)}
    /// Use as the trusted host stream's bounded writer, rather than collecting
    /// arbitrary input first and checking its size after allocation.
    pub fn bounded_sink(self)->BrowserSnapshot{BrowserSnapshot{ticket:self,bytes:Vec::new(),failed:false}}
}
pub struct BrowserSnapshot{ticket:BrowserFrameTicket,bytes:Vec<u8>,failed:bool}
impl Write for BrowserSnapshot{
    fn write(&mut self,b:&[u8])->std::io::Result<usize>{
        use std::io::{Error,ErrorKind};
        let limit=self.ticket.max_png_bytes();let n=self.bytes.len().saturating_add(b.len());
        if self.failed||n>limit{self.failed=true;return Err(Error::new(ErrorKind::InvalidData,"Overlay screenshot exceeds reservation"))}
        if self.bytes.capacity()<n{
            let target=n.max(self.bytes.capacity().saturating_mul(2)).min(limit);
            if self.bytes.try_reserve_exact(target-self.bytes.len()).is_err(){self.failed=true;return Err(Error::new(ErrorKind::OutOfMemory,"Overlay buffer allocation failed"))}
        }
        self.bytes.extend_from_slice(b);Ok(b.len())
    }
    fn flush(&mut self)->std::io::Result<()>{Ok(())}
}
fn png_budget(w:u32,h:u32)->usize{((u64::from(w)*u64::from(h)*5+65536).min(PNG_LIMIT as u64)) as usize}

impl CaptureGate{
    pub(crate) fn browser_jobs_cancel(&mut self){self.browser_jobs.cancel_all()}
    fn active_browser(&self,id:&str)->R<(u64,&Path,u32,u32)>{
        if !self.scene_current(){return Err("Scene permissions changed".into())}
        let g=self.layers.get(id).ok_or("No trusted browser grant")?;
        let SourceLease::Browser{frame_root,..}=&g.value else{return Err("Not a browser grant".into())};
        let i=self.active.iter().position(|(slot,r)|slot==id&&*r==g.rev).ok_or("Browser source not active")?;
        let Some(FadeSource::Browser(w,h))=self.crossfade.get(i) else{return Err("Not a current browser surface".into())};
        Ok((g.rev,frame_root,*w,*h))
    }
    fn begin_browser_frame(&mut self,slot:&str)->R<BrowserFrameTicket>{
        let (rev,_,w,h)=self.active_browser(slot)?;
        if self.browser_jobs.failed.get(slot)==Some(&rev){return Err("Overlay output failed; reselect it explicitly".into())}
        let budget=png_budget(w,h);
        let pool=&mut self.browser_jobs.flights;
        pool.retain(|f|f.held.strong_count()!=0);
        if pool.iter().any(|f|f.valid && f.slot==slot)||pool.len()>=2||
            pool.iter().map(|f|f.budget).sum::<usize>()+budget>PNG_LIMIT{return Err("Overlay frame budget is occupied".into())}
        let n=NEXT.try_update(Ordering::Relaxed,Ordering::Relaxed,|x|x.checked_add(1)).map_err(|_|"Overlay ticket space exhausted")?;
        let hold=Arc::new(());
        pool.push(Flight{slot:slot.into(),serial:n,budget,valid:true,held:Arc::downgrade(&hold)});
        Ok(BrowserFrameTicket{owner:Arc::clone(&self.owner),_hold:hold,slot:slot.into(),rev,scene:self.scene_gen,serial:n,w,h})
    }
    /// A late cancellation cannot clear a newer producer or someone else's slot.
    pub fn cancel_browser_frame(&mut self,t:&BrowserFrameTicket)->bool{
        if !Arc::ptr_eq(&self.owner,&t.owner){return false}
        let Some(f)=self.browser_jobs.flights.iter_mut().find(|f|f.valid && f.slot==t.slot && f.serial==t.serial) else{return false};
        f.valid=false;true
    }
    fn take_browser_frame(&mut self,t:&BrowserFrameTicket)->R<PathBuf>{
        if !self.cancel_browser_frame(t){return Err("Retired or already-used overlay frame ticket".into())}
        let (rev,root,w,h)=self.active_browser(&t.slot)?;
        if self.scene_gen!=t.scene||rev!=t.rev||(w,h)!=t.dimensions(){return Err("Overlay changed before capture completed".into())}
        Ok(root.to_owned())
    }
}
impl NativeEngine{
    fn wants_browser_pixels(&self)->bool{
        self.healthy()&&!self.fatal_seen&&!self.stopping&&(self.delivery.is_visible()||self.replay_requested||self.record_requested)
    }
    /// Only a confirmed, visible, incoming overlay while preview/recording asks
    /// for pixels. The previous overlay of a Fade keeps its last accepted frame.
    pub fn request_browser_frame(&self,g:&mut CaptureGate,slot:&str)->R<BrowserFrameTicket>{
        if !self.wants_browser_pixels(){return Err("No live demand for overlay frames".into())}
        g.begin_browser_frame(slot)
    }
    /// Accepts ONLY trusted renderer-produced PNG bytes. Not an import API or
    /// a network PNG loader. The ABI reads the file synchronously under the pin;
    /// ABI success means dispatch only, not proof the native texture was drawn.
    pub fn submit_browser_snapshot(&mut self,g:&mut CaptureGate,snapshot:BrowserSnapshot)->R<()>{
        let BrowserSnapshot{ticket,bytes,failed}=snapshot;
        if failed{g.take_browser_frame(&ticket)?;g.browser_jobs.failed.insert(ticket.slot,ticket.rev);return Err("Cancelled incomplete overlay screenshot; reselect source".into())}
        self.submit_browser_frame(g,ticket,&bytes)
    }
    pub(crate) fn submit_browser_frame(&mut self,g:&mut CaptureGate,t:BrowserFrameTicket,png:&[u8])->R<()>{
        let root=g.take_browser_frame(&t)?;
        if !self.wants_browser_pixels(){return Err("Overlay capture cancelled".into())}
        let sent=dispatch_generated_png(&t,&root,png,|path|{
            let native=super::local_native_path(path)?;
            self.dispatch_checked_value(&serde_json::json!({"cmd":"browser_frame","id":t.slot,"path":native}))
        });
        if sent.is_err(){g.browser_jobs.failed.insert(t.slot,t.rev);}
        sent
    }
}
fn check_png(p:&[u8],w:u32,h:u32)->R<()>{
    const SIG:&[u8]=b"\x89PNG\r\n\x1a\n";
    const END:&[u8]=b"\0\0\0\0IEND\xae\x42\x60\x82";
    if !(64..=3840).contains(&w)||!(64..=2160).contains(&h)||p.len()<57||p.len()>png_budget(w,h)||
        &p[..8]!=SIG||p[8..12]!=13u32.to_be_bytes()||&p[12..16]!=b"IHDR"||p[16..20]!=w.to_be_bytes()||p[20..24]!=h.to_be_bytes()||
        p[24]!=8||!matches!(p[25],2|6)||p[26..28]!=[0,0]||p[28]>1||!p.ends_with(END){
            return Err("Overlay PNG has unexpected dimensions, size or format".into());
    }
    // This narrowly accepts a single trusted browser snapshot, not arbitrary
    // PNG imports or animated/metadata-heavy files. WIC remains the image decoder.
    let mut at=33usize;let end=p.len()-12;let mut count=0;let mut bytes=0;
    while at<end {
        if end-at<12||count>=4096{return Err("Invalid overlay PNG chunks".into())}
        let n=u32::from_be_bytes(p[at..at+4].try_into().unwrap()) as usize;
        if n>end-at-12{return Err("Truncated overlay PNG chunk".into())}
        match &p[at+4..at+8]{
            b"IDAT"=>bytes+=n,
            b"sRGB" if bytes==0 && n==1=>{},
            b"pHYs" if bytes==0 && n==9=>{},
            b"gAMA" if bytes==0 && n==4=>{},
            b"cHRM" if bytes==0 && n==32=>{},
            tag if tag.iter().all(u8::is_ascii_alphabetic)=>return Err(format!("Unsupported generated overlay PNG chunk: {}",std::str::from_utf8(tag).unwrap())),
            _=>return Err("Invalid generated overlay PNG chunk type".into()),
        }
        at+=12+n;count+=1;
    }
    if bytes==0{return Err("Overlay PNG has no raster data".into())}
    Ok(())
}
/// Files are unique per issued ticket and created only beneath the app-owned
/// session directory authorized by the trusted overlay host. No user path is
/// written, overwritten, or supplied to the recorder by the page.
fn dispatch_generated_png(t:&BrowserFrameTicket,root:&Path,png:&[u8],send:impl FnOnce(&Path)->R<()>)->R<()>{
    check_png(png,t.w,t.h)?;
    let path=root.join(format!("rc-frame-{}-{}.png",std::process::id(),t.serial));
    let _parents=pin_parent_chain(&path)?;
    let mut f=OpenOptions::new().write(true).create_new(true).share_mode(SHARE_READ).open(&path).map_err(|e|e.to_string())?;
    let result=(||{
        f.write_all(png).map_err(|e|e.to_string())?;
        // Hold the name against rename during the change from writer to read-only pin.
        let guard=OpenOptions::new().read(true).share_mode(3).custom_flags(OPEN_REPARSE).open(&path).map_err(|e|e.to_string())?;
        drop(f);
        let mut pin=OpenOptions::new().read(true).share_mode(SHARE_READ).custom_flags(OPEN_REPARSE).open(&path).map_err(|e|e.to_string())?;
        let md=pin.metadata().map_err(|e|e.to_string())?;
        if !md.is_file()||md.file_attributes()&0x400!=0||md.len()!=png.len() as u64{return Err("Overlay output changed".into())}
        let mut part=[0u8;8192];
        for expected in png.chunks(part.len()){
            let b=&mut part[..expected.len()];pin.read_exact(b).map_err(|e|e.to_string())?;
            if &*b!=expected{return Err("Overlay output changed".into())}
        }
        let sent=send(&path);drop(pin);drop(guard);sent
    })();
    // Report failed cleanup and require producer shutdown rather than allowing
    // an unbounded queue of orphan frame files in the private session.
    let cleanup=fs::remove_file(&path).map_err(|e|format!("Cannot remove private overlay frame: {e}"));
    result.and(cleanup)
}


#[cfg(test)] #[path="browser_frame_tests.rs"] mod tests;

#[cfg(feature="generated-preview-fixture")] #[path="browser_fixture_profile.rs"] mod fixture_profile;
