//! Nondestructive clip export for a background worker. No capture, shell or devices.
//! Input must be a locally saved MP4/MKV. For audio selection the caller supplies
//! capture-time isolated stream indices for THIS immutable source. Container labels
//! are display hints only, not evidence that a track is isolated. Without provenance,
//! pass an empty trusted list: silent export works; selective audio fails closed.
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioTrack {
    pub index: u32,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct ClipInfo {
    pub duration_ms: u64,
    pub audio: Vec<AudioTrack>,
}

/// A source that will actually be audible. Omit a stem to mute it completely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StemLevel {
    pub index: u32,
    /// Explicit attenuation, in whole decibels, from -60 through 0.
    pub gain_db: i8,
}

/// Mute only this interval of a kept independent source in the flattened share copy.
/// Times are source-clip milliseconds: start inclusive, end exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StemMute {
    pub index: u32,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioMode {
    ShareMix,
    SeparateTracks,
}

#[cfg(windows)]
#[path = "clip_rewrite.rs"]
mod clip_rewrite;
#[cfg(windows)]
pub use clip_rewrite::{Rewrite, rewrite_clip};
#[cfg(windows)]
#[path = "clip_tracks.rs"]
mod clip_tracks;
#[cfg(windows)]
pub use clip_tracks::{
    Cut, FILM, Lane, MAX_JOIN, MAX_PARTS, export_cut, film, join, load_picture, play_args, save_frame,
    second_still, small_copy, song_length, waveform,
};

/// Filter text for listening to a clip in the Editor; ends in `[aout]`.
pub fn listen_graph(levels: &[StemLevel]) -> String {
    gain_graph(levels, &[])
}

fn invalid(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

// Drain the pipes while the process runs, but cap diagnostics/metadata kept in memory.
fn drain(mut pipe: impl Read, cap: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut kept = Vec::new();
    let mut large = false;
    let mut buf = [0; 8192];
    loop {
        let n = pipe.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let retain = (cap - kept.len()).min(n);
        kept.extend_from_slice(&buf[..retain]);
        large |= n > retain;
    }
    Ok((kept, large))
}

fn run(cmd: &mut Command, timeout: Duration) -> io::Result<Vec<u8>> {
    run_up_to(cmd, timeout, 256 * 1024)
}
/// The same when pictures come back, which are larger than any text.
fn run_up_to(cmd: &mut Command, timeout: Duration, cap: usize) -> io::Result<Vec<u8>> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    let out = thread::spawn(move || drain(out, cap));
    let err = thread::spawn(move || drain(err, 4096));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Ok(s),
            Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(10)),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(other.err().unwrap_or_else(|| {
                    io::Error::new(io::ErrorKind::TimedOut, "media worker timed out")
                }));
            }
        }
    };
    let (bytes, overflow) = out
        .join()
        .map_err(|_| io::Error::other("worker output unavailable"))??;
    let (error, _) = err
        .join()
        .map_err(|_| io::Error::other("worker error unavailable"))??;
    let status = status?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "media worker {status}: {}",
            String::from_utf8_lossy(&error).trim()
        )));
    }
    if overflow {
        return Err(invalid("excessive media metadata"));
    }
    Ok(bytes)
}

#[derive(Default)]
struct Stream {
    index: Option<u32>,
    kind: String,
    pix: String,
    transfer: String,
    cover: bool,
    title: String,
    handler: String,
    fps: f64,
    nominal_fps: f64,
    codec: String,
    tag: String,
    start_pts: Option<i64>,
    ticks: Option<u64>,
    frame_count: Option<u64>,
    timescale: Option<u32>,
    size: [u32; 2],
    /// Stored on its side, as phones do.
    turned: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CopyTimeline {
    timescale: u32,
    ticks: u64,
    frames: u64,
}

struct Details {
    info: ClipInfo,
    video_index: u32,
    pix: String,
    transfer: String,
    fps: f64,
    nominal_fps: f64,
    // Display start and video end, not the container/audio duration.
    video_span_ms: Option<(f64, f64)>,
    premixed: HashSet<u32>,
    copy_timeline: Option<CopyTimeline>,
    /// As it is shown.
    size: [u32; 2],
}

fn premix_label(label: &str) -> bool {
    label
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| matches!(w, "mix" | "mixed" | "premix" | "premixed" | "master"))
}

fn describe(path: &Path) -> io::Result<Details> {
    if !path.is_file() || crate::gallery::container(path).is_none()
    {
        return Err(invalid("select an existing local video"));
    }
    let bytes = run(crate::tools::command("ffprobe").args(["-v","error","-protocol_whitelist","file",
        "-format_whitelist","mov,matroska","-show_entries",
        "format=duration:format_tags=major_brand:stream=index,codec_type,codec_name,codec_tag_string,width,height,pix_fmt,color_transfer,avg_frame_rate,r_frame_rate,start_pts,duration_ts,nb_frames,time_base:stream_disposition=attached_pic:stream_tags=title,handler_name:stream_side_data=rotation",
        "-of","flat","-i"]).arg(path), Duration::from_secs(20))?;
    let mut streams = BTreeMap::<u32, Stream>::new();
    let mut duration = None;
    let mut mp4_brand = false;
    for line in String::from_utf8_lossy(&bytes).lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(value);
        if key == "format.duration" {
            duration = value.parse::<f64>().ok();
            continue;
        }
        if key == "format.tags.major_brand" {
            // Common ISO MP4 brands used by our own muxers, not QuickTime/3GP.
            mp4_brand = matches!(
                value,
                "isom" | "iso2" | "iso4" | "iso5" | "iso6" | "mp41" | "mp42" | "avc1"
            );
            continue;
        }
        let Some(key) = key.strip_prefix("streams.stream.") else {
            continue;
        };
        let Some((n, key)) = key.split_once('.') else {
            continue;
        };
        let n = n
            .parse::<u32>()
            .map_err(|_| invalid("invalid stream numbering"))?;
        if n >= 128 {
            return Err(invalid("too many media streams"));
        }
        let s = streams.entry(n).or_default();
        match key {
            "index" => s.index = value.parse().ok(),
            "codec_type" => s.kind = value.into(),
            "codec_name" => s.codec = value.into(),
            "codec_tag_string" => s.tag = value.into(),
            "start_pts" => s.start_pts = value.parse().ok(),
            "duration_ts" => s.ticks = value.parse().ok(),
            "nb_frames" => s.frame_count = value.parse().ok(),
            "time_base" => s.timescale = value.strip_prefix("1/").and_then(|v| v.parse().ok()),
            "width" => s.size[0] = value.parse().unwrap_or(0),
            "height" => s.size[1] = value.parse().unwrap_or(0),
            k if k.starts_with("side_data_list") && k.ends_with(".rotation") => {
                s.turned = value.parse::<i32>().is_ok_and(|r| r.abs() % 180 == 90);
            }
            "pix_fmt" => s.pix = value.into(),
            "color_transfer" => s.transfer = value.into(),
            "disposition.attached_pic" => s.cover = value == "1",
            "avg_frame_rate" | "r_frame_rate" => {
                let rate = value
                    .split_once('/')
                    .and_then(|(a, b)| Some(a.parse::<f64>().ok()? / b.parse::<f64>().ok()?))
                    .filter(|v| v.is_finite() && *v > 0.)
                    .unwrap_or(0.);
                if key == "avg_frame_rate" {
                    s.fps = rate;
                } else {
                    s.nominal_fps = rate;
                }
            }
            "tags.title" => s.title = value.chars().take(120).collect(),
            "tags.handler_name" => s.handler = value.chars().take(120).collect(),
            _ => (),
        }
    }
    let duration = duration
        .filter(|d| d.is_finite() && *d > 0. && *d < 1e8)
        .ok_or_else(|| invalid("missing valid media duration"))?;
    let mut video = None;
    let mut audio = Vec::new();
    let mut premixed = HashSet::new();
    for s in streams.into_values() {
        let i = s.index.ok_or_else(|| invalid("unindexed stream"))?;
        if s.kind == "video" && !s.cover {
            if video.is_some() {
                return Err(invalid("choose a single-video clip"));
            }
            let timeline = match (s.timescale, s.ticks, s.frame_count) {
                (Some(scale @ 1..=2_147_483_647), Some(ticks @ 1..), Some(frames @ 1..))
                    if mp4_brand
                        && s.codec == "h264"
                        && s.tag == "avc1"
                        && s.start_pts == Some(0)
                        && path
                            .extension()
                            .and_then(OsStr::to_str)
                            .is_some_and(|e| e.eq_ignore_ascii_case("mp4")) =>
                {
                    Some(CopyTimeline {
                        timescale: scale,
                        ticks,
                        frames,
                    })
                }
                _ => None,
            };
            let span = s
                .start_pts
                .zip(s.ticks)
                .zip(s.timescale.filter(|v| *v > 0))
                .map(|((first, ticks), scale)| {
                    let ms = 1000.0 / f64::from(scale);
                    ((first as f64) * ms, ((first as f64) + (ticks as f64)) * ms)
                });
            video = Some((
                i,
                s.pix.clone(),
                s.transfer.clone(),
                s.fps,
                s.nominal_fps,
                span,
                timeline,
                match s.size {
                    [w, h] if s.turned => [h, w],
                    size => size,
                },
            ));
        }
        if s.kind == "audio" {
            if premix_label(&s.title) || premix_label(&s.handler) {
                premixed.insert(i);
            }
            let label = if !s.title.is_empty() {
                s.title
            } else if !s.handler.is_empty() && s.handler != "SoundHandler" {
                s.handler
            } else {
                format!("Audio {}", audio.len() + 1)
            };
            audio.push(AudioTrack { index: i, label });
        }
    }
    let (video_index, pix, transfer, fps, nominal_fps, video_span_ms, copy_timeline, size) =
        video.ok_or_else(|| invalid("clip has no video"))?;
    Ok(Details {
        info: ClipInfo {
            duration_ms: (duration * 1000.0).round() as u64,
            audio,
        },
        video_index,
        pix,
        transfer,
        fps,
        nominal_fps,
        video_span_ms,
        premixed,
        copy_timeline,
        size,
    })
}

pub fn inspect(path: &Path) -> io::Result<ClipInfo> {
    Ok(describe(&path.canonicalize()?)?.info)
}

static SERIAL: AtomicU64 = AtomicU64::new(0);

struct Stage(PathBuf);
impl Stage {
    fn create(parent: &Path) -> io::Result<Self> {
        for _ in 0..64 {
            let p = parent.join(format!(
                ".clip-edit-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&p) {
                Ok(()) => return Ok(Self(p)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not reserve export staging folder",
        ))
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("candidate.mp4"));
        for i in 0..crate::clip_layers::MAX_ADDED {
            let _ = fs::remove_file(self.0.join(format!("text{i}.rgba")));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

fn publish_new(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileW(src: *const u16, dst: *const u16) -> i32;
        }
        let f = |p: &Path| {
            p.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        let (src, dst) = (f(src), f(dst));
        // Same folder/volume. Unlike fs::rename on Windows, MoveFileW refuses to replace.
        if unsafe { MoveFileW(src.as_ptr(), dst.as_ptr()) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
    #[cfg(not(windows))]
    {
        fs::hard_link(src, dst)
    }
}

fn secs(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

/// Exact-time trim (quantized by source frame rate) to a NEW file. Uses a software
/// H.264 encode at source size for 8-bit SDR replay material. Not a stream copy.
/// Empty keep = no audio, even when the source contains a default full mix.
pub fn export_copy(
    source: &Path,
    dest: &Path,
    start_ms: u64,
    end_ms: u64,
    trusted_stems: &[u32],
    keep: &[u32],
    mode: AudioMode,
) -> io::Result<()> {
    export_inner(
        source,
        dest,
        start_ms,
        end_ms,
        trusted_stems,
        keep,
        mode,
        None,
        &[],
        false,
    )
}

/// Share with exactly these audible stems. The caller must keep the verified
/// clip handle pinned throughout this call and obtain trusted_stems from it,
/// never by inspecting container labels. Empty audible means no audio stream.
/// No operation modifies the source. On whole, verified AVC MP4s with supported
/// timestamps, copy the video packets; arbitrary trims still need a video encode.
pub fn export_share_with_levels(
    source: &Path,
    dest: &Path,
    start_ms: u64,
    end_ms: u64,
    trusted_stems: &[u32],
    audible: &[StemLevel],
) -> io::Result<()> {
    export_share_with_mutes(source, dest, start_ms, end_ms, trusted_stems, audible, &[])
}

/// Like `export_share_with_levels`, with one optional muted interval per audible
/// isolated stem. Intervals must lie inside the chosen trim on the SOURCE clock,
/// not relative to the exported copy. No range/gain edit is applied to the
/// original or separate-track exports. Other stems can still contain the same sound.
pub fn export_share_with_mutes(
    source: &Path,
    dest: &Path,
    start_ms: u64,
    end_ms: u64,
    trusted_stems: &[u32],
    audible: &[StemLevel],
    mutes: &[StemMute],
) -> io::Result<()> {
    if audible.len() > 8 || audible.iter().any(|s| !(-60..=0).contains(&s.gain_db)) {
        return Err(invalid(
            "choose up to eight stems with levels from -60 to 0 dB",
        ));
    }
    if mutes.len() > audible.len()
        || mutes.iter().enumerate().any(|(i, m)| {
            m.start_ms < start_ms
                || m.start_ms >= m.end_ms
                || m.end_ms > end_ms
                || !audible.iter().any(|s| s.index == m.index)
                || mutes[..i].iter().any(|r| r.index == m.index)
        })
    {
        return Err(invalid(
            "Choose one valid range within In/Out per audible isolated stem.",
        ));
    }
    let keep: Vec<_> = audible.iter().map(|s| s.index).collect();
    export_inner(
        source,
        dest,
        start_ms,
        end_ms,
        trusted_stems,
        &keep,
        AudioMode::ShareMix,
        Some(audible),
        mutes,
        false,
    )
}

fn gain_graph(levels: &[StemLevel], mutes: &[StemMute]) -> String {
    let mut nodes: Vec<_> = levels.iter().enumerate().map(|(n, s)| {
        // amix combines available samples, not arbitrary stream-start offsets.
        // Preserve a late stem's ORIGINAL clock with silence before it starts.
        let align = "aresample=48000:first_pts=0,";
        let gate = if let Some(m) = mutes.iter().find(|m| m.index == s.index) {
            // Evaluate on each stereo sample, not once per variable-sized AAC frame.
            // Numeric indices and times only; no freeform filter text.
            format!(",aeval=exprs='if(between(round(t*48000),{},{}),0,val(ch))':c=same",
                u128::from(m.start_ms)*48, u128::from(m.end_ms)*48-1)
        } else { String::new() };
        format!(
            "[0:{}]{align}aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,volume={}dB{gate}[s{n}]",
            s.index, s.gain_db
        )
    }).collect();
    let taps: String = (0..levels.len()).map(|n| format!("[s{n}]")).collect();
    if levels.len() > 1 {
        // No fader-dependent renormalization. Treat the limiter strictly as a
        // peak guard, never auto-boost quiet clips; compensate its lookahead.
        nodes.push(format!("{taps}amix=inputs={}:normalize=0:duration=longest,alimiter=limit=0.95:level=0:latency=1[aout]", levels.len()));
    } else {
        nodes.push(format!("{taps}anull[aout]"));
    }
    nodes.join(";")
}

#[allow(clippy::too_many_arguments)]
fn export_inner(
    source: &Path,
    dest: &Path,
    start_ms: u64,
    end_ms: u64,
    trusted_stems: &[u32],
    keep: &[u32],
    mode: AudioMode,
    levels: Option<&[StemLevel]>,
    mutes: &[StemMute],
    // Trim in Place keeps the clip's own tracks as they are, its mix included.
    whole: bool,
) -> io::Result<()> {
    let name = dest
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| invalid("invalid destination filename"))?;
    if name.contains([':', '/', '\\'])
        || name.chars().any(char::is_control)
        || !dest
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("mp4"))
    {
        return Err(invalid("choose a new MP4 filename"));
    }
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let dest = parent.join(name);
    match fs::symlink_metadata(&dest) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "export never replaces an existing file",
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    let source = source.canonicalize()?;
    let meta = fs::metadata(&source)?;
    let input = describe(&source)?;
    if start_ms >= end_ms || end_ms > input.info.duration_ms {
        return Err(invalid("trim lies outside clip"));
    }
    if !matches!(input.pix.as_str(), "yuv420p" | "yuvj420p")
        || matches!(input.transfer.as_str(), "smpte2084" | "arib-std-b67")
    {
        return Err(invalid(
            "this export supports 8-bit SDR 4:2:0 only; source remains unchanged",
        ));
    }
    let tracks = &input.info.audio;
    let trusted: HashSet<_> = trusted_stems.iter().copied().collect();
    let selected: HashSet<_> = keep.iter().copied().collect();
    if trusted.len() != trusted_stems.len()
        || selected.len() != keep.len()
        || trusted.iter().any(|&i| {
            (!whole && input.premixed.contains(&i)) || !tracks.iter().any(|t| t.index == i)
        })
        || !selected.is_subset(&trusted)
    {
        return Err(invalid(
            "select distinct, known isolated audio sources only",
        ));
    }
    let stage = Stage::create(&parent)?;
    let part = stage.0.join("candidate.mp4");
    let mut cmd = crate::tools::command("ffmpeg");
    cmd.args([
        "-hide_banner",
        "-nostdin",
        "-xerror",
        "-loglevel",
        "error",
        "-n",
        "-protocol_whitelist",
        "file",
        "-format_whitelist",
        "mov,matroska",
        "-i",
    ])
    .arg(&source);
    let tolerance = if input.fps.is_finite() && input.fps >= 1.0 {
        (1000.0 / input.fps).ceil() as u64 + 24
    } else {
        64
    };
    let packet_copy = input.copy_timeline.filter(|v| {
        // end_ms == displayed full duration, not an approximate keyframe check.
        // Allow only the same bounded frame/AAC tail difference as verification.
        // The video header must still match the source timeline exactly.
        levels.is_some()
            && start_ms == 0
            && end_ms == input.info.duration_ms
            && (u128::from(v.ticks) * 1000).abs_diff(u128::from(end_ms) * u128::from(v.timescale))
                <= u128::from(v.timescale) * u128::from(tolerance.min(100))
    });
    let partial = start_ms != 0 || end_ms != input.info.duration_ms;
    // A VFR frame remains on screen until the next PTS. An output seek alone
    // drops that already-presented frame and can publish hundreds of ms of black.
    // Clock held pixels on a bounded export-only grid before applying In/Out.
    // This never interpolates motion or alters the capture/source.
    let grid: Option<u32> =
        if partial && (input.fps < 20.0 || (input.nominal_fps - input.fps).abs() > 0.001) {
            if input.fps > 120.01 {
                return Err(invalid(
                    "Variable-rate trims over 120 fps are not supported; original is unchanged",
                ));
            }
            Some(if input.fps > 60.01 {
                120
            } else if input.fps > 30.01 {
                60
            } else {
                30
            })
        } else {
            None
        };
    let frame_ms = (1000.0 / grid.map(f64::from).unwrap_or(input.fps).max(1.0)).ceil() as u64;
    if partial && end_ms - start_ms < frame_ms {
        return Err(invalid(&format!(
            "Select at least one video frame ({frame_ms} ms for this clip)."
        )));
    }
    if packet_copy.is_none() {
        cmd.args(["-ss", &secs(start_ms), "-t", &secs(end_ms - start_ms)]);
    }
    if let Some(fps) = grid {
        // Make In an exact grid point. Otherwise an off-grid edit can shift the
        // first visible sample by a full frame. Return to the ORIGINAL common
        // clock before output -ss/-t, so selected audio keeps its original offset.
        let us = start_ms * 1000;
        let first = if input.video_span_ms.is_some_and(|(t, _)| t.abs() <= 1.) {
            ":start_time=0"
        } else {
            ""
        };
        cmd.args(["-filter_threads","1","-vf", &format!(
            "settb=1/1000000,setpts=PTS-{us},fps={fps}{first}:round=up:eof_action=pass,settb=1/1000000,setpts=PTS+{us}"
        )]);
    }
    cmd.args(["-map", &format!("0:{}", input.video_index)]);
    let share_mix = mode == AudioMode::ShareMix && keep.len() > 1;
    let count = if share_mix { 1 } else { keep.len() };
    if let Some(levels) = levels.filter(|s| !s.is_empty()) {
        cmd.args([
            "-filter_complex_threads",
            "1",
            "-filter_complex",
            &gain_graph(levels, mutes),
            "-map",
            "[aout]",
        ]);
    } else if share_mix {
        let inputs: String = keep.iter().map(|i| format!("[0:{i}]")).collect();
        cmd.args([
            "-filter_complex",
            &format!(
                "{inputs}amix=inputs={}:duration=longest:normalize=1[aout]",
                keep.len()
            ),
            "-map",
            "[aout]",
        ]);
    } else if keep.is_empty() {
        cmd.arg("-an");
    } else {
        for i in keep {
            cmd.args(["-map", &format!("0:{i}")]);
        }
    }
    cmd.args(["-map_metadata", "-1", "-map_chapters", "-1"]);
    if let Some(v) = packet_copy {
        cmd.args([
            "-c:v",
            "copy",
            "-video_track_timescale",
            &v.timescale.to_string(),
        ]);
    } else {
        cmd.args([
            "-c:v",
            "libx264",
            "-threads:v",
            "2",
            "-preset",
            if whole { "fast" } else { "veryfast" },
            "-crf",
            if whole { "16" } else { "18" },
        ]);
        if levels.is_some() {
            cmd.args(["-fps_mode:v", "passthrough"]);
        }
    }
    cmd.args([
        "-c:a",
        "aac",
        // Explicit fast AAC coder avoids a reproducible stall on near-silent stems.
        "-aac_coder",
        "fast",
        "-b:a",
        "192k",
        "-movflags",
        "+faststart",
    ]);
    for (n, i) in keep.iter().take(count).enumerate() {
        let title = if share_mix || levels.is_some() {
            "Selected audio mix"
        } else {
            &tracks.iter().find(|t| t.index == *i).unwrap().label
        };
        cmd.args([
            format!("-metadata:s:a:{n}").as_str(),
            &format!("handler_name={title}"),
            &format!("-disposition:a:{n}"),
            if n == 0 { "default" } else { "0" },
        ]);
    }
    run(cmd.arg(&part), Duration::from_secs(600))?;
    let got = describe(&part)?;
    // FFprobe already collected both stream headers; compare without forcing a
    // second full-file packet scan or decoding video on the normal share path.
    if packet_copy.is_some() && got.copy_timeline != packet_copy {
        return Err(io::Error::other(
            "copied video timeline changed; original remains untouched",
        ));
    }
    if partial {
        let target = (end_ms - start_ms) as f64;
        let one_frame = frame_ms as f64 + 1.;
        if got.video_span_ms.is_none_or(|(first, end)| {
            first.abs() > if grid.is_some() { 1.5 } else { one_frame }
                || (end - target).abs() > one_frame
        }) {
            return Err(io::Error::other(
                "Trimmed picture timing did not match the selected range; no copy was published.",
            ));
        }
    }
    if got.info.audio.len() != count
        || got.info.duration_ms.abs_diff(end_ms - start_ms)
            > if partial { frame_ms + 24 } else { tolerance }
    {
        return Err(io::Error::other(
            "export failed track-count or duration check",
        ));
    }
    let meta_after = fs::metadata(&source)?;
    if meta.len() != meta_after.len() || meta.modified()? != meta_after.modified()? {
        return Err(io::Error::other("source changed during export; try again"));
    }
    publish_new(&part, &dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Opt-in: requires FFmpeg/FFprobe with lavfi, FFV1, libx264 and AAC.
    // Does not open a capture device or read library/personal files.
    #[test]
    #[ignore = "synthetic FFmpeg integration; run with --ignored"]
    fn synthetic_chat_exclusion_and_trim() -> io::Result<()> {
        struct Temp(Stage);
        impl Drop for Temp {
            fn drop(&mut self) {
                for n in [
                    "input.mkv",
                    "mix.mp4",
                    "stems.mp4",
                    "silent.mp4",
                    "existing.mp4",
                ] {
                    let _ = fs::remove_file(self.0.0.join(n));
                }
            }
        }
        let tmp = Temp(Stage::create(&std::env::temp_dir())?);
        let p = |n: &str| tmp.0.0.join(n);
        let src = p("input.mkv");
        let mut f = crate::tools::command("ffmpeg");
        f.args([
            "-nostdin",
            "-n",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x96:rate=30:duration=2",
        ]);
        for hz in [384, 846, 1518] {
            f.args([
                "-f",
                "lavfi",
                "-i",
                &format!("sine=f={hz}:sample_rate=48000:duration=2"),
            ]);
        }
        f.args([
            "-filter_complex",
            "[1:a][2:a][3:a]amix=inputs=3[full]",
            "-map",
            "0:v",
            "-map",
            "[full]",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-map",
            "3:a",
            "-metadata:s:a:0",
            "title=Full mix",
            "-metadata:s:a:1",
            "title=Game",
            "-metadata:s:a:2",
            "title=Chat",
            "-metadata:s:a:3",
            "title=Mic",
            "-c:v",
            "ffv1",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(&src);
        run(&mut f, Duration::from_secs(20))?;
        let original = fs::read(&src)?;
        let info = inspect(&src)?;
        assert_eq!(
            info.audio
                .iter()
                .map(|a| a.label.as_str())
                .collect::<Vec<_>>(),
            ["Full mix", "Game", "Chat", "Mic"]
        );
        assert_eq!(info.duration_ms, 2000);
        let trusted = [2, 3, 4];
        let mix = p("mix.mp4");
        let stems = p("stems.mp4");
        let silent = p("silent.mp4");
        for (trust, keep) in [
            (&trusted[..], &[1][..]),
            (&[1, 2, 3, 4], &[1]),
            (&[], &[2]),
            (&trusted, &[2, 2]),
            (&[2, 2], &[2]),
        ] {
            assert!(export_copy(&src, &mix, 470, 1570, trust, keep, AudioMode::ShareMix).is_err());
            assert!(!mix.exists());
        }
        export_copy(
            &src,
            &mix,
            470,
            1570,
            &trusted,
            &[2, 4],
            AudioMode::ShareMix,
        )?;
        let m = inspect(&mix)?;
        assert_eq!(m.audio.len(), 1);
        assert!(m.duration_ms.abs_diff(1100) <= 34);
        assert_signals(&src, 1, [true, true, true])?; // fixture premix really contains Chat
        assert_signals(&src, 3, [false, true, false])?;
        assert_signals(&mix, m.audio[0].index, [true, false, true])?;
        export_copy(
            &src,
            &stems,
            470,
            1570,
            &trusted,
            &[4, 2],
            AudioMode::SeparateTracks,
        )?;
        let s = inspect(&stems)?;
        assert_eq!(
            s.audio.iter().map(|a| a.label.as_str()).collect::<Vec<_>>(),
            ["Mic", "Game"]
        );
        assert_signals(&stems, s.audio[0].index, [false, false, true])?;
        assert_signals(&stems, s.audio[1].index, [true, false, false])?;
        export_copy(&src, &silent, 470, 1570, &[], &[], AudioMode::ShareMix)?;
        assert!(inspect(&silent)?.audio.is_empty());
        let existing = p("existing.mp4");
        fs::write(&existing, b"preserve")?;
        assert!(
            export_copy(
                &src,
                &existing,
                470,
                1570,
                &trusted,
                &[2],
                AudioMode::ShareMix
            )
            .is_err()
        );
        assert_eq!(fs::read(existing)?, b"preserve");
        assert_eq!(fs::read(src)?, original);
        Ok(())
    }

    #[test]
    #[ignore = "synthetic FFmpeg integration; run with --ignored"]
    fn gain_shares_preserve_h264_packets_and_timing_and_omit_chat() -> io::Result<()> {
        let temp = Stage::create(&std::env::temp_dir())?;
        let path = |n: &str| temp.0.join(n);
        let src = path("generated.mp4");
        let std_out = path("unity.mp4");
        let adjusted = path("gain.mp4");
        let silent = path("silent.mp4");
        let cut = path("cut.mp4");
        let mono = path("solo.mp4");
        struct Clean(Vec<PathBuf>);
        impl Drop for Clean {
            fn drop(&mut self) {
                for p in &self.0 {
                    let _ = fs::remove_file(p);
                }
            }
        }
        let _clean = Clean(vec![
            src.clone(),
            std_out.clone(),
            adjusted.clone(),
            silent.clone(),
            cut.clone(),
            mono.clone(),
        ]);
        let mut fixture = crate::tools::command("ffmpeg");
        fixture.args([
            "-nostdin",
            "-n",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x96:r=30:d=2",
        ]);
        for hz in [384, 846, 1518] {
            fixture.args([
                "-f",
                "lavfi",
                "-i",
                &format!("sine=f={hz}:sample_rate=48000:d=2"),
            ]);
        }
        // Intentional default mixed track, reordered frames, and irregular picture cadence.
        fixture
            .args([
                "-filter_complex_threads",
                "1",
                "-filter_complex",
                "[1:a][2:a][3:a]amix=inputs=3[m]",
                "-map",
                "0:v:0",
                "-vf",
                "select='not(eq(mod(n,6),3))'",
                "-fps_mode:v",
                "vfr",
                "-map",
                "[m]",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-map",
                "3:a",
                "-metadata:s:a:0",
                "handler_name=Full mix",
                "-c:v",
                "libx264",
                "-threads:v",
                "2",
                "-bf",
                "2",
                "-c:a",
                "aac",
                "-aac_coder",
                "fast",
                "-b:a",
                "192k",
            ])
            .arg(&src);
        run(&mut fixture, Duration::from_secs(20))?;
        let source_bytes = fs::read(&src)?;
        let original = describe(&src)?;
        let dur = original.info.duration_ms;
        assert_eq!(dur, 2000);
        assert_eq!(original.copy_timeline.unwrap().frames, 50);
        let packets = |p: &Path| {
            run(
                crate::tools::command("ffprobe")
                    .args([
                        "-v",
                        "error",
                        "-select_streams",
                        "v:0",
                        "-show_packets",
                        "-show_data_hash",
                        "sha256",
                        "-show_entries",
                        "packet=pts,dts,duration,size,data_hash",
                        "-of",
                        "compact",
                    ])
                    .arg(p),
                Duration::from_secs(20),
            )
        };
        let source_packets = packets(&src)?;
        let at = |index, gain_db| StemLevel { index, gain_db };
        let trusted = [2, 3, 4]; // literal known generation order, never read from tags
        for bad in [
            vec![at(1, 0)],
            vec![at(9, 0)],
            vec![at(3, 1)],
            vec![at(2, -61)],
            vec![at(2, -2), at(2, 0)],
        ] {
            assert!(export_share_with_levels(&src, &adjusted, 0, dur, &trusted, &bad).is_err());
            assert!(!adjusted.exists());
        }
        assert!(export_share_with_levels(&src, &adjusted, 0, dur, &[], &[at(2, 0)]).is_err());
        assert_signals(&src, 1, [true, true, true])?;
        let levels = [at(2, -12), at(4, -6)];
        for (dst, gain) in [
            (&std_out, &[at(2, 0), at(4, 0)] as &[StemLevel]),
            (&adjusted, &levels),
            (&mono, &[at(2, 0)]),
            (&silent, &[]),
        ] {
            export_share_with_levels(&src, dst, 0, dur, &trusted, gain)?;
            let received = packets(dst)?;
            if received != source_packets {
                let original_rows = String::from_utf8_lossy(&source_packets);
                let result_rows = String::from_utf8_lossy(&received);
                let first = original_rows
                    .lines()
                    .zip(result_rows.lines())
                    .find(|(a, b)| a != b);
                panic!(
                    "packet mismatch: src={:?} dst={:?}; first={first:?}",
                    original.copy_timeline,
                    describe(dst)?.copy_timeline
                );
            }
            assert_eq!(inspect(dst)?.audio.len(), usize::from(!gain.is_empty()));
        }
        assert_signals(&adjusted, 1, [true, false, true])?;
        let reference = tone_levels(&std_out, 1)?;
        let actual = tone_levels(&adjusted, 1)?;
        assert!((20. * (actual[0] / reference[0]).log10() + 12.).abs() < 0.4);
        assert!((20. * (actual[2] / reference[2]).log10() + 6.).abs() < 0.4);
        assert!(
            (20. * (tone_levels(&mono, 1)?[0] / reference[0]).log10()).abs() < 0.4,
            "muting other stem changed game gain"
        );
        assert_signals(&mono, 1, [true, false, false])?;
        // 470ms is not a keyframe; this must NOT use packet copy.
        export_share_with_levels(&src, &cut, 470, 1570, &trusted, &levels)?;
        assert!(inspect(&cut)?.duration_ms.abs_diff(1100) <= 40);
        assert_signals(&cut, 1, [true, false, true])?;
        assert!(
            export_share_with_levels(&src, &cut, 0, dur, &trusted, &levels).is_err(),
            "destination overwritten"
        );
        assert_eq!(fs::read(&src)?, source_bytes);
        Ok(())
    }

    #[test]
    #[ignore = "sparse-VFR edge cases with generated five-picture media"]
    fn sparse_vfr_trim_preserves_held_picture_and_fails_closed_on_bad_media() -> io::Result<()> {
        let temp = Stage::create(&std::env::temp_dir())?;
        let src = temp.0.join("sparse.mp4");
        let broken = temp.0.join("damaged.mp4");
        let out = temp.0.join("candidate.mp4");
        struct Clean(Vec<PathBuf>);
        impl Drop for Clean {
            fn drop(&mut self) {
                for p in &self.0 {
                    let _ = fs::remove_file(p);
                }
            }
        }
        let _clean = Clean(vec![src.clone(), broken.clone(), out.clone()]);
        let mut cmd = crate::tools::command("ffmpeg");
        cmd.args([
            "-nostdin",
            "-v",
            "error",
            "-n",
            "-f",
            "lavfi",
            "-i",
            "nullsrc=s=96x64:r=10:d=2,geq=lum='24+8*N':cb=128:cr=128",
            "-f",
            "lavfi",
            "-i",
            "sine=f=384:r=48000:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=f=846:r=48000:d=2",
            "-map",
            "0:v",
            "-vf",
            "select='eq(n,0)+eq(n,3)+eq(n,10)+eq(n,14)+eq(n,19)'",
            "-fps_mode:v",
            "vfr",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-c:v",
            "libx264",
            "-threads:v",
            "1",
            "-bf",
            "0",
            "-video_track_timescale",
            "1000000",
            "-c:a",
            "aac",
            "-aac_coder",
            "fast",
        ])
        .arg(&src);
        run(&mut cmd, Duration::from_secs(20))?;
        let src_bytes = fs::read(&src)?;
        let input = describe(&src)?;
        assert_eq!(input.info.duration_ms, 2000);
        assert!((input.fps - 2.5).abs() < 0.001);
        let keep = [StemLevel {
            index: 1,
            gain_db: -6,
        }];
        for (start, end, want_first, want_last, silent) in [
            (310, 500, 48, 48, false),
            (950, 1050, 48, 104, true),
            (1500, 2000, 136, 176, false),
            (1901, 1999, 176, 176, false),
        ] {
            export_share_with_levels(
                &src,
                &out,
                start,
                end,
                &[1, 2],
                if silent { &[] } else { &keep },
            )?;
            let result = describe(&out)?;
            let (begin, finish) = result.video_span_ms.unwrap();
            assert!(
                begin.abs() <= 1. && (finish - (end - start) as f64).abs() <= 34.,
                "actual picture span {begin}..{finish} ms for {start}..{end}"
            );
            assert_eq!(result.info.audio.len(), usize::from(!silent));
            // Decode actual coded picture, not many duplicate PTS or audio duration.
            let luma = run(
                crate::tools::command("ffmpeg")
                    .args(["-nostdin", "-v", "error", "-i"])
                    .arg(&out)
                    .args([
                        "-map",
                        "0:v",
                        "-vf",
                        "extractplanes=y,crop=2:2",
                        "-fps_mode:v",
                        "passthrough",
                        "-f",
                        "rawvideo",
                        "pipe:1",
                    ]),
                Duration::from_secs(20),
            )?;
            assert!(luma.len() >= 4 && luma.len() % 4 == 0);
            assert!(
                luma[0].abs_diff(want_first) <= 2,
                "incorrect opening held picture: got {}, wanted {want_first}",
                luma[0]
            );
            assert!(
                luma[luma.len() - 1].abs_diff(want_last) <= 2,
                "incorrect last picture"
            );
            fs::remove_file(&out)?;
        }
        for (start, end) in [(0, 1), (1999, 2000)] {
            let err = export_share_with_levels(&src, &out, start, end, &[1, 2], &keep).unwrap_err();
            assert!(err.to_string().contains("one video frame") && !out.exists());
        }
        // Make only the first media payload undecodable. Keep MP4 tables intact
        // so inspection passes but ffmpeg fails in the staging/encode phase.
        let pos = run(
            crate::tools::command("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "v:0",
                    "-show_packets",
                    "-show_entries",
                    "packet=pos",
                    "-of",
                    "csv=p=0",
                ])
                .arg(&src),
            Duration::from_secs(10),
        )?;
        let offset: usize = String::from_utf8_lossy(&pos)
            .lines()
            .next()
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut invalid = src_bytes.clone();
        invalid[offset..offset + 4].fill(0xff);
        fs::write(&broken, &invalid)?;
        assert_eq!(inspect(&broken)?.duration_ms, 2000);
        assert!(export_share_with_levels(&broken, &out, 1500, 2000, &[1, 2], &keep).is_err());
        assert!(
            !out.exists()
                && temp
                    .0
                    .read_dir()?
                    .all(|e| !e.unwrap().file_type().unwrap().is_dir())
        );
        assert_eq!(fs::read(&src)?, src_bytes);
        Ok(())
    }

    #[test]
    #[ignore = "generated VFR MP4, late stereo stem, original-clock range mutes"]
    fn share_range_mutes_only_selected_stems_at_original_times() -> io::Result<()> {
        let tmp = Stage::create(&std::env::temp_dir())?;
        let path = |name: &str| tmp.0.join(name);
        let (src, base, gated, cut) = (
            path("source.mp4"),
            path("base.mp4"),
            path("gated.mp4"),
            path("cut.mp4"),
        );
        struct Clean(Vec<PathBuf>);
        impl Drop for Clean {
            fn drop(&mut self) {
                for p in &self.0 {
                    let _ = fs::remove_file(p);
                }
            }
        }
        let _clean = Clean(vec![src.clone(), base.clone(), gated.clone(), cut.clone()]);

        run(
            crate::tools::command("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-nostdin",
                    "-n",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=160x96:r=30:d=2",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=f=400:r=48000:d=2",
                    "-itsoffset",
                    "0.400",
                    "-f",
                    "lavfi",
                    "-i",
                    "aevalsrc=0.09*sin(2*PI*800*t)|0.11*sin(2*PI*1100*t):s=48000:d=1.6",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=f=1400:r=48000:d=2",
                    "-map",
                    "0:v",
                    "-vf",
                    "select='not(eq(mod(n,6),3))'",
                    "-fps_mode:v",
                    "vfr",
                    "-map",
                    "1:a",
                    "-map",
                    "2:a",
                    "-map",
                    "3:a",
                    "-c:v",
                    "libx264",
                    "-threads:v",
                    "1",
                    "-bf",
                    "2",
                    "-c:a",
                    "aac",
                    "-aac_coder",
                    "fast",
                    "-b:a",
                    "192k",
                ])
                .arg(&src),
            Duration::from_secs(20),
        )?;
        let original = fs::read(&src)?;
        let duration = inspect(&src)?.duration_ms;
        assert!(duration.abs_diff(2000) <= 2);
        let levels = [
            StemLevel {
                index: 1,
                gain_db: 0,
            },
            StemLevel {
                index: 2,
                gain_db: -6,
            },
            StemLevel {
                index: 3,
                gain_db: -12,
            },
        ];
        let mute = |index, start_ms, end_ms| StemMute {
            index,
            start_ms,
            end_ms,
        };
        let regions = [mute(2, 711, 1297), mute(1, 1573, 1727)];
        for bad in [
            vec![mute(4, 711, 1297)],
            vec![mute(2, 711, 711)],
            vec![mute(2, 1900, 2100)],
            vec![mute(2, 1, 50), mute(2, 60, 70)],
        ] {
            assert!(
                export_share_with_mutes(&src, &gated, 0, duration, &[1, 2, 3], &levels, &bad)
                    .is_err()
            );
            assert!(!gated.exists());
        }
        // Reject muted-elsewhere, untrusted, and misbased ranges rather than
        // performing a silent no-op that could expose the wrong sound.
        assert!(
            export_share_with_mutes(
                &src,
                &gated,
                0,
                duration,
                &[1, 2, 3],
                &levels[..1],
                &regions[..1]
            )
            .is_err()
        );
        assert!(
            export_share_with_mutes(&src, &gated, 0, duration, &[1, 3], &levels, &regions).is_err()
        );
        assert!(
            export_share_with_mutes(&src, &gated, 800, 1750, &[1, 2, 3], &levels, &regions)
                .is_err()
        );
        assert!(!gated.exists());
        export_share_with_levels(&src, &base, 0, duration, &[1, 2, 3], &levels)?;
        export_share_with_mutes(&src, &gated, 0, duration, &[1, 2, 3], &levels, &regions)?;
        export_share_with_mutes(&src, &cut, 300, 1750, &[1, 2, 3], &levels, &regions)?;
        let packets = |p: &Path| {
            run(
                crate::tools::command("ffprobe")
                    .args([
                        "-v",
                        "error",
                        "-select_streams",
                        "v:0",
                        "-show_packets",
                        "-show_data_hash",
                        "sha256",
                        "-show_entries",
                        "packet=pts,dts,duration,size,data_hash",
                        "-of",
                        "compact",
                    ])
                    .arg(p),
                Duration::from_secs(10),
            )
        };
        let before = packets(&src)?;
        assert_eq!(String::from_utf8_lossy(&before).lines().count(), 50);
        assert_eq!(before, packets(&gated)?);
        let decode = |p: &Path| {
            run(
                crate::tools::command("ffmpeg")
                    .args(["-nostdin", "-v", "error", "-xerror", "-i"])
                    .arg(p)
                    .args([
                        "-map", "0:a:0", "-ar", "12000", "-ac", "2", "-f", "s16le", "pipe:1",
                    ]),
                Duration::from_secs(10),
            )
        };
        let (plain, full, trim) = (decode(&base)?, decode(&gated)?, decode(&cut)?);
        // Whole 10ms cycles at 12kHz; probe actual decoded stereo, not just filter args.
        let tone = |pcm: &[u8], start_ms: usize, length_ms: usize, ch: usize, hz: f64| {
            let (mut x, mut y) = (0., 0.);
            let n = length_ms * 12;
            for i in 0..n {
                let j = 4 * (start_ms * 12 + i) + 2 * ch;
                let v = i16::from_le_bytes([pcm[j], pcm[j + 1]]) as f64 / 32768.;
                let w = std::f64::consts::TAU * hz * i as f64 / 12000.;
                x += v * w.cos();
                y += v * w.sin();
            }
            2. * x.hypot(y) / n as f64
        };
        for (ch, hz) in [(0, 800.), (1, 1100.)] {
            assert!(
                tone(&plain, 60, 100, ch, hz) < 0.0001,
                "late source was shifted to zero"
            );
            assert!(
                tone(&plain, 530, 70, ch, hz) > 0.02,
                "expected present stereo stem"
            );
        }
        for (file, origin) in [(&full, 0), (&trim, 300)] {
            for (t, w, chat, game) in [
                (550, 70, true, true),
                (670, 20, true, true),
                (740, 30, false, true),
                (900, 100, false, true),
                (1240, 30, false, true),
                (1320, 30, true, true),
                (1510, 30, true, true),
                (1610, 70, true, false),
            ] {
                for (ch, hz, on) in [
                    (0, 400., game),
                    (0, 800., chat),
                    (1, 1100., chat),
                    (1, 1400., true),
                ] {
                    let wanted = tone(&plain, t, w, ch, hz);
                    let actual = tone(file, t - origin, w, ch, hz);
                    assert!(
                        wanted > 0.012
                            && if on {
                                (20. * (actual / wanted).log10()).abs() < 1.0
                            } else {
                                actual < wanted / 120.
                            },
                        "at {t}ms channel {ch} {hz}Hz: {actual} vs reference {wanted}, wanted on={on}"
                    );
                }
            }
        }
        assert_eq!(inspect(&gated)?.audio.len(), 1);
        assert!(inspect(&cut)?.duration_ms.abs_diff(1450) <= 34);
        assert!(
            export_share_with_mutes(&src, &src, 0, duration, &[1, 2, 3], &levels, &regions)
                .is_err()
        );
        assert_eq!(fs::read(&src)?, original);
        Ok(())
    }

    #[test]
    #[ignore = "precision check against generated two-channel constant PCM"]
    fn pcm_mute_boundaries_are_sample_exact_on_both_channels() -> io::Result<()> {
        let graph = gain_graph(
            &[StemLevel {
                index: 0,
                gain_db: 0,
            }],
            &[StemMute {
                index: 0,
                start_ms: 17,
                end_ms: 51,
            }],
        );
        let pcm = run(
            crate::tools::command("ffmpeg").args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "aevalsrc=0.25|-0.375:s=48000:d=0.08",
                "-filter_complex_threads",
                "1",
                "-filter_complex",
                &graph,
                "-map",
                "[aout]",
                "-f",
                "f32le",
                "pipe:1",
            ]),
            Duration::from_secs(10),
        )?;
        assert_eq!(pcm.len(), 80 * 48 * 2 * 4);
        for (sample, bytes) in pcm.chunks_exact(8).enumerate() {
            let wanted = if (17 * 48..51 * 48).contains(&sample) {
                [0., 0.]
            } else {
                [0.25, -0.375]
            };
            for (channel, v) in bytes.chunks_exact(4).enumerate() {
                assert_eq!(
                    f32::from_le_bytes(v.try_into().unwrap()),
                    wanted[channel],
                    "sample {sample} channel {channel}"
                );
            }
        }
        Ok(())
    }

    fn tone_levels(path: &Path, stream: u32) -> io::Result<[f64; 3]> {
        let bytes = run(
            crate::tools::command("ffmpeg")
                .args(["-nostdin", "-v", "error", "-xerror", "-i"])
                .arg(path)
                .args([
                    "-ss",
                    "0.25",
                    "-t",
                    "0.5",
                    "-map",
                    &format!("0:{stream}"),
                    "-ar",
                    "12000",
                    "-ac",
                    "1",
                    "-f",
                    "s16le",
                    "pipe:1",
                ]),
            Duration::from_secs(20),
        )?;
        assert_eq!(bytes.len(), 12000);
        let mut levels = [0.0f64; 3];
        for (i, f) in [384., 846., 1518.].iter().enumerate() {
            let (mut c, mut s) = (0., 0.);
            for (n, v) in bytes.chunks_exact(2).enumerate() {
                let a = std::f64::consts::TAU * f * n as f64 / 12000.;
                let y = i16::from_le_bytes([v[0], v[1]]) as f64;
                c += y * a.cos();
                s += y * a.sin();
            }
            levels[i] = 2. * c.hypot(s) / 6000. / 32768.;
        }
        Ok(levels)
    }

    fn assert_signals(path: &Path, stream: u32, present: [bool; 3]) -> io::Result<()> {
        let levels = tone_levels(path, stream)?;
        let min = levels
            .iter()
            .zip(present)
            .filter(|(_, on)| *on)
            .map(|(x, _)| *x)
            .fold(f64::INFINITY, f64::min);
        assert!(min > 0.015, "expected audible selected tones: {levels:?}");
        for (x, on) in levels.iter().zip(present) {
            assert!(
                on || *x < min / 100.,
                "excluded tone not suppressed by 40 dB: {levels:?}"
            );
        }
        Ok(())
    }
}
