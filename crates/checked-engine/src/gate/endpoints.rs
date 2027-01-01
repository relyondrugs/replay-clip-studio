//! Host-only metadata picker. No WASAPI activation and no recording. The renderer
//! may nominate a row, never supply its own endpoint, direction, or approval.
use super::{CaptureGate, EngineCommand, Flow, R, valid_str};
use crate::NativeEngine;
use serde_json::Value;
use std::collections::HashSet;

#[derive(Debug)]
struct Row {
    id: String,
    flow: Flow,
    name: String,
}

fn rows(value: &Value) -> R<Vec<Row>> {
    let list = value
        .as_array()
        .filter(|v| v.len() <= 128)
        .ok_or("invalid endpoint inventory")?;
    let mut seen = HashSet::new();
    let mut result = Vec::with_capacity(list.len());
    for item in list {
        let id = item["endpoint"]
            .as_str()
            .filter(|s| valid_str(s, 1024))
            .ok_or("invalid endpoint identity")?;
        if !seen.insert(id) {
            return Err("ambiguous endpoint ID".into());
        }
        let flow = match item["flow"].as_str() {
            Some("render") => Flow::Render,
            Some("capture") => Flow::Capture,
            _ => return Err("unknown endpoint direction".into()),
        };
        let name = item["name"]
            .as_str()
            .filter(|s| valid_str(s, 1024))
            .ok_or("invalid endpoint name")?;
        let label: String = name.chars().filter(|c| !c.is_control() && !matches!(c,
            '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')).take(180).collect();
        result.push(Row {
            id: id.into(),
            flow,
            name: label,
        });
    }
    Ok(result)
}

#[derive(Default)]
pub struct EndpointPicker {
    generation: u64,
    route: Option<String>,
    pending: Vec<Row>,
}
impl EndpointPicker {
    /// Call only on explicit "add audio source". Result is a transient revision.
    pub fn begin(&mut self, engine: &mut NativeEngine, route: &str) -> R<u64> {
        self.cancel();
        if !valid_str(route, 128) {
            return Err("invalid mixer slot".into());
        }
        self.replace(route, engine.list_audio_devices())
    }
    fn replace(&mut self, route: &str, metadata: R<Value>) -> R<u64> {
        self.cancel();
        if !valid_str(route, 128) {
            return Err("invalid mixer slot".into());
        }
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or("endpoint selection expired")?;
        self.pending = rows(&metadata?)?;
        self.route = Some(route.to_owned());
        Ok(self.generation)
    }
    /// Enumerate labels and direction for display. Row index is meaningful only
    /// for this revision. Keep endpoint IDs inside this host/capture boundary.
    pub fn choices(&self) -> impl Iterator<Item = (usize, &str, Flow)> {
        self.pending
            .iter()
            .enumerate()
            .map(|(i, r)| (i, r.name.as_str(), r.flow))
    }
    pub fn cancel(&mut self) {
        self.pending = Vec::new();
        self.route = None;
    }
    /// Only after a native user confirmation for this exact row and route. A
    /// successful list, profile restore, or WebView 'ok' cannot confer consent.
    pub fn confirm_after_native_approval(
        &mut self,
        engine: &mut NativeEngine,
        gate: &mut CaptureGate,
        generation: u64,
        index: usize,
    ) -> R<()> {
        if engine.capture_busy {
            return Err("stop capture before changing audio sources".into());
        }
        let (route, row) = self.take(generation, index)?;
        gate.revoke_audio(&route); // a failed replacement must not leave the old source selected
        grant(gate, &route, &row, engine.list_audio_devices()?)
    }
    fn take(&mut self, generation: u64, index: usize) -> R<(String, Row)> {
        if generation != self.generation || index >= self.pending.len() {
            return Err("expired or invalid endpoint selection".into());
        }
        let mut pending = std::mem::take(&mut self.pending);
        Ok((
            self.route.take().ok_or("expired audio route")?,
            pending.swap_remove(index),
        ))
    }
    /// Route Windows removal/inactive notifications here on the engine owner
    /// thread. None = topology lost: revoke every audio grant. Add/default-role
    /// changes are not a reason to select or enable another endpoint.
    pub fn removed(
        &mut self,
        engine: &mut NativeEngine,
        gate: &mut CaptureGate,
        endpoint: Option<&str>,
    ) -> R<()> {
        self.cancel();
        if gate.remove_endpoint(endpoint) && engine.capture_busy {
            engine.command(gate, EngineCommand::Stop)?;
        }
        Ok(())
    }
}
/// The sound of one program the person picked: "app:name.exe", or "app:@game" for the game
/// in the picture. It is not a device, so it may also be closed right now.
pub fn is_program(id: &str) -> bool {
    id.strip_prefix("app:").is_some_and(|n| {
        n == "@game"
            || valid_str(n, 260)
                && n.len() > 4
                && n.to_ascii_lowercase().ends_with(".exe")
                && !n.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
                && !n.chars().any(char::is_control)
    })
}
/// A trusted in-process UI already holds the exact endpoint the person picked.
/// It must still exist with the same direction; no default or lookalike is used.
pub fn approve_exact(
    engine: &mut NativeEngine,
    gate: &mut CaptureGate,
    route: &str,
    endpoint: &str,
    flow: Flow,
) -> R<()> {
    // A device may join a running capture; one it already uses may not be swapped.
    if engine.capture_busy && gate.active_audio.iter().any(|a| a.0 == route) {
        return Err("stop capture before changing audio sources".into());
    }
    if !valid_str(route, 128) {
        return Err("invalid mixer slot".into());
    }
    gate.revoke_audio(route);
    if is_program(endpoint) && flow == Flow::Render {
        if gate.audio.len() >= 8 {
            return Err("audio route limit reached".into());
        }
        return gate.authorize_audio(route, endpoint, flow);
    }
    let row = Row {
        id: endpoint.into(),
        flow,
        name: String::new(),
    };
    grant(gate, route, &row, engine.list_audio_devices()?)
}
fn grant(gate: &mut CaptureGate, route: &str, selected: &Row, fresh: Value) -> R<()> {
    if !rows(&fresh)?
        .iter()
        .any(|r| r.id == selected.id && r.flow == selected.flow)
    {
        return Err("selected audio device unavailable; choose again".into());
    }
    if !gate.audio.contains_key(route) && gate.audio.len() >= 8 {
        return Err("audio route limit reached".into());
    }
    gate.authorize_audio(route, &selected.id, selected.flow)
}
impl CaptureGate {
    fn remove_endpoint(&mut self, id: Option<&str>) -> bool {
        self.audio
            .retain(|_, r| id.is_some_and(|id| r.value.endpoint != id));
        !self.audio_current()
    }
    fn recheck_audio(&mut self, metadata: R<Value>) -> R<()> {
        let inventory = metadata.and_then(|v| rows(&v));
        // An unavailable or malformed list never preserves old authority.
        self.audio.retain(|_, r| {
            is_program(&r.value.endpoint) || inventory.as_ref().is_ok_and(|rows| {
                rows.iter()
                    .any(|e| e.id == r.value.endpoint && e.flow == r.value.flow)
            })
        });
        inventory?;
        if !self.audio_current() {
            return Err("audio device changed; select it again".into());
        }
        Ok(())
    }
}
impl NativeEngine {
    pub(crate) fn recheck_audio_before_start(&mut self, gate: &mut CaptureGate) -> R<()> {
        if gate.active_audio.is_empty() {
            return Ok(());
        }
        let result = gate.recheck_audio(self.list_audio_devices());
        if result.is_err() && self.capture_busy {
            self.command(gate, EngineCommand::Stop)?;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::AudioRoute;
    use serde_json::json;
    fn gate() -> CaptureGate {
        CaptureGate::new(env!("CARGO_MANIFEST_DIR")).unwrap()
    }
    fn row(id: &str, flow: &str) -> Value {
        json!({"name":"Identical friendly name","flow":flow,"endpoint":id})
    }
    fn fixture() -> Value {
        json!([row("out-A", "render"), row("in-B", "capture")])
    }
    fn route() -> EngineCommand {
        EngineCommand::Audio(vec![AudioRoute {
            id: "slot".into(),
            label: "Game".into(),
            gain_db: 0.,
            muted: false,
            enabled: true,
            filter: 0,
        }])
    }
    fn armed_plan() -> CaptureGate {
        let mut gate = gate();
        let mut p = EndpointPicker::default();
        let rev = p.replace("slot", Ok(fixture())).unwrap();
        grant(&mut gate, "slot", &p.take(rev, 0).unwrap().1, fixture()).unwrap();
        let plan = gate.prepare(&route()).unwrap();
        gate.commit(plan.effect);
        gate
    }
    #[test]
    fn listing_is_not_consent_and_approval_consumes_a_single_revision() {
        let mut gate = gate();
        let mut p = EndpointPicker::default();
        let old = p.replace("slot", Ok(fixture())).unwrap();
        let g = p.replace("slot", Ok(fixture())).unwrap();
        assert_eq!(p.choices().count(), 2);
        assert!(gate.prepare(&route()).is_err());
        assert!(p.take(old, 0).is_err());
        assert!(p.take(g, 2).is_err());
        let (slot, selected) = p.take(g, 1).unwrap();
        assert_eq!(slot, "slot");
        assert!(p.take(g, 1).is_err());
        grant(&mut gate, "slot", &selected, fixture()).unwrap();
        let cmd = gate.prepare(&route()).unwrap().value;
        assert_eq!(cmd["channels"][0]["endpoint"], "in-B");
        assert_eq!(cmd["channels"][0]["flow"], "capture");
    }
    #[test]
    fn twin_name_reorder_is_ok_but_substitution_and_flow_change_are_not() {
        let mut gate = gate();
        let mut p = EndpointPicker::default();
        let g = p.replace("slot", Ok(fixture())).unwrap();
        let (_, choice) = p.take(g, 0).unwrap();
        for fresh in [
            json!([row("other", "render")]),
            json!([row("out-A", "capture")]),
            json!([row("OUT-A", "render")]),
        ] {
            assert!(grant(&mut gate, "slot", &choice, fresh).is_err());
        }
        grant(
            &mut gate,
            "slot",
            &choice,
            json!([row("in-B", "capture"), row("out-A", "render")]),
        )
        .unwrap();
    }
    #[test]
    fn removal_then_reappearance_never_regrants_or_falls_back() {
        let mut g = armed_plan();
        assert!(!g.remove_endpoint(Some("unrelated")));
        assert!(g.audio_current());
        assert!(g.remove_endpoint(Some("out-A")));
        assert!(!g.audio_current());
        assert!(g.prepare(&route()).is_err());
        assert!(g.prepare(&EngineCommand::Save(Default::default())).is_err());
        assert!(g.recheck_audio(Ok(fixture())).is_err());
        assert!(g.prepare(&route()).is_err());
    }
    #[test]
    fn preflight_revokes_missing_ambiguous_changed_or_failed_inventory() {
        for invalid in [
            Ok(json!([])),
            Ok(json!([row("out-A", "capture")])),
            Ok(json!([row("out-A", "render"), row("out-A", "capture")])),
            Err("no inventory".into()),
        ] {
            let mut g = armed_plan();
            assert!(g.recheck_audio(invalid).is_err());
            assert!(g.prepare(&route()).is_err());
        }
        let mut g = armed_plan();
        assert!(g.recheck_audio(Ok(fixture())).is_ok());
        assert!(g.remove_endpoint(None));
        assert!(g.prepare(&route()).is_err());
    }
    #[test]
    fn malformed_or_cancelled_picker_does_not_keep_choices() {
        let mut p = EndpointPicker::default();
        let g = p.replace("slot", Ok(fixture())).unwrap();
        assert!(p.replace("slot", Ok(json!([row("a", "other")]))).is_err());
        assert!(p.take(g, 0).is_err());
        let too_many = Value::Array((0..129).map(|i| row(&i.to_string(), "render")).collect());
        assert!(p.replace("slot", Ok(too_many)).is_err());
        let g = p.replace("slot", Ok(fixture())).unwrap();
        p.cancel();
        assert!(p.take(g, 1).is_err());
    }
    #[test]
    fn newer_mixer_slot_retires_old_approval_and_cannot_be_retargeted() {
        let mut p = EndpointPicker::default();
        let mic = p.replace("mic", Ok(fixture())).unwrap();
        let game = p.replace("game", Ok(fixture())).unwrap();
        assert!(p.take(mic, 1).is_err());
        let (route, row) = p.take(game, 0).unwrap();
        assert_eq!((route.as_str(), row.id.as_str()), ("game", "out-A"));
    }
    #[test]
    fn bounded_grants_allow_replacing_a_slot_but_not_an_unbounded_ninth() {
        let mut g = gate();
        for i in 0..8 {
            let fresh = json!([row(&i.to_string(), "render")]);
            let r = rows(&fresh).unwrap().pop().unwrap();
            grant(&mut g, &i.to_string(), &r, fresh).unwrap();
        }
        let r = rows(&fixture()).unwrap().remove(0);
        assert!(grant(&mut g, "9", &r, fixture()).is_err());
        grant(&mut g, "0", &r, fixture()).unwrap();
        assert_eq!(g.audio.len(), 8);
    }
}
