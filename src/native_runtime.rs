//! Explicitly selected experimental video-only native capture. The stable
//! recorder is not a fallback: a native source failure revokes saves.
use crate::{
    audio_plan::PreparedAudioPlan,
    native_av_runtime::NativeAvRuntime,
    native_broker::{BrokerPhase, NativeBroker},
    native_save::{self, AudioIntent},
    replay_dispatch::{CaptureSave, ReplayDispatch, SaveReport},
    window_targets::WindowTarget,
};
use std::{io, path::PathBuf, sync::Arc};

#[cfg(feature = "native-quality-candidate")]
use crate::native_broker::quality_candidate::{CandidateBroker, Profile};

/// The selected target and compressed-video ring cap, not measured throughput,
/// frame cadence or total memory. Audio and any committed Save are separate.
#[cfg(feature = "native-quality-candidate")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CandidateQuality {
    pub profile: Profile,
    pub video_budget_bytes: usize,
}
#[cfg(feature = "native-quality-candidate")]
impl CandidateQuality {
    fn active_target(self, phase: BrokerPhase) -> Option<(u32, u32)> {
        // Only an exact ArmAccepted ACK enters StartingVideo. No confirmed
        // active target remains after terminal revocation, even if once armed.
        matches!(phase, BrokerPhase::StartingVideo | BrokerPhase::Streaming)
            .then(|| self.profile.target())
    }
}

pub struct NativeRuntime {
    broker: Arc<NativeBroker>,
    #[cfg(feature = "native-quality-candidate")]
    quality: Option<CandidateQuality>,
}
impl NativeRuntime {
    pub fn bind(target: &WindowTarget, seconds: u32) -> io::Result<Self> {
        Ok(Self {
            broker: Arc::new(NativeBroker::bind_selected_with_seconds(target, seconds)?),
            #[cfg(feature = "native-quality-candidate")]
            quality: None,
        })
    }
    /// Explicit opt-in: bind the selected source with the requested candidate
    /// profile. Never Arm, capture, retry using v1, or open audio here.
    #[cfg(feature = "native-quality-candidate")]
    pub fn bind_quality(target: &WindowTarget, seconds: u32, profile: Profile) -> io::Result<Self> {
        let candidate = CandidateBroker::bind_selected(target, seconds, profile)?;
        let quality = CandidateQuality {
            profile,
            video_budget_bytes: candidate.video_budget_bytes(),
        };
        Ok(Self {
            broker: Arc::new(candidate.into_inner()),
            quality: Some(quality),
        })
    }
    /// None on the stable path. A requested profile is not an accepted Arm.
    #[cfg(feature = "native-quality-candidate")]
    pub fn candidate_quality(&self) -> Option<CandidateQuality> {
        self.quality
    }
    /// None before a valid Arm ACK, on revocation, or for a stable v1 session.
    #[cfg(feature = "native-quality-candidate")]
    pub fn active_quality_target(&self) -> Option<(u32, u32)> {
        self.quality?.active_target(self.phase())
    }
    pub fn phase(&self) -> BrokerPhase {
        self.broker.phase()
    }
    pub fn ready_ms(&self) -> u64 {
        self.broker.ready_ms()
    }
    pub fn generation(&self) -> u64 {
        self.broker.generation()
    }
    pub fn arm(
        &self,
        dispatch: &ReplayDispatch,
        folder: PathBuf,
        store: PathBuf,
    ) -> io::Result<CaptureSave> {
        if self.phase() != BrokerPhase::Bound {
            return Err(io::Error::other(
                "Native source must be prepared before Arm.",
            ));
        }
        let generation = self.generation();
        let ticks = u64::from(self.broker.retention_seconds()) * 10_000_000;
        // The terminal callback owns a save token, not a strong reference to its
        // broker through the factory, so stopping/dropping cannot form a cycle.
        let weak = Arc::downgrade(&self.broker);
        let admission = self.broker.admission_flag();
        let save = dispatch.begin_guarded_factory(
            Some(Arc::new(move || admission.is_open())),
            move || {
                let broker = weak
                    .upgrade()
                    .ok_or_else(|| "Native capture ended.".to_owned())?;
                let snapshot = broker
                    .snapshot(generation, ticks)
                    .map_err(|e| e.to_string())?;
                let folder = folder.clone();
                let store = store.clone();
                Ok(Box::new(move || {
                    let result = native_save::save_new(
                        &snapshot,
                        AudioIntent::VideoOnly { generation },
                        &folder,
                        &store,
                    )?;
                    Ok(SaveReport {
                        path: result.path,
                        warnings: result.warnings,
                    })
                }))
            },
        );
        let revoke = save.clone();
        if let Err(e) = self
            .broker
            .register_terminal_handler(move |_| revoke.disarm())
        {
            save.disarm();
            self.broker.stop();
            return Err(e);
        }
        if let Err(e) = self.broker.arm() {
            save.disarm();
            self.broker.stop();
            return Err(e);
        }
        Ok(save)
    }
    /// The caller must deliberately select the experimental AV mode and freeze
    /// an explicit endpoint plan. This is never invoked by video-only Arm.
    pub fn arm_av(
        &self,
        prepared: PreparedAudioPlan,
        dispatch: &ReplayDispatch,
        folder: PathBuf,
        store: PathBuf,
    ) -> Result<NativeAvRuntime, String> {
        NativeAvRuntime::arm_selected(
            self.broker.clone(),
            prepared,
            self.broker.retention_seconds(),
            dispatch,
            folder,
            store,
        )
    }
    /// Explicit experimental app-tree plan only. This cannot widen to an output mix.
    #[cfg(feature = "native-app-audio")]
    pub fn arm_app(
        &self,
        plan: crate::audio_session::app::ProcessTreePlan,
        dispatch: &ReplayDispatch,
        folder: PathBuf,
        store: PathBuf,
    ) -> Result<NativeAvRuntime, String> {
        NativeAvRuntime::arm_selected_application(
            self.broker.clone(), plan, self.broker.retention_seconds(), dispatch, folder, store,
        )
    }
    pub fn cleanup_complete(&self) -> bool {
        self.broker.wait_reaped(std::time::Duration::ZERO)
    }
    pub fn stop(&self) {
        self.broker.stop();
    }
}
impl Drop for NativeRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(all(test, feature = "native-quality-candidate"))]
mod quality_tests {
    use super::*;
    use crate::native_session::Termination;

    #[test]
    fn requested_targets_never_imply_live_until_arm_ack_or_after_revoke() {
        for profile in [Profile::Fps30At8Mbps, Profile::Fps60At16Mbps] {
            for seconds in [15, 30, 60] {
                let q = CandidateQuality {
                    profile,
                    video_budget_bytes: profile.video_budget_bytes(seconds).unwrap(),
                };
                for phase in [
                    BrokerPhase::Binding,
                    BrokerPhase::Bound,
                    BrokerPhase::ArmPending,
                    BrokerPhase::Ended(Termination::Stopped),
                ] {
                    assert_eq!(q.active_target(phase), None);
                }
                for phase in [BrokerPhase::StartingVideo, BrokerPhase::Streaming] {
                    assert_eq!(q.active_target(phase), Some(profile.target()));
                }
            }
        }
    }

    #[test]
    fn unsupported_retention_returns_error_without_spawning_or_defaulting() {
        let invalid = WindowTarget {
            hwnd: 0,
            pid: 0,
            title: String::new(),
        };
        for seconds in [0, 16, u32::MAX] {
            let out = NativeRuntime::bind_quality(&invalid, seconds, Profile::Fps60At16Mbps);
            assert!(matches!(out, Err(e) if e.kind() == io::ErrorKind::InvalidInput));
        }
    }
}
