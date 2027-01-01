//! Capture permission changes arrive on the trusted owner, never from WebView JSON.
use super::{CaptureGate, EngineCommand, R};
use crate::NativeEngine;
use std::sync::Arc;

/// Keep this beside the exact source watcher. Never synthesize it from a layer name.
/// Owner identity and lease revision prevent a delayed event from a replaced picker
/// or a destroyed worker from revoking a newly selected source.
#[derive(Clone, Debug)]
pub struct SourceWatch { owner: Arc<()>, id: String, rev: u64 }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceLoss {
    /// No surviving grant or scene uses this particular edition of the source.
    Unrelated,
    /// The grant was removed; its resource was not part of either side of a fade.
    InactiveGrantRemoved,
    /// Native teardown completed. Clear the visible preview and make a fresh
    /// owner before accepting explicit grants again. Never resume automatically.
    OwnerClosed,
}

impl CaptureGate {
    /// Obtain only after the trusted picker has authorized a real source. Text
    /// is generated and has no picker grant. No Windows identity is exposed.
    pub fn source_watch(&self, id: &str) -> Option<SourceWatch> {
        self.layers.get(id).map(|g| SourceWatch {
            owner: Arc::clone(&self.owner), id: id.to_owned(), rev: g.rev,
        })
    }

    fn on_source_loss(&mut self, watch: &SourceWatch, retire: impl FnOnce(&mut Self) -> R<()>) -> R<SourceLoss> {
        if !Arc::ptr_eq(&self.owner, &watch.owner) { return Ok(SourceLoss::Unrelated); }
        // The picker may have granted the same slot again while cached native
        // scene state still holds the OLD edition. Compare both independently.
        let affected = self.active.iter().chain(&self.outgoing)
            .any(|(id, rev)| id == &watch.id && *rev == watch.rev);
        if affected {
            self.revoke_all();
            retire(self)?;
            return Ok(SourceLoss::OwnerClosed);
        }
        if self.layers.get(&watch.id).is_some_and(|l| l.rev == watch.rev) {
            self.layers.remove(&watch.id);
            return Ok(SourceLoss::InactiveGrantRemoved);
        }
        Ok(SourceLoss::Unrelated)
    }
}

impl NativeEngine {
    /// Call on the same MTA actor that owns gate/engine on exact Windows source
    /// loss. Process this before new Save/Scene or preview delivery. The UI
    /// should immediately clear the old picture when notified of loss.
    /// A completed/delayed fade timer is not proof that native let go.
    pub fn source_revoked(&mut self, gate: &mut CaptureGate, watch: &SourceWatch) -> R<SourceLoss> {
        gate.on_source_loss(watch, |gate| {
            // Make outstanding Rust preview tickets non-presentable before FFI.
            // Stop/preview-off are best-effort; teardown is mandatory even on error.
            // Close joins the actual native owner, which releases scene registry,
            // replay ring and revoked sources. No fallback or automatic restart.
            self.delivery.set_visible(false);
            let stop = self.command(gate, EngineCommand::Stop);
            let off = self.command(gate, EngineCommand::Preview {
                enabled: false, max_w: 1280, max_h: 720, fps: 30,
            });
            let close = self.shutdown();
            close.and(stop).and(off)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::{Layer, LayerKind, Profile, Scene, Transition, WindowLease};
    fn g() -> CaptureGate { CaptureGate::new(env!("CARGO_MANIFEST_DIR")).unwrap() }
    fn window(g: &mut CaptureGate, name: &str, n: u32) -> (Layer, SourceWatch) {
        g.authorize_window(name, WindowLease{ hwnd: n as u64, pid:n, process_birth_filetime: n as u64 }).unwrap();
        let mut layer=Layer::new(name,LayerKind::Window); layer.visible=true;
        (layer,g.source_watch(name).unwrap())
    }
    fn text() -> Layer {let mut l=Layer::new("generated",LayerKind::Text);l.visible=true;l}
    fn scene(id:&str,n:u64,layers:Vec<Layer>,transition:Transition)->EngineCommand{
        EngineCommand::Scene(Scene{id:id.into(),preview_generation:n,transition,layers})
    }
    fn commit(g:&mut CaptureGate,c:EngineCommand){let p=g.prepare(&c).unwrap(); g.commit(p.effect);}
    fn fade()->Transition{Transition::Fade{ms:250}}
    #[test] fn both_sides_of_committed_fade_stop_once_and_invalidate_authority_before_close(){
        for lose_outgoing in [true,false] {
            let mut g=g();let (a,aw)=window(&mut g,"out",10);let (b,bw)=window(&mut g,"in",20);
            commit(&mut g,scene("A",1,vec![a],Transition::Cut));commit(&mut g,scene("B",2,vec![b],fade()));
            let x=if lose_outgoing{&aw}else{&bw};
            let mut closed=0;
            assert_eq!(g.on_source_loss(x,|g|{
                closed+=1;assert!(g.layers.is_empty());assert!(g.outgoing.is_empty());
                assert!(g.prepare(&EngineCommand::Arm(Profile::default())).is_err());
                Ok(())
            }).unwrap(),SourceLoss::OwnerClosed);
            assert_eq!(g.on_source_loss(x,|_| panic!("second close")).unwrap(),SourceLoss::Unrelated);
            assert_eq!(closed,1);assert!(g.source_watch("in").is_none());
        }
    }
    #[test] fn a_different_owner_or_stale_unchosen_source_cannot_kill_new_session(){
        let mut old=g();let (_,ow)=window(&mut old,"w",1);
        let mut g=g();let (_,stale)=window(&mut g,"w",1);let (a,live)=window(&mut g,"w",2);
        commit(&mut g,scene("A",1,vec![a],Transition::Cut));let (_,other)=window(&mut g,"other",3);
        for w in [ow,stale] {assert_eq!(g.on_source_loss(&w,|_|panic!("wrong owner/edition")).unwrap(),SourceLoss::Unrelated);}
        assert_eq!(g.on_source_loss(&other,|_|panic!("idle source")).unwrap(),SourceLoss::InactiveGrantRemoved);
        assert!(g.source_watch("other").is_none());assert!(g.scene_current());
        assert_eq!(g.on_source_loss(&live,|_|Ok(())).unwrap(),SourceLoss::OwnerClosed);
    }
    #[test] fn failure_to_close_is_not_success_and_does_not_restore_grants(){
        let mut g=g();let (a,watch)=window(&mut g,"w",1);commit(&mut g,scene("A",1,vec![a],Transition::Cut));
        commit(&mut g,scene("B",2,vec![text()],fade()));
        assert_eq!(g.on_source_loss(&watch,|_|Err("failed teardown".into())).unwrap_err(),"failed teardown");assert!(g.layers.is_empty());assert!(!g.scene_current());
    }
    #[test] fn superseding_scene_releases_outgoing_but_merely_preparing_it_does_not(){
        let mut g=g();let (a,watch)=window(&mut g,"a",10);let (b,_)=window(&mut g,"b",20);
        commit(&mut g,scene("A",1,vec![a],Transition::Cut));commit(&mut g,scene("B",2,vec![b.clone()],fade()));
        // An uncommitted operation and just time passing do not alter ownership.
        let p=g.prepare(&scene("B",3,vec![b],Transition::Cut)).unwrap();assert_eq!(g.outgoing.len(),1);
        g.commit(p.effect);
        assert_eq!(g.on_source_loss(&watch,|_|panic!("retired outgoing source")).unwrap(),SourceLoss::InactiveGrantRemoved);
        assert!(g.scene_current());
    }
    #[test] fn old_active_revision_still_stops_even_if_picker_slot_has_been_regranted(){
        let mut g=g();let (a,watch)=window(&mut g,"w",1);commit(&mut g,scene("A",1,vec![a],Transition::Cut));
        commit(&mut g,scene("B",2,vec![text()],fade()));
        let _=window(&mut g,"w",2);
        assert!(g.prepare(&EngineCommand::Save(Default::default())).is_err());assert!(!g.scene_current());
        assert_eq!(g.on_source_loss(&watch,|_|Ok(())).unwrap(),SourceLoss::OwnerClosed);
    }
    #[test] fn exact_transition_and_generation_on_scene_switch(){
        assert!(Transition::from_ui(Some("cut"),Some(u64::MAX)).is_err());
        let mut g=g();commit(&mut g,scene("A",1,vec![text()],Transition::Cut));
        for t in [fade(),Transition::Cut]{assert!(g.prepare(&scene("B",1,vec![text()],t)).is_err());}
        assert!(g.prepare(&scene("B",2,vec![text()],fade())).is_ok());
    }
}


#[cfg(test)] #[path = "scene_loss_abi_tests.rs"] mod abi_tests;
