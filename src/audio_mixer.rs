//! OBS-style named source list. No device I/O.
use crate::audio_route::{
    AudioConfig, DeviceChoice, Devices, Microphone, Playback, ResolvedAudio, Unavailable,
};
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    Application(u32),
    Playback(DeviceChoice),
    Microphone(DeviceChoice),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub id: u64,
    pub label: String,
    pub input: Input,
    pub muted: bool,
}
#[derive(Debug, PartialEq, Eq)]
pub enum MixError {
    DuplicateId,
    InvalidLabel,
    DuplicateInput,
    OverlappingPlayback,
    Unavailable(u64, Unavailable),
}
pub fn resolve(
    sources: &[Source],
    devices: Devices<'_>,
) -> Result<Vec<(u64, ResolvedAudio)>, MixError> {
    let mut result: Vec<(u64, ResolvedAudio)> = Vec::new();
    for (i, s) in sources.iter().enumerate() {
        if sources[..i].iter().any(|old| old.id == s.id) {
            return Err(MixError::DuplicateId);
        }
        if s.label.trim().is_empty() {
            return Err(MixError::InvalidLabel);
        }
        if s.muted {
            continue;
        }
        let (cfg, pid) = match &s.input {
            Input::Application(pid) => (
                AudioConfig {
                    playback: Playback::SelectedApp,
                    mic: Microphone::Off,
                },
                Some(*pid),
            ),
            Input::Playback(d) => (
                AudioConfig {
                    playback: Playback::Device(d.clone()),
                    mic: Microphone::Off,
                },
                None,
            ),
            Input::Microphone(d) => (
                AudioConfig {
                    playback: Playback::Off,
                    mic: Microphone::Input(d.clone()),
                },
                None,
            ),
        };
        let r = cfg
            .resolve(
                pid,
                Devices {
                    outputs: devices.outputs,
                    inputs: devices.inputs,
                    default_output: devices.default_output,
                    default_input: devices.default_input,
                },
            )
            .map_err(|e| MixError::Unavailable(s.id, e))?;
        for (_, old) in &result {
            if r == *old {
                return Err(MixError::DuplicateInput);
            }
            // Until app-to-endpoint membership can be verified, don't capture both paths.
            if (r.application.is_some() && old.playback_endpoint.is_some())
                || (old.application.is_some() && r.playback_endpoint.is_some())
            {
                return Err(MixError::OverlappingPlayback);
            }
        }
        result.push((s.id, r));
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn d() -> Devices<'static> {
        Devices {
            outputs: &["game", "chat", "media"],
            inputs: &["mic"],
            default_output: Some("game"),
            default_input: Some("mic"),
        }
    }
    fn source(id: u64, label: &str, input: Input) -> Source {
        Source {
            id,
            label: label.into(),
            input,
            muted: false,
        }
    }
    fn out(id: u64, label: &str) -> Source {
        source(
            id,
            label,
            Input::Playback(DeviceChoice::Endpoint(label.into())),
        )
    }
    #[test]
    fn independently_add_mute_and_remove() {
        let mut s = vec![
            out(1, "game"),
            out(2, "chat"),
            out(3, "media"),
            source(4, "mic", Input::Microphone(DeviceChoice::WindowsDefault)),
        ];
        assert_eq!(resolve(&s, d()).unwrap().len(), 4);
        s[1].muted = true;
        s.remove(2);
        assert_eq!(
            resolve(&s, d())
                .unwrap()
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            [1, 4]
        );
    }
    #[test]
    fn rejects_double_capture_and_duplicate_endpoints() {
        assert_eq!(
            resolve(
                &[
                    out(1, "game"),
                    source(2, "Default", Input::Playback(DeviceChoice::WindowsDefault))
                ],
                d()
            ),
            Err(MixError::DuplicateInput)
        );
        assert_eq!(
            resolve(
                &[
                    out(1, "game"),
                    source(2, "Fortnite", Input::Application(20))
                ],
                d()
            ),
            Err(MixError::OverlappingPlayback)
        );
    }
}
