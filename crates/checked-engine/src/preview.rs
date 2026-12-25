//! Native frame ownership, independent of UI widgets or GPU access.
use std::sync::atomic::{AtomicU64,Ordering};
static NEXT_OWNER:AtomicU64=AtomicU64::new(1);

/// Stays in Rust. A UI completion must return the ticket sent with that
/// specific frame, not reconstruct it from a renderer-supplied sequence.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct PreviewTicket { owner:u64, generation:u64, seq:u64 }
impl PreviewTicket {
 pub fn generation(self)->u64{self.generation}
 pub fn sequence(self)->u64{self.seq}
}

pub(crate) struct Delivery {
 owner:u64,requested:u64,confirmed:Option<u64>,floor:u64,highest:u64,
 visible:bool,retired:Option<u64>,outstanding:Option<PreviewTicket>,
}
impl Delivery {
 pub(crate) fn new()->Result<Self,String>{
  let owner=NEXT_OWNER.try_update(Ordering::Relaxed,Ordering::Relaxed,|n|n.checked_add(1)).map_err(|_|"engine owner identity exhausted")?;
  Ok(Self{owner,requested:0,confirmed:None,floor:1,highest:0,visible:false,retired:None,outstanding:None})
 }
 pub(crate) fn request_scene(&mut self,generation:u64){
  if generation!=self.requested{self.requested=generation;self.confirmed=None;}
 }
 pub(crate) fn is_visible(&self)->bool{self.visible}
 pub(crate) fn can_enable(&self)->Result<(),String>{
  if self.retired==Some(self.requested){return Err("refresh scene generation before reopening a hidden preview".into())} Ok(())
 }
 pub(crate) fn set_visible(&mut self,visible:bool){
  if !visible&&self.visible{self.retired=Some(self.requested);self.confirmed=None;}
  self.visible=visible;
 }
 pub(crate) fn reset(&mut self,generation:u64,min_seq:u64)->Result<(),String>{
  if min_seq==0||min_seq<=self.highest||generation>self.requested{return Err("invalid native preview reset".into())}
  // The render thread may still be finishing an earlier requested scene.
  if generation==self.requested{self.confirmed=Some(generation);self.floor=min_seq;}
  Ok(())
 }
 pub(crate) fn frame(&mut self,seq:u64)->Result<Option<PreviewTicket>,String>{
  if seq==0||seq<=self.highest||self.outstanding.is_some(){return Err("reused or overlapping preview sequence".into())}
  self.highest=seq;
  if !self.visible||self.confirmed!=Some(self.requested)||seq<self.floor{return Ok(None)}
  let t=PreviewTicket{owner:self.owner,generation:self.requested,seq};
  self.outstanding=Some(t); Ok(Some(t))
 }
 pub(crate) fn outstanding(&self)->Option<PreviewTicket>{self.outstanding}
 pub(crate) fn presentable(&self,t:PreviewTicket)->bool{
  self.outstanding==Some(t)&&self.visible&&self.confirmed==Some(t.generation)&&self.requested==t.generation
 }
 pub(crate) fn release(&mut self,t:PreviewTicket)->Result<(),String>{
  if self.outstanding!=Some(t){return Err("wrong owner, stale or duplicate preview completion".into())}
  self.outstanding=None;Ok(())
 }
}
#[cfg(test)]
mod tests{
 use super::*;
 fn active(generation:u64)->Delivery{
  let mut q=Delivery::new().unwrap();q.request_scene(generation);q.reset(generation,1).unwrap();
  q.can_enable().unwrap();q.set_visible(true);q
 }
 #[test] fn newer_selection_wins_before_older_callbacks_arrive(){
  let mut q=active(1);q.request_scene(2);q.request_scene(3);
  assert!(q.frame(1).unwrap().is_none());q.reset(2,2).unwrap();
  assert!(q.frame(2).unwrap().is_none());q.reset(3,3).unwrap();
  let t=q.frame(3).unwrap().unwrap();assert_eq!(t.generation(),3);assert!(q.presentable(t));
 }
 #[test] fn cancel_does_not_release_in_flight_memory(){
  let mut q=active(1);let t=q.frame(1).unwrap().unwrap();
  q.set_visible(false);assert!(!q.presentable(t));assert!(q.can_enable().is_err());
  q.request_scene(2);q.reset(2,2).unwrap();q.can_enable().unwrap();q.set_visible(true);
  assert!(q.frame(2).is_err());q.release(t).unwrap();assert!(q.release(t).is_err());
  let t2=q.frame(2).unwrap().unwrap();assert!(q.release(t).is_err());assert!(q.presentable(t2));
 }
 #[test] fn old_engine_completion_cannot_release_new_engine_frame(){
  let mut a=active(1);let t=a.frame(1).unwrap().unwrap();
  let mut b=active(1);let u=b.frame(1).unwrap().unwrap();
  assert_ne!(t,u);assert!(b.release(t).is_err());assert!(b.presentable(u));b.release(u).unwrap();
 }
 #[test] fn invalid_reset_and_replayed_sequences_fail_closed(){
  let mut q=active(9);assert!(q.reset(20,1).is_err());assert!(q.reset(9,0).is_err());
  let t=q.frame(4).unwrap().unwrap();q.release(t).unwrap();assert!(q.frame(4).is_err());
  q.request_scene(10);assert!(q.reset(10,3).is_err());assert!(q.frame(5).unwrap().is_none());
 }
}
