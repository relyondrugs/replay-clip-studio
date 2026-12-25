//! On explicit Save only: join a native video snapshot with the SAME QPC-range
//! audio snapshot. No capture, device selection, or default fallback here.
use crate::{
    audio_devices::AudioFlow,
    audio_mux,
    audio_session::{AudioSelection, AudioSnapshot},
    clip_inspect, clip_provenance, native_mux,
    native_replay::Snapshot,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
static SERIAL: AtomicU64 = AtomicU64::new(0);
fn suffix() -> String {
    format!(
        "{}-{}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    )
}
fn invalid(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text)
}
#[derive(Debug)]
pub struct NativeSave {
    pub path: PathBuf,
    pub independent_tracks_verified: bool,
    pub warnings: Vec<String>,
}
fn matching(video: (u64, u64), audio: (u64, u64)) -> io::Result<()> {
    if video.0 >= video.1 || video != audio {
        return Err(invalid(
            "Video and audio must use the same exact capture interval.",
        ));
    }
    Ok(())
}
/// Must be constructed from an immutable source plan for the armed generation.
/// A failed audio capture cannot be represented by the deliberate video-only variant.
pub enum AudioIntent<'a> {
    VideoOnly {
        generation: u64,
    },
    Selected {
        generation: u64,
        expected: &'a [AudioSelection],
        captured: &'a AudioSnapshot,
    },
}
fn matching_generation(video: u64, plan: u64, captured: Option<u64>) -> io::Result<()> {
    if video == 0 || video != plan || captured.is_some_and(|v| v != video) {
        return Err(invalid(
            "Audio and video do not belong to the same armed generation.",
        ));
    }
    Ok(())
}
struct Stage(PathBuf);
impl Stage {
    fn new(folder: &Path) -> io::Result<Self> {
        let dir = folder.join(format!(".native-save-{}", suffix()));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("video.mp4"));
        let _ = fs::remove_file(self.0.join("with-stems.mp4"));
        let _ = fs::remove_dir(&self.0);
    }
}
/// Caller owns a single export permit and a video/audio snapshot from one armed
/// session. A missing/failed selected audio route MUST NOT be silently omitted.
pub fn save_new(
    video: &Snapshot,
    intent: AudioIntent<'_>,
    folder: &Path,
    store: &Path,
) -> io::Result<NativeSave> {
    let mut warnings = vec![];
    let range = (video.start_qpc_100ns, video.end_qpc_100ns);
    if range.0 >= range.1 {
        return Err(invalid("No valid video interval."));
    }
    let audio = match intent {
        AudioIntent::VideoOnly { generation } => {
            matching_generation(video.generation, generation, None)?;
            None
        }
        AudioIntent::Selected {
            generation,
            expected,
            captured,
        } => {
            matching_generation(video.generation, generation, Some(captured.generation()))?;
            if expected.is_empty()
                || expected.len() != captured.tracks().len()
                || expected
                    .iter()
                    .zip(captured.tracks())
                    .any(|(a, b)| a != &b.selection)
            {
                return Err(invalid(
                    "A selected audio route changed or is missing; no automatic video-only export.",
                ));
            }
            Some(captured)
        }
    };
    if let Some(audio) = audio {
        matching(range, audio.interval())?;
        if audio.tracks().is_empty() {
            return Err(invalid("No selected audio snapshot."));
        }
        for s in audio.tracks() {
            // Do not export under the pretense of full coverage when a selected
            // route did not span the video. Small packet-edge gaps are disclosed.
            const EDGE_LIMIT: u64 = 500_000; // 50ms, deliberately conservative.
            let rate = u64::from(s.pcm.sample_rate);
            if rate == 0 {
                return Err(invalid("Invalid audio sample rate."));
            }
            if s.sample_coverage.total_frames == 0
                || s.sample_coverage.missing_frames >= s.sample_coverage.total_frames
            {
                return Err(invalid(
                    "A selected audio track had no observed frames in this interval.",
                ));
            }
            let max_gap_ticks = (u128::from(s.sample_coverage.longest_missing_frames) * 10_000_000
                / u128::from(rate)) as u64;
            let total_missing_ticks = (u128::from(s.sample_coverage.missing_frames) * 10_000_000
                / u128::from(rate)) as u64;
            let substantial_total = s.sample_coverage.missing_frames.saturating_mul(100)
                > s.sample_coverage.total_frames
                && total_missing_ticks > EDGE_LIMIT;
            if s.unobserved_lead_100ns > EDGE_LIMIT
                || s.unobserved_tail_100ns > EDGE_LIMIT
                || max_gap_ticks > EDGE_LIMIT
                || substantial_total
            {
                return Err(invalid(
                    "A selected audio track has incomplete coverage. Try saving again once ready.",
                ));
            }
            if s.sample_coverage.missing_frames > 0
                || s.unobserved_lead_100ns > 0
                || s.unobserved_tail_100ns > 0
                || s.coverage.invalid_timestamps > 0
                || s.coverage.discontinuities > 0
            {
                warnings.push(format!(
                    "{}: audio session reported a timing gap or discontinuity; check the clip.",
                    s.selection.label
                ));
            }
        }
    }
    fs::create_dir_all(folder)?;
    let dir = folder.canonicalize()?;
    let dest = dir.join(format!("Replay-{}.mp4", suffix()));
    let Some(audio) = audio else {
        native_mux::write_new(video, &dest)?;
        return Ok(NativeSave {
            path: dest,
            independent_tracks_verified: false,
            warnings,
        });
    };
    let stage = Stage::new(&dir)?;
    let video_path = stage.0.join("video.mp4");
    native_mux::write_new(video, &video_path)?;
    let aligned = audio.aligned_stems();
    let private = stage.0.join("with-stems.mp4");
    audio_mux::mux_video_stems(&video_path, &aligned, &private)?;
    // Register track provenance against private immutable stage bytes before
    // publishing into the visible Library. No user-visible incomplete file.
    let verified = (|| -> io::Result<()> {
        let info = clip_inspect::inspect_clip(&private)?;
        if info.audio.len() != audio.tracks().len() {
            return Err(invalid("Unexpected output track count."));
        }
        let mut stems = Vec::new();
        for (stream, track) in info.audio.iter().zip(audio.tracks()) {
            if stream.label != track.selection.label || stream.labeled_mix {
                return Err(invalid("Unexpected output audio track label."));
            }
            let role = match track.selection.device.flow {
                AudioFlow::Capture => clip_provenance::StemRole::Mic,
                AudioFlow::Render => clip_provenance::StemRole::Other,
            };
            stems.push(clip_provenance::Stem {
                index: stream.index,
                role,
            });
        }
        stems.sort_by_key(|s| s.index);
        match clip_provenance::write_new(store, &private, &stems) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                match clip_provenance::read_verified(store, &private) {
                    Ok(existing) if existing == stems => Ok(()),
                    _ => Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "Conflicting existing track provenance; not publishing this clip.",
                    )),
                }
            }
            Err(e) => Err(e),
        }
    })();
    if verified
        .as_ref()
        .is_err_and(|e| e.kind() == io::ErrorKind::AlreadyExists)
    {
        return Err(verified.unwrap_err());
    }
    // Reuse the same-volume MoveFileW no-replace publication already used
    // by the working replay exporter, including non-NTFS Windows volumes.
    crate::replay_export::publish_new_file(&private, &dest)?;
    let independent_tracks_verified = verified.is_ok();
    if let Err(e) = verified {
        warnings.push(format!(
            "Clip saved, but separate-track editing metadata was not verified: {e}"
        ));
    }
    Ok(NativeSave {
        path: dest,
        independent_tracks_verified,
        warnings,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_interval_or_no_mux() {
        assert!(matching((100, 200), (100, 200)).is_ok());
        assert!(matching((100, 200), (101, 200)).is_err());
        assert!(matching((100, 200), (100, 201)).is_err());
        assert!(matching((100, 100), (100, 100)).is_err());
        assert!(matching_generation(10, 10, Some(10)).is_ok());
        assert!(matching_generation(10, 11, Some(10)).is_err());
        assert!(matching_generation(10, 10, Some(0)).is_err());
    }

    #[test]
    fn different_route_or_generation_or_unobserved_gap_never_exports() {
        use crate::{
            audio_devices::AudioDevice,
            audio_replay::{AlignedPcm, SampleCoverage},
            audio_session::{Coverage, StemSnapshot},
        };
        let route = AudioSelection {
            device: AudioDevice {
                id: "owned-fixture".into(),
                name: "Fixture".into(),
                flow: AudioFlow::Render,
            },
            label: "Synthetic".into(),
        };
        let video = Snapshot {
            generation: 42,
            start_qpc_100ns: 100_000_000,
            end_qpc_100ns: 200_000_000,
            units: vec![],
            bytes: 0,
        };
        let snap = |generation, missing| {
            AudioSnapshot::synthetic(
                generation,
                video.start_qpc_100ns,
                video.end_qpc_100ns,
                vec![StemSnapshot {
                    selection: route.clone(),
                    pcm: AlignedPcm {
                        sample_rate: 48_000,
                        channels: 1,
                        samples: vec![0; 480_000],
                    },
                    channel_mask: 0,
                    coverage: Coverage::default(),
                    sample_coverage: SampleCoverage {
                        total_frames: 480_000,
                        missing_frames: missing,
                        longest_missing_frames: missing,
                        longest_missing_range: None,
                    },
                    unobserved_lead_100ns: 0,
                    unobserved_tail_100ns: 0,
                }],
            )
        };
        let folder = std::env::temp_dir().join(format!("ReplayNoPublish-{}", suffix()));
        let store = folder.join("metadata");
        let a = snap(41, 0);
        assert!(
            save_new(
                &video,
                AudioIntent::Selected {
                    generation: 42,
                    expected: std::slice::from_ref(&route),
                    captured: &a
                },
                &folder,
                &store
            )
            .is_err()
        );
        let a = snap(42, 0);
        let mut changed = route.clone();
        changed.device.id = "other-fixture".into();
        assert!(
            save_new(
                &video,
                AudioIntent::Selected {
                    generation: 42,
                    expected: std::slice::from_ref(&changed),
                    captured: &a
                },
                &folder,
                &store
            )
            .is_err()
        );
        let a = snap(42, 479_904);
        assert!(
            save_new(
                &video,
                AudioIntent::Selected {
                    generation: 42,
                    expected: std::slice::from_ref(&route),
                    captured: &a
                },
                &folder,
                &store
            )
            .unwrap_err()
            .to_string()
            .contains("incomplete coverage")
        );
        assert!(!folder.exists());
    }
}

#[cfg(all(test, windows))]
mod archived_selected_save {
    use super::*;
    use crate::{
        audio_devices::AudioDevice,
        audio_replay::AudioReplay,
        audio_session::{Coverage, StemSnapshot},
        clip_provenance::{Stem, StemRole},
        native_replay::NativeReplay,
        native_stream::{SelectedEnd, SelectedIdentity, SelectedRecord, SelectedStream},
    };
    use std::{
        io::Write,
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    const TICKS: u64 = 10_000_000;

    // Only our new, exclusive fixture directory and our known single-level outputs.
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            for name in ["clips", "proof"] {
                let d = self.0.join(name);
                if let Ok(files) = fs::read_dir(&d) {
                    for f in files.flatten() {
                        let _ = fs::remove_file(f.path());
                    }
                }
                let _ = fs::remove_dir(d);
            }
            let _ = fs::remove_file(self.0.join("original.h264"));
            let _ = fs::remove_dir(&self.0);
        }
    }

    fn audio(
        v: &Snapshot,
        routes: &[AudioSelection],
        omit_chat_packet: bool,
    ) -> io::Result<AudioSnapshot> {
        const RATE: u64 = 48_000;
        let grid = |q: u64| (q * RATE + TICKS / 2) / TICKS;
        let start = grid(v.start_qpc_100ns);
        let count = grid(v.end_qpc_100ns) - start;
        let stamp = |i: u64| ((start + i) * TICKS + RATE / 2) / RATE;
        let mut stems = Vec::new();
        for (i, route) in routes.iter().enumerate() {
            let mut ring = AudioReplay::new(RATE as u32, 1, 3000, 1 << 20)?;
            let cue = RATE / 4 * (i as u64 + 1);
            let length = RATE / 10;
            let dropped = omit_chat_packet && i == 1;
            ring.push_silence(v.start_qpc_100ns, cue as u32)?;
            if !dropped {
                let samples: Vec<_> = (0..length)
                    .map(|n| {
                        let phase = std::f64::consts::TAU * (400.0 * (i + 1) as f64) * n as f64
                            / RATE as f64;
                        (phase.sin() * 9000.0) as i16
                    })
                    .collect();
                ring.push(stamp(cue), &samples)?;
            }
            ring.push_silence(stamp(cue + length), (count - cue - length) as u32)?;
            let coverage = ring.coverage(v.start_qpc_100ns, v.end_qpc_100ns)?;
            assert_eq!(coverage.total_frames, count);
            assert_eq!(coverage.missing_frames, if dropped { length } else { 0 });
            assert_eq!(coverage.longest_missing_frames, coverage.missing_frames);
            stems.push(StemSnapshot {
                pcm: ring.snapshot(v.start_qpc_100ns, v.end_qpc_100ns)?,
                selection: route.clone(),
                channel_mask: 0,
                coverage: Coverage {
                    first_valid_qpc: Some(v.start_qpc_100ns),
                    latest_end_qpc: Some(v.end_qpc_100ns),
                    valid_packets: if dropped { 2 } else { 3 },
                    ..Coverage::default()
                },
                sample_coverage: coverage,
                unobserved_lead_100ns: 0,
                unobserved_tail_100ns: 0,
            });
        }
        Ok(AudioSnapshot::synthetic(
            v.generation,
            v.start_qpc_100ns,
            v.end_qpc_100ns,
            stems,
        ))
    }

    fn media(tool: &str, fmt: &str, input: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
        let mut c = Command::new(tool);
        c.creation_flags(0x0800_0000)
            .stdin(Stdio::null())
            .env_remove("FFREPORT")
            .args(["-v", "error", "-protocol_whitelist", "file", "-f", fmt]);
        if tool == "ffmpeg" {
            c.args(["-nostdin", "-xerror"]);
        }
        if fmt == "mov" {
            c.args(["-enable_drefs", "0"]);
        }
        let out = c.arg("-i").arg(input).args(args).output()?;
        if !out.status.success() {
            return Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ));
        }
        Ok(out.stdout)
    }

    // Target/ holds a pre-existing, specifically authorized owned-window archive, NOT a live pin.
    // Opt-in because a clean checkout lacks that private-build fixture and the host media utilities.
    #[test]
    #[ignore = "requires the fixed owned Windows V2 corpus, ffmpeg and ffprobe"]
    fn archived_v2_52_frames_and_verified_stems_or_no_publication() -> io::Result<()> {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/bound-sibling-v2-7184-569965460689.rclp");
        let identity = SelectedIdentity {
            source_pid: 18176,
            source_hwnd: 10552858,
            source_creation_filetime: 134423993665262379,
            producer_pid: 7184,
            generation: 202,
        };
        let mut parser =
            SelectedStream::open(io::BufReader::new(fs::File::open(fixture)?), identity)?;
        let err = |e| io::Error::other(format!("archived replay: {e:?}"));
        let mut replay = NativeReplay::new(202, 30 * TICKS, 64 << 20).map_err(err)?;
        loop {
            match parser.next_record()? {
                SelectedRecord::Unit(u) => replay.push(u).map_err(err)?,
                SelectedRecord::End(reason) => {
                    assert_eq!(reason, SelectedEnd::RequestedStop);
                    break;
                }
            }
        }
        parser.finish()?;
        let v = replay.snapshot(30 * TICKS).map_err(err)?;
        assert_eq!(
            (
                v.units.len(),
                v.start_qpc_100ns,
                v.end_qpc_100ns - v.start_qpc_100ns
            ),
            (52, 569965460689, 25_176_652)
        );
        let d = std::env::temp_dir().join(format!("ReplayOwnedSaveV2-{}", suffix()));
        fs::create_dir(&d)?;
        let temp = Temp(d);
        let folder = temp.0.join("clips");
        let proof = temp.0.join("proof");
        let routes = ["Game", "Chat", "Mic"].map(|label| AudioSelection {
            device: AudioDevice {
                id: format!("fixture:{label}"),
                name: label.into(),
                flow: if label == "Mic" {
                    AudioFlow::Capture
                } else {
                    AudioFlow::Render
                },
            },
            label: label.into(),
        });
        let captured = audio(&v, &routes, false)?;
        let save = |a: &AudioSnapshot, expected: &[AudioSelection]| {
            save_new(
                &v,
                AudioIntent::Selected {
                    generation: 202,
                    expected,
                    captured: a,
                },
                &folder,
                &proof,
            )
        };
        let mut changed = routes.clone();
        changed[1].device.id = "fixture:another-output".into();
        assert!(
            save(&captured, &changed)
                .unwrap_err()
                .to_string()
                .contains("route changed")
        );
        assert!(!folder.exists() && !proof.exists());
        let incomplete = audio(&v, &routes, true)?;
        assert!(
            save(&incomplete, &routes)
                .unwrap_err()
                .to_string()
                .contains("incomplete coverage")
        );
        assert!(!folder.exists() && !proof.exists());

        let saved = save(&captured, &routes)?;
        assert!(saved.independent_tracks_verified, "{:?}", saved.warnings);
        assert!(saved.warnings.is_empty(), "{:?}", saved.warnings);
        assert_eq!(fs::read_dir(&folder)?.count(), 1);
        let info = clip_inspect::inspect_clip(&saved.path)?;
        let labels: Vec<_> = info
            .audio
            .iter()
            .map(|a| (a.index, a.label.as_str(), a.codec.as_str()))
            .collect();
        assert_eq!(
            labels,
            [(1, "Game", "aac"), (2, "Chat", "aac"), (3, "Mic", "aac")]
        );
        let verified = clip_provenance::open_verified(&proof, &saved.path)?;
        // A label is not proof of role. Both explicitly selected render endpoints are Other.
        assert_eq!(
            verified.stems(),
            [
                Stem {
                    index: 1,
                    role: StemRole::Other
                },
                Stem {
                    index: 2,
                    role: StemRole::Other
                },
                Stem {
                    index: 3,
                    role: StemRole::Mic
                }
            ]
        );

        let read = |args: &[&str]| -> io::Result<String> {
            String::from_utf8(media("ffprobe", "mov", &saved.path, args)?).map_err(io::Error::other)
        };
        assert_eq!(
            read(&[
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=time_base",
                "-of",
                "csv=p=0"
            ])?
            .trim(),
            "1/10000000"
        );
        let packets = read(&[
            "-select_streams",
            "v:0",
            "-show_packets",
            "-show_entries",
            "packet=pts,dts,duration",
            "-of",
            "csv=p=0",
        ])?;
        assert_eq!(packets.lines().count(), 52);
        for (i, (line, au)) in packets.lines().zip(&v.units).enumerate() {
            let at = au.presentation_qpc_100ns - v.start_qpc_100ns;
            assert_eq!(
                line,
                format!("{at},{at},{}", au.duration_100ns),
                "video packet {i}"
            );
        }
        let raw = temp.0.join("original.h264");
        let mut f = fs::File::create_new(&raw)?;
        for au in &v.units {
            f.write_all(&au.annex_b)?;
        }
        drop(f);
        let decode = [
            "-map",
            "0:v:0",
            "-an",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "rawvideo",
            "pipe:1",
        ];
        let original = media("ffmpeg", "h264", &raw, &decode)?;
        let output = media("ffmpeg", "mov", &saved.path, &decode)?;
        const FRAME: usize = 160 * 96 * 3 / 2;
        assert_eq!((original.len(), output.len()), (52 * FRAME, 52 * FRAME));
        for (i, (a, b)) in original
            .chunks_exact(FRAME)
            .zip(output.chunks_exact(FRAME))
            .enumerate()
        {
            assert!(a == b, "changed decoded pixels in frame {i}");
        }
        Ok(())
    }
}
