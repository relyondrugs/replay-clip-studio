//! Editable list of explicitly picked Windows *endpoints*. No COM, device I/O,
//! persistence, or capture. A frozen plan contains copies and never follows a
//! Windows default, label, or newly reconnected device with a different ID.
//! Process-tree audio is a different kind of source and isn't accepted here.
use crate::{
    audio_devices::{AudioDevice, AudioFlow},
    audio_session::AudioSelection,
};

const MAX_ENABLED: usize = 8; // AudioSession + export mux limit.
const MAX_STORED: usize = 32;
const MAX_RING_BYTES: usize = 256 << 20;
const MIN_RATE: u64 = 8_000; // Lowest mono PCM16 format accepted by AudioSession.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSource {
    pub selection: AudioSelection,
    pub muted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioPlan {
    sources: Vec<PlannedSource>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedAudioPlan {
    selections: Vec<AudioSelection>,
    keep_ms: u64,
    ring_budget_bytes: usize,
}
impl PreparedAudioPlan {
    pub fn selections(&self) -> &[AudioSelection] {
        &self.selections
    }
    /// Empty selections mean video-only: do not call AudioSession::arm.
    pub fn into_parts(self) -> (Vec<AudioSelection>, u64, usize) {
        (self.selections, self.keep_ms, self.ring_budget_bytes)
    }
}

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 16_384
        && s.trim() == s
        && !s.chars().any(char::is_control)
        && ![
            "default",
            "system default",
            "default communications",
            "communications default",
            "all",
        ]
        .iter()
        .any(|v| s.eq_ignore_ascii_case(v))
}
impl AudioPlan {
    pub fn sources(&self) -> &[PlannedSource] {
        &self.sources
    }
    fn position(&self, id: &str) -> Result<usize, String> {
        self.sources
            .iter()
            .position(|r| r.selection.device.id == id)
            .ok_or_else(|| "Audio source is not in this plan.".into())
    }
    fn check_label(&self, label: &str, except: Option<usize>) -> Result<(), String> {
        if label.is_empty()
            || label.trim() != label
            || label.chars().count() > 96
            || label.chars().any(char::is_control)
        {
            return Err(
                "Give the source a printable label of 1 to 96 characters without outer spaces."
                    .into(),
            );
        }
        let key = label.to_lowercase();
        if self
            .sources
            .iter()
            .enumerate()
            .any(|(i, r)| Some(i) != except && r.selection.label.to_lowercase() == key)
        {
            return Err(
                "Each audio source needs a different label, including muted sources.".into(),
            );
        }
        Ok(())
    }
    fn enabled(&self) -> usize {
        self.sources.iter().filter(|r| !r.muted).count()
    }
    /// Add the actual picker object, not a display name or an inferred system default.
    pub fn add(&mut self, picked: &AudioDevice, label: impl Into<String>) -> Result<(), String> {
        if self.sources.len() >= MAX_STORED {
            return Err("The source list is full (32).".into());
        }
        if !valid_id(&picked.id) {
            return Err("Pick a specific Windows endpoint, not a default.".into());
        }
        if self
            .sources
            .iter()
            .any(|r| r.selection.device.id == picked.id)
        {
            return Err("That exact endpoint is already in the list.".into());
        }
        let label = label.into();
        self.check_label(&label, None)?;
        if self.enabled() >= MAX_ENABLED {
            return Err("Mute or remove a source first; up to eight may be enabled.".into());
        }
        self.sources.push(PlannedSource {
            selection: AudioSelection {
                device: picked.clone(),
                label,
            },
            muted: false,
        });
        Ok(())
    }
    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        let i = self.position(id)?;
        self.sources.remove(i);
        Ok(())
    }
    pub fn set_muted(&mut self, id: &str, muted: bool) -> Result<(), String> {
        let i = self.position(id)?;
        if !muted && self.sources[i].muted && self.enabled() >= MAX_ENABLED {
            return Err("Up to eight audio sources may be enabled.".into());
        }
        self.sources[i].muted = muted;
        Ok(())
    }
    pub fn rename(&mut self, id: &str, label: impl Into<String>) -> Result<(), String> {
        let i = self.position(id)?;
        let label = label.into();
        self.check_label(&label, Some(i))?;
        self.sources[i].selection.label = label;
        Ok(())
    }
    /// Selected, unmuted sources exactly as picked. The recorder re-checks each
    /// endpoint itself before opening it.
    pub fn enabled_selections(&self) -> Vec<AudioSelection> {
        self.sources
            .iter()
            .filter(|r| !r.muted)
            .map(|r| r.selection.clone())
            .collect()
    }
    /// One simple choice per direction: replaces every source of that direction,
    /// or removes them when `picked` is `None`. The plan is unchanged on error.
    pub fn choose(
        &mut self,
        flow: AudioFlow,
        picked: Option<&AudioDevice>,
        label: &str,
    ) -> Result<(), String> {
        if picked.is_some_and(|d| d.flow != flow) {
            return Err("That device cannot be used here.".into());
        }
        let mut next = self.clone();
        next.sources.retain(|r| r.selection.device.flow != flow);
        if let Some(d) = picked {
            next.add(d, label)?;
        }
        *self = next;
        Ok(())
    }
    /// Resolve against one current enumeration snapshot. Missing, ambiguous or
    /// wrong-flow enabled IDs reject the *entire* plan. A muted device may be unplugged.
    /// Budget preflight checks even the cheapest supported layout can fit. Actual
    /// native-rate/channel bytes cannot be known from a picker listing; AudioSession
    /// enforces the exact aggregate bound after negotiation, rolling back on failure.
    pub fn prepare(
        &self,
        inventory: &[AudioDevice],
        keep_ms: u64,
        ring_budget_bytes: usize,
    ) -> Result<PreparedAudioPlan, String> {
        if !(1..=180_000).contains(&keep_ms)
            || ring_budget_bytes == 0
            || ring_budget_bytes > MAX_RING_BYTES
        {
            return Err(
                "Use a replay duration of 1–180000 ms and a PCM ring budget of 1 byte–256 MiB."
                    .into(),
            );
        }
        let n = self.enabled();
        if n > MAX_ENABLED {
            return Err("Too many enabled audio routes.".into());
        }
        let minimum = crate::audio_replay::AudioReplay::required_bytes(MIN_RATE as u32, 1, keep_ms)
            .map_err(|e| e.to_string())?
            .checked_mul(n)
            .ok_or("audio budget overflow")? as u64;
        if minimum > ring_budget_bytes as u64 {
            return Err("Audio budget cannot hold the selected interval even at the lowest mono sample rate.".into());
        }
        let mut selections = Vec::with_capacity(n);
        for r in self.sources.iter().filter(|r| !r.muted) {
            let wanted = &r.selection;
            let mut matches = inventory.iter().filter(|d| d.id == wanted.device.id);
            let Some(actual) = matches.next() else {
                return Err(format!(
                    "{} is unavailable. Pick an endpoint or mute the source.",
                    wanted.label
                ));
            };
            if matches.next().is_some() || actual.flow != wanted.device.flow {
                return Err(format!(
                    "{} has an ambiguous or mismatched endpoint. Pick it again.",
                    wanted.label
                ));
            }
            selections.push(AudioSelection {
                device: actual.clone(),
                label: wanted.label.clone(),
            });
        }
        Ok(PreparedAudioPlan {
            selections,
            keep_ms,
            ring_budget_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_devices::AudioFlow::{Capture, Render};
    fn dev(id: &str, flow: crate::audio_devices::AudioFlow) -> AudioDevice {
        AudioDevice {
            id: id.into(),
            name: "Same driver name".into(),
            flow,
        }
    }
    fn ready(p: &AudioPlan, live: &[AudioDevice]) -> Result<PreparedAudioPlan, String> {
        p.prepare(live, 1000, 1 << 20)
    }
    #[test]
    fn simple_choice_replaces_one_direction_and_starts_empty() {
        let mut p = AudioPlan::default();
        assert!(p.enabled_selections().is_empty());
        p.choose(Render, Some(&dev("speakers", Render)), "Game").unwrap();
        p.choose(Capture, Some(&dev("mic", Capture)), "Mic").unwrap();
        p.choose(Render, Some(&dev("gaming", Render)), "Game").unwrap();
        let ids = |p: &AudioPlan| -> Vec<String> {
            p.enabled_selections().into_iter().map(|s| s.device.id).collect()
        };
        assert_eq!(ids(&p), ["mic", "gaming"]);
        assert!(p.choose(Capture, Some(&dev("speakers", Render)), "Mic").is_err());
        assert!(p.choose(Render, Some(&dev("default", Render)), "Game").is_err());
        assert_eq!(ids(&p), ["mic", "gaming"], "a rejected choice changes nothing");
        p.choose(Capture, None, "Mic").unwrap();
        assert_eq!(ids(&p), ["gaming"]);
        p.set_muted("gaming", true).unwrap();
        assert!(p.enabled_selections().is_empty());
    }
    #[test]
    fn same_names_distinct_ids_and_frozen_independent_stems() {
        let live = [
            dev("game", Render),
            dev("chat", Render),
            dev("mic", Capture),
        ];
        let mut p = AudioPlan::default();
        for (d, l) in live.iter().zip(["Games", "Friends", "My mic"]) {
            p.add(d, l).unwrap()
        }
        p.set_muted("chat", true).unwrap();
        let frozen = ready(&p, &live).unwrap();
        p.rename("game", "Browser").unwrap();
        p.remove("mic").unwrap();
        let (s, ms, budget) = frozen.into_parts();
        assert_eq!((ms, budget), (1000, 1 << 20));
        assert_eq!(s.len(), 2);
        assert_eq!(
            (&s[0].label, s[0].device.flow),
            (&"Games".to_owned(), Render)
        );
        assert_eq!(s[1].device.id, "mic");
        assert_eq!(ready(&p, &live).unwrap().selections()[0].label, "Browser");
    }
    #[test]
    fn rejects_default_duplicate_and_conflicting_label_without_mutation() {
        let a = dev("a", Render);
        let b = dev("b", Capture);
        let mut p = AudioPlan::default();
        p.add(&a, "Game").unwrap();
        p.add(&b, "Mic").unwrap();
        p.set_muted("a", true).unwrap();
        let old = p.clone();
        for label in ["game", "bad\nname", "   ", " trimmed"] {
            assert!(p.rename("b", label).is_err())
        }
        assert!(p.add(&a, "Again").is_err());
        assert!(p.add(&dev("default", Render), "Windows").is_err());
        assert!(p.remove("unknown").is_err());
        assert_eq!(p, old);
    }
    #[test]
    fn missing_or_wrong_direction_and_duplicate_inventory_fail_closed() {
        let a = dev("picked", Render);
        let mut p = AudioPlan::default();
        p.add(&a, "Output").unwrap();
        for live in [
            vec![],
            vec![dev("other", Render)],
            vec![dev("picked", Capture)],
            vec![a.clone(), a.clone()],
        ] {
            assert!(ready(&p, &live).is_err())
        }
        let mut renamed = a.clone();
        renamed.name = "Changed Windows name".into();
        let s = ready(&p, &[renamed]).unwrap();
        assert_eq!(s.selections()[0].label, "Output");
        assert_eq!(s.selections()[0].device.name, "Changed Windows name");
        p.set_muted("picked", true).unwrap();
        assert!(ready(&p, &[]).unwrap().selections().is_empty());
        assert!(
            ready(&AudioPlan::default(), &[])
                .unwrap()
                .selections()
                .is_empty()
        );
    }
    #[test]
    fn enforces_limits_at_add_unmute_and_prepare() {
        let mut p = AudioPlan::default();
        let live: Vec<_> = (0..9).map(|i| dev(&i.to_string(), Render)).collect();
        for d in &live[..8] {
            p.add(d, &d.id).unwrap()
        }
        assert!(p.add(&live[8], "8").is_err());
        p.set_muted("0", true).unwrap();
        p.add(&live[8], "8").unwrap();
        assert!(p.set_muted("0", false).is_err());
        let required = crate::audio_replay::AudioReplay::required_bytes(MIN_RATE as u32,1,1_000).unwrap()*8;
        assert!(p.prepare(&live, 1_000, required-1).is_err());
        assert_eq!(p.prepare(&live,1_000,required).unwrap().selections().len(),8);
        assert!(p.prepare(&live, 180_001, 1 << 20).is_err());
        assert!(p.prepare(&live, 1, MAX_RING_BYTES + 1).is_err());
    }
}
