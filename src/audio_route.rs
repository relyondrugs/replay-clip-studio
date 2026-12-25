//! Audio routing configuration only. Capture devices are not opened here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Playback {
    #[default]
    Off,
    SelectedApp,
    Device(DeviceChoice),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceChoice {
    WindowsDefault,
    Endpoint(String),
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Microphone {
    #[default]
    Off,
    Input(DeviceChoice),
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioConfig {
    pub playback: Playback,
    pub mic: Microphone,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    MissingApplication,
    PlaybackDevice,
    MicrophoneDevice,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedAudio {
    pub application: Option<u32>,
    pub playback_endpoint: Option<String>,
    pub mic_endpoint: Option<String>,
}
pub struct Devices<'a> {
    pub outputs: &'a [&'a str],
    pub inputs: &'a [&'a str],
    pub default_output: Option<&'a str>,
    pub default_input: Option<&'a str>,
}
fn endpoint<'a>(
    choice: &'a DeviceChoice,
    allowed: &[&str],
    default: Option<&'a str>,
) -> Option<&'a str> {
    let id = match choice {
        DeviceChoice::WindowsDefault => default?,
        DeviceChoice::Endpoint(id) => id.as_str(),
    };
    (!id.is_empty() && allowed.contains(&id)).then_some(id)
}
impl AudioConfig {
    /// Resolve at an explicit start/reconfigure boundary. A missing route is an error, never a fallback.
    pub fn resolve(
        &self,
        pid: Option<u32>,
        devices: Devices<'_>,
    ) -> Result<ResolvedAudio, Unavailable> {
        let mut result = ResolvedAudio {
            application: None,
            playback_endpoint: None,
            mic_endpoint: None,
        };
        match &self.playback {
            Playback::Off => (),
            Playback::SelectedApp => {
                result.application = Some(
                    pid.filter(|&pid| pid != 0)
                        .ok_or(Unavailable::MissingApplication)?,
                )
            }
            Playback::Device(d) => {
                result.playback_endpoint = Some(
                    endpoint(d, devices.outputs, devices.default_output)
                        .ok_or(Unavailable::PlaybackDevice)?
                        .into(),
                )
            }
        }
        if let Microphone::Input(d) = &self.mic {
            result.mic_endpoint = Some(
                endpoint(d, devices.inputs, devices.default_input)
                    .ok_or(Unavailable::MicrophoneDevice)?
                    .into(),
            );
        }
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn devices() -> Devices<'static> {
        Devices {
            outputs: &["headset", "speakers"],
            inputs: &["mic"],
            default_output: Some("speakers"),
            default_input: Some("mic"),
        }
    }
    #[test]
    fn default_does_not_open_any_device() {
        let r = AudioConfig::default().resolve(Some(42), devices()).unwrap();
        assert_eq!(
            r,
            ResolvedAudio {
                application: None,
                playback_endpoint: None,
                mic_endpoint: None
            }
        );
    }
    #[test]
    fn app_only_does_not_enable_output_or_mic() {
        let c = AudioConfig {
            playback: Playback::SelectedApp,
            mic: Microphone::Off,
        };
        assert_eq!(
            c.resolve(None, devices()),
            Err(Unavailable::MissingApplication)
        );
        assert_eq!(
            c.resolve(Some(42), devices()).unwrap(),
            ResolvedAudio {
                application: Some(42),
                playback_endpoint: None,
                mic_endpoint: None
            }
        );
    }
    #[test]
    fn disconnect_never_switches_to_default() {
        let c = AudioConfig {
            playback: Playback::Device(DeviceChoice::Endpoint("disconnected".into())),
            mic: Microphone::Off,
        };
        assert_eq!(c.resolve(None, devices()), Err(Unavailable::PlaybackDevice));
        let c = AudioConfig {
            playback: Playback::Device(DeviceChoice::WindowsDefault),
            mic: Microphone::Input(DeviceChoice::Endpoint("mic".into())),
        };
        assert_eq!(
            c.resolve(None, devices()).unwrap(),
            ResolvedAudio {
                application: None,
                playback_endpoint: Some("speakers".into()),
                mic_endpoint: Some("mic".into())
            }
        );
    }
}
