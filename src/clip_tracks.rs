//! Edits where the picture and every sound track have their own kept parts.
//! Parts cut from the picture are gone from the result; parts cut from a sound
//! track are silent. Exports use a software H.264 encode, like every other trim.
use super::*;
use crate::{
    clip_provenance::{self, Stem},
    clip_style::{Frame, Look, Tone},
};
use std::{ffi::OsString, sync::atomic::AtomicBool};

/// Each part is one more open copy of the clip while exporting.
pub const MAX_PARTS: usize = 20;
const SILENT: &str = "aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo";

#[derive(Clone, Debug, PartialEq)]
pub struct Lane {
    /// Absolute stream index in the clip.
    pub stream: u32,
    /// Audible parts in clip milliseconds, in order and not overlapping.
    pub keep: Vec<[u64; 2]>,
    /// 1.0 leaves the track as it is; up to 2.0.
    pub gain: f32,
}
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Cut {
    pub video: Vec<[u64; 2]>,
    /// Percent for each part of the picture; 200 is twice as fast. Empty is all 100.
    pub speed: Vec<u16>,
    pub lanes: Vec<Lane>,
    /// Keep every track on its own after the mix, so it can be edited again.
    pub separate: bool,
    pub frame: Frame,
    pub look: Look,
    /// 0.0 to 1.0
    pub strength: f32,
    pub max_bytes: Option<u64>,
}
impl Cut {
    pub fn length_ms(&self) -> u64 {
        (0..self.video.len()).map(|i| self.part_ms(i)).sum()
    }
    fn pace(&self, i: usize) -> u64 {
        u64::from(self.speed.get(i).copied().unwrap_or(100).max(1))
    }
    /// How long one part lasts in the result.
    fn part_ms(&self, i: usize) -> u64 {
        let [a, b] = self.video[i];
        b.saturating_sub(a) * 100 / self.pace(i)
    }
    pub fn validate(&self, duration_ms: u64) -> io::Result<()> {
        let ordered = |parts: &[[u64; 2]]| {
            parts.iter().all(|[a, b]| a < b && *b <= duration_ms)
                && parts.windows(2).all(|w| w[0][1] <= w[1][0])
        };
        if self.video.is_empty() || !ordered(&self.video) {
            return Err(invalid(
                "The video needs at least one part inside the clip.",
            ));
        }
        if self.video.len() > MAX_PARTS {
            return Err(invalid("A clip can be cut into up to 20 parts at once."));
        }
        if !(self.speed.is_empty() || self.speed.len() == self.video.len())
            || self.speed.iter().any(|s| !(25..=400).contains(s))
            || !self.frame.valid()
            || !(0.0..=1.0).contains(&self.strength)
        {
            return Err(invalid("The speed, shape or look could not be used."));
        }
        if self.lanes.len() > 16
            || self.lanes.iter().enumerate().any(|(i, l)| {
                !ordered(&l.keep)
                    || !(0.0..=2.0).contains(&l.gain)
                    || self.lanes[..i].iter().any(|o| o.stream == l.stream)
            })
        {
            return Err(invalid("The sound tracks could not be used."));
        }
        Ok(())
    }
    /// The same edit from one moment of the result onwards.
    pub fn from(&self, at_ms: u64) -> Cut {
        let mut cut = self.clone();
        let mut skip = at_ms;
        (cut.video, cut.speed) = (vec![], vec![]);
        for (i, [a, b]) in self.video.iter().copied().enumerate() {
            let len = self.part_ms(i);
            let drop = skip.min(len);
            skip -= drop;
            let a = if drop == len {
                b
            } else {
                a + drop * self.pace(i) / 100
            };
            if a < b {
                cut.video.push([a, b]);
                cut.speed.push(self.pace(i) as u16);
            }
        }
        cut
    }
}

/// Opens the clip once per kept part of the picture.
fn inputs(cmd: &mut Command, clip: &Path, cut: &Cut) {
    for [a, b] in &cut.video {
        cmd.args(["-ss", &secs(*a), "-t", &secs(b - a), "-i"])
            .arg(clip);
    }
}
/// One audible track over all parts, named `[t0]`, `[t1]` and so on.
fn lane_graph(cut: &Cut) -> Vec<String> {
    let mut out = vec![];
    for (k, l) in cut.lanes.iter().enumerate() {
        for (i, [a, b]) in cut.video.iter().enumerate() {
            let inside: Vec<_> = l
                .keep
                .iter()
                .map(|[x, y]| [(*x).max(*a), (*y).min(*b)])
                .filter(|[x, y]| x < y)
                .collect();
            let gate = if inside[..] == [[*a, *b]] {
                String::new()
            } else if inside.is_empty() {
                ",volume=0".into()
            } else {
                // Exact to the sample; numbers only, never free text.
                let on: Vec<_> = inside
                    .iter()
                    .map(|[x, y]| {
                        format!(
                            "between(round(t*48000),{},{})",
                            (x - a) * 48,
                            (y - a) * 48 - 1
                        )
                    })
                    .collect();
                format!(",aeval=exprs='val(ch)*min(1,{})':c=same", on.join("+"))
            };
            out.push(format!(
                "[{i}:{}]aresample=48000:first_pts=0,{SILENT},volume={:.4}{gate}{},apad,atrim=end={}[t{k}p{i}]",
                l.stream,
                l.gain,
                tempo(cut.pace(i)),
                secs(cut.part_ms(i))
            ));
        }
        let parts: String = (0..cut.video.len())
            .map(|i| format!("[t{k}p{i}]"))
            .collect();
        out.push(match cut.video.len() {
            1 => format!("{parts}anull[t{k}]"),
            n => format!("{parts}concat=n={n}:v=0:a=1[t{k}]"),
        });
    }
    out
}
/// Faster or slower without changing how high voices sound.
fn tempo(pace: u64) -> String {
    match pace {
        100 => String::new(),
        p if p < 50 => format!(",atempo=0.5,atempo={:.4}", p as f64 / 50.0),
        p => format!(",atempo={:.4}", p as f64 / 100.0),
    }
}
fn mix_graph(names: &[String]) -> String {
    const GUARD: &str = "alimiter=limit=0.95:level=0:latency=1[mix]";
    let taps: String = names.iter().map(|n| format!("[{n}]")).collect();
    match names.len() {
        1 => format!("{taps}{GUARD}"),
        n => format!("{taps}amix=inputs={n}:normalize=0:duration=longest,{GUARD}"),
    }
}
/// Starting between two pictures would make some of them land in the same slot, so
/// each part first moves, by less than one picture, onto the grid.
fn video_graph(cut: &Cut, stream: &str, fps: &str, after: &str) -> Vec<String> {
    let mut out: Vec<_> = cut
        .video
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let pace = match cut.pace(i) {
                100 => String::new(),
                p => format!("*100/{p}"),
            };
            format!(
                "[{i}:{stream}]setpts='(PTS-mod(STARTPTS*TB,1/{fps})/TB){pace}',fps={fps}:start_time=0,tpad=stop_mode=clone:stop_duration=1,trim=end={},setsar=1,format=yuv420p[v{i}]",
                secs(cut.part_ms(i))
            )
        })
        .collect();
    let parts: String = (0..cut.video.len()).map(|i| format!("[v{i}]")).collect();
    out.push(match cut.video.len() {
        1 => format!("{parts}null{after}[vout]"),
        n => format!("{parts}concat=n={n}:v=1:a=0{after}[vout]"),
    });
    out
}

/// Arguments that play an edit as raw pictures (`Some(size)`) or as 48 kHz stereo.
pub fn play_args(clip: &Path, cut: &Cut, picture: Option<(usize, usize, u64)>) -> Vec<OsString> {
    let mut cmd = crate::tools::command("ffmpeg");
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-protocol_whitelist",
        "file,pipe",
    ]);
    if picture.is_some() {
        cmd.args(["-threads", "2"]);
    }
    inputs(&mut cmd, clip, cut);
    if let Some((w, h, fps)) = picture {
        // The shape is drawn by the window itself, so it can be moved while playing.
        let look = Tone::new(cut.look, cut.strength).map_or(String::new(), |t| t.graph());
        let fit = format!(
            ",scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,format=rgba{look}"
        );
        let graph = video_graph(cut, "v:0", &fps.to_string(), &fit).join(";");
        cmd.args(["-filter_complex", &graph, "-map", "[vout]", "-an"]);
        cmd.args(["-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"]);
    } else {
        let mut graph = lane_graph(cut);
        let names: Vec<_> = (0..cut.lanes.len()).map(|k| format!("t{k}")).collect();
        graph.push(mix_graph(&names));
        cmd.args(["-filter_complex", &graph.join(";"), "-map", "[mix]"]);
        cmd.args(["-ac", "2", "-ar", "48000", "-f", "s16le", "pipe:1"]);
    }
    cmd.get_args().map(OsString::from).collect()
}

/// Loudest moments of one track, 0..=255, evenly spread over the clip.
pub fn waveform(
    clip: &Path,
    stream: u32,
    duration_ms: u64,
    stop: &AtomicBool,
) -> io::Result<Vec<u8>> {
    const RATE: u64 = 8000;
    let points = (duration_ms / 20).clamp(200, 6000);
    let per = (duration_ms * RATE / 1000 / points).max(1);
    let mut cmd = crate::tools::command("ffmpeg");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_4000); // no console, below normal priority
    }
    let mut child = cmd
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
        ])
        .arg("-i")
        .arg(clip)
        .args(["-map", &format!("0:{stream}"), "-vn", "-ac", "1"])
        .args(["-ar", &RATE.to_string(), "-f", "s16le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut pipe = child.stdout.take().unwrap();
    let mut out = vec![0u8; points as usize];
    let (mut buf, mut n, mut odd) = ([0u8; 16384], 0u64, None::<u8>);
    let result = loop {
        if stop.load(Ordering::Acquire) {
            break Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        let got = match pipe.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => n,
            Err(e) => break Err(e),
        };
        let mut bytes = odd.take().into_iter().chain(buf[..got].iter().copied());
        while let Some(lo) = bytes.next() {
            let Some(hi) = bytes.next() else {
                odd = Some(lo);
                break;
            };
            let v = (i16::from_le_bytes([lo, hi]).unsigned_abs() >> 7).min(255) as u8;
            let at = ((n / per) as usize).min(out.len() - 1);
            out[at] = out[at].max(v);
            n += 1;
        }
    };
    if result.is_err() {
        let _ = child.kill();
    }
    let ended = child.wait()?;
    result?;
    if !ended.success() || n == 0 {
        return Err(io::Error::other("no sound could be read"));
    }
    Ok(out)
}

pub const FILM: (usize, usize, usize) = (16, 128, 72);
/// A row of `FILM.0` small pictures for the Editor, RGBA, from the nearest key frames.
/// `show` gets the row each time a few more are in it, and says whether to go on.
pub fn film(clip: &Path, duration_ms: u64, mut show: impl FnMut(&[u8]) -> bool) -> io::Result<()> {
    let (n, w, h) = FILM;
    let mut row = vec![0; n * w * h * 4];
    // Seeking to each place reads far less than decoding the whole clip.
    let places: Vec<usize> = (0..n).collect();
    for few in places.chunks(4) {
        let got: Vec<_> = std::thread::scope(|s| {
            let work: Vec<_> = few
                .iter()
                .map(|i| s.spawn(|| film_picture(clip, duration_ms, *i as u64)))
                .collect();
            work.into_iter().map(|t| t.join()).collect()
        });
        for (i, one) in few.iter().zip(got) {
            let one = one.map_err(|_| io::Error::other("no picture"))??;
            for (y, line) in one.chunks_exact(w * 4).enumerate() {
                let at = (y * n + i) * w * 4;
                row[at..at + w * 4].copy_from_slice(line);
            }
        }
        if !show(&row) {
            break;
        }
    }
    Ok(())
}
fn film_picture(clip: &Path, duration_ms: u64, i: u64) -> io::Result<Vec<u8>> {
    let (n, w, h) = FILM;
    let at = duration_ms * (2 * i + 1) / (2 * n as u64);
    let mut cmd = crate::tools::command("ffmpeg");
    cmd.args(["-nostdin", "-v", "error", "-threads", "1"])
        .args(["-protocol_whitelist", "file,pipe", "-noaccurate_seek"])
        .args(["-ss", &secs(at), "-i"])
        .arg(clip)
        .args(["-an", "-frames:v", "1", "-vf"])
        .arg(format!(
            "scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}"
        ))
        .args(["-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"]);
    let one = run(&mut cmd, Duration::from_secs(10))?;
    match one.len() == w * h * 4 {
        true => Ok(one),
        false => Err(io::Error::other("no picture")),
    }
}
/// The full-size picture at one moment, as a new PNG.
pub fn save_frame(clip: &Path, at_ms: u64, dest: &Path) -> io::Result<()> {
    // The very end lies after the last picture; step back to it.
    for back in [0, 100, 500] {
        let mut cmd = crate::tools::command("ffmpeg");
        cmd.args(["-nostdin", "-v", "error", "-n"])
            .args(["-protocol_whitelist", "file"])
            .args(["-ss", &secs(at_ms.saturating_sub(back)), "-i"])
            .arg(clip)
            .args(["-an", "-frames:v", "1", "-update", "1"])
            .arg(dest);
        run(&mut cmd, Duration::from_secs(20))?;
        if dest.is_file() {
            return Ok(());
        }
    }
    Err(io::Error::other("no picture there"))
}

/// Picture height and bitrate in kbit/s that fit a size, or the longest that would.
fn fit_size(cut: &Cut, max: u64, height: u64) -> io::Result<(u64, u64)> {
    let tracks = audio_count(cut) as u64;
    let secs = cut.length_ms().max(1) as f64 / 1000.0;
    let all = max as f64 * 8.0 * 0.95 / 1000.0;
    let video = all / secs - 128.0 * tracks as f64;
    if video < 300.0 {
        let most = (all / (300.0 + 128.0 * tracks as f64)) as u64;
        return Err(invalid(&format!(
            "That is too long for {} MB. Up to {most} s fits.",
            max / 1_000_000
        )));
    }
    let tall = match video {
        v if v >= 5000.0 => 1080,
        v if v >= 1600.0 => 720,
        _ => 480,
    };
    Ok((tall.min(height), (video as u64).min(40_000)))
}
fn audio_count(cut: &Cut) -> usize {
    match cut.lanes.len() {
        0 => 0,
        n if cut.separate && n > 1 => n + 1,
        _ => 1,
    }
}

/// Writes the edit to `part` and returns which output tracks are single sources.
pub(super) fn render(
    source: &Path,
    part: &Path,
    input: &Details,
    stems: &[Stem],
    cut: &Cut,
) -> io::Result<Vec<Stem>> {
    cut.validate(input.info.duration_ms)?;
    usable(input)?;
    let tracks = &input.info.audio;
    if let Some(l) = cut
        .lanes
        .iter()
        .find(|l| !tracks.iter().any(|t| t.index == l.stream))
    {
        return Err(invalid(&format!("Track {} is not in this clip.", l.stream)));
    }
    let fps = rate(input);
    let frame_ms = 1000.0 / fps.parse::<f64>().unwrap_or(30.0);
    let mut squeeze = 1.0;
    for attempt in 0..3 {
        let size = match cut.max_bytes {
            None => None,
            Some(max) => Some(fit_size(cut, (max as f64 * squeeze) as u64, 1080)?),
        };
        let mut after = String::new();
        if let Some(t) = Tone::new(cut.look, cut.strength) {
            after += &format!(
                ",format=gbrp{},scale=out_color_matrix=bt709:out_range=tv,format=yuv420p",
                t.graph()
            );
        }
        after += &cut.frame.graph(input.size);
        if let Some((short, _)) = size {
            // The short side, so an upright video keeps its sharpness too.
            after += &format!(
                ",scale='if(lt(iw,ih),trunc(min(iw,{short})/2)*2,-2)':'if(lt(iw,ih),-2,trunc(min(ih,{short})/2)*2)'"
            );
        }
        let mut graph = video_graph(cut, &input.video_index.to_string(), &fps, &after);
        graph.extend(lane_graph(cut));
        let several = audio_count(cut) > 1;
        let names: Vec<_> = (0..cut.lanes.len())
            .map(|k| match several {
                true => {
                    graph.push(format!("[t{k}]asplit=2[m{k}][s{k}]"));
                    format!("m{k}")
                }
                false => format!("t{k}"),
            })
            .collect();
        if !names.is_empty() {
            graph.push(mix_graph(&names));
        }
        let mut cmd = crate::tools::command("ffmpeg");
        cmd.args([
            "-hide_banner",
            "-nostdin",
            "-xerror",
            "-loglevel",
            "error",
            "-y",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            "mov,matroska",
        ]);
        inputs(&mut cmd, source, cut);
        cmd.args(["-filter_complex", &graph.join(";"), "-map", "[vout]"]);
        if !names.is_empty() {
            cmd.args(["-map", "[mix]"]);
        }
        if several {
            for k in 0..cut.lanes.len() {
                cmd.args(["-map", &format!("[s{k}]")]);
            }
        }
        cmd.args(["-map_metadata", "-1", "-map_chapters", "-1"]);
        cmd.args(["-c:v", "libx264", "-threads:v", "4", "-pix_fmt", "yuv420p"]);
        if Tone::new(cut.look, cut.strength).is_some() {
            cmd.args(["-colorspace", "bt709", "-color_range", "tv"]);
        }
        match size {
            None => cmd.args(["-preset", "veryfast", "-crf", "17"]),
            Some((_, kbps)) => cmd.args([
                "-preset",
                "medium",
                "-b:v",
                &format!("{kbps}k"),
                "-maxrate",
                &format!("{}k", kbps * 3 / 2),
                "-bufsize",
                &format!("{}k", kbps * 2),
            ]),
        };
        cmd.args(["-c:a", "aac", "-aac_coder", "fast", "-b:a"]);
        cmd.args([if size.is_some() { "128k" } else { "192k" }]);
        cmd.args(["-movflags", "+faststart"]);
        for n in 0..audio_count(cut) {
            let title = match (several, cut.lanes.len()) {
                (true, _) if n == 0 => "Stereo mix",
                (true, _) => label(tracks, cut.lanes[n - 1].stream),
                (_, 1) => label(tracks, cut.lanes[0].stream),
                _ => "Stereo mix",
            };
            cmd.args([
                format!("-metadata:s:a:{n}").as_str(),
                &format!("handler_name={title}"),
                &format!("-disposition:a:{n}"),
                if n == 0 { "default" } else { "0" },
            ]);
        }
        run(cmd.arg(part), patience(cut.length_ms()))?;
        let bytes = fs::metadata(part)?.len();
        match cut.max_bytes {
            Some(max) if bytes > max => {
                if attempt == 2 {
                    return Err(io::Error::other(
                        "The clip did not fit that size. Nothing was saved.",
                    ));
                }
                squeeze *= (max as f64 / bytes as f64) * 0.95;
            }
            _ => break,
        }
    }
    let got = describe(part)?;
    let slack = frame_ms * cut.video.len() as f64 + 60.0;
    if got.info.audio.len() != audio_count(cut)
        || (got.info.duration_ms as f64 - cut.length_ms() as f64).abs() > slack
    {
        return Err(io::Error::other(
            "The new file did not match the edit. Nothing was saved.",
        ));
    }
    if audio_count(cut) < 2 {
        return Ok(vec![]);
    }
    let role = |k: usize| stems.iter().find(|s| s.index == cut.lanes[k].stream);
    let kept: Vec<_> = (0..cut.lanes.len())
        .filter_map(|k| {
            Some(Stem {
                index: got.info.audio.get(k + 1)?.index,
                role: role(k)?.role,
            })
        })
        .collect();
    Ok(if kept.len() == cut.lanes.len() {
        kept
    } else {
        vec![]
    })
}
/// Generous, so that a half-hour recording on a slow computer still gets done.
fn patience(length_ms: u64) -> Duration {
    Duration::from_secs(1800.max(length_ms / 1000 * 6))
}
fn usable(input: &Details) -> io::Result<()> {
    const KNOWN: [&str; 8] = [
        "yuv420p",
        "yuvj420p",
        "nv12",
        "yuv422p",
        "yuvj422p",
        "yuv444p",
        "yuvj444p",
        "yuv420p10le",
    ];
    if !KNOWN.contains(&input.pix.as_str())
        || matches!(input.transfer.as_str(), "smpte2084" | "arib-std-b67")
    {
        return Err(invalid(
            "HDR video can not be edited yet. The clip is unchanged.",
        ));
    }
    Ok(())
}
/// Pictures a second of the result.
fn rate(input: &Details) -> String {
    let steady =
        input.fps >= 20.0 && input.fps <= 120.01 && (input.nominal_fps - input.fps).abs() <= 0.001;
    match input.fps {
        f if steady => format!("{f:.6}"),
        f if f > 60.01 => "120".into(),
        f if f > 30.01 => "60".into(),
        _ => "30".into(),
    }
}
fn label(tracks: &[AudioTrack], stream: u32) -> &str {
    let t = tracks.iter().find(|t| t.index == stream);
    t.map_or("Sound", |t| &t.label)
}

/// The same edit saved twice gives the same file, whose record already exists.
pub(super) fn record(store: &Path, clip: &Path, stems: &[Stem]) -> io::Result<()> {
    match clip_provenance::write_new(store, clip, stems) {
        Ok(_) => Ok(()),
        Err(e) => match clip_provenance::read_verified(store, clip) {
            Ok(known) if known == stems => Ok(()),
            _ => Err(e),
        },
    }
}

/// Folder and full name of a file that does not exist yet.
fn new_file(dest: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let parent = dest
        .parent()
        .ok_or_else(|| invalid("clip folder missing"))?
        .canonicalize()?;
    let name = dest
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|n| n.to_lowercase().ends_with(".mp4") && !n.contains([':', '/', '\\']))
        .ok_or_else(|| invalid("choose a new MP4 filename"))?;
    let dest = parent.join(name);
    if fs::symlink_metadata(&dest).is_ok() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    Ok((parent, dest))
}
/// Nobody can change or replace the clip while this is open.
fn hold(source: &Path) -> io::Result<fs::File> {
    let mut pin = fs::OpenOptions::new();
    pin.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut pin, 1);
    pin.open(source)
}
/// The whole clip with its first sound track, the mix, as a file under `max` bytes.
pub fn small_copy(source: &Path, dest: &Path, max: u64) -> io::Result<()> {
    let info = describe(&source.canonicalize()?)?.info;
    let all = [0, info.duration_ms];
    let mix = info.audio.first().map(|a| Lane {
        stream: a.index,
        keep: vec![all],
        gain: 1.0,
    });
    let cut = Cut {
        video: vec![all],
        lanes: mix.into_iter().collect(),
        max_bytes: Some(max),
        ..Default::default()
    };
    // One track has no separate sounds to remember, so nothing goes in the store.
    export_cut(source, dest, Path::new(""), &cut)
}
pub const MAX_JOIN: usize = 8;
/// Puts clips one after another in a new clip. They are only read. Each one is fitted
/// into the shape of the first; its first sound track, the mix, comes along.
pub fn join(sources: &[PathBuf], dest: &Path) -> io::Result<()> {
    if !(2..=MAX_JOIN).contains(&sources.len()) {
        return Err(invalid("Choose 2 to 8 clips to join."));
    }
    let (parent, dest) = new_file(dest)?;
    let (mut pins, mut all) = (vec![], vec![]);
    for s in sources {
        let s = s.canonicalize()?;
        pins.push(hold(&s)?);
        let d = describe(&s)?;
        usable(&d)?;
        all.push((s, d));
    }
    let [w, h] = Frame::default().canvas(all[0].1.size);
    let speed = |d: &Details| rate(d).parse::<f64>().unwrap_or(30.0);
    let fps = all.iter().map(|(_, d)| speed(d)).fold(0.0, f64::max);
    let sound = all.iter().any(|(_, d)| !d.info.audio.is_empty());
    let mut cmd = crate::tools::command("ffmpeg");
    cmd.args(["-hide_banner", "-nostdin", "-xerror", "-loglevel", "error"]);
    cmd.args(["-y", "-protocol_whitelist", "file"]);
    cmd.args(["-format_whitelist", "mov,matroska"]);
    let (mut graph, mut taps, mut total) = (vec![], String::new(), 0);
    for (i, (path, d)) in all.iter().enumerate() {
        cmd.arg("-i").arg(path);
        let len = d.info.duration_ms;
        total += len;
        let end = secs(len);
        graph.push(format!(
            "[{i}:{}]fps={fps:.6}:start_time=0,scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1,format=yuv420p,tpad=stop_mode=clone:stop_duration=5,trim=end={end}[v{i}]",
            d.video_index
        ));
        taps += &format!("[v{i}]");
        if sound {
            graph.push(match d.info.audio.first() {
                Some(a) => format!(
                    "[{i}:{}]aresample=48000:first_pts=0,{SILENT},apad,atrim=end={end}[a{i}]",
                    a.index
                ),
                None => format!("anullsrc=r=48000:cl=stereo,{SILENT},atrim=end={end}[a{i}]"),
            });
            taps += &format!("[a{i}]");
        }
    }
    let n = all.len();
    graph.push(match sound {
        true => format!("{taps}concat=n={n}:v=1:a=1[v][a]"),
        false => format!("{taps}concat=n={n}:v=1:a=0[v]"),
    });
    cmd.args(["-filter_complex", &graph.join(";"), "-map", "[v]"]);
    if sound {
        cmd.args(["-map", "[a]", "-c:a", "aac", "-b:a", "192k"]);
        cmd.args(["-metadata:s:a:0", "handler_name=Stereo mix"]);
    }
    cmd.args(["-map_metadata", "-1", "-map_chapters", "-1"]);
    cmd.args(["-c:v", "libx264", "-threads:v", "4", "-pix_fmt", "yuv420p"]);
    cmd.args(["-preset", "veryfast", "-crf", "17"]);
    cmd.args(["-movflags", "+faststart"]);
    let stage = Stage::create(&parent)?;
    let part = stage.0.join("candidate.mp4");
    run(cmd.arg(&part), patience(total))?;
    let got = describe(&part)?;
    if got.info.audio.len() != usize::from(sound)
        || got.info.duration_ms.abs_diff(total) > 100 * n as u64
    {
        return Err(io::Error::other(
            "The joined clip did not match. Nothing was saved.",
        ));
    }
    fs::OpenOptions::new().write(true).open(&part)?.sync_all()?;
    publish_new(&part, &dest)
}

/// Saves the edit as a new clip. The source is only read.
pub fn export_cut(source: &Path, dest: &Path, store: &Path, cut: &Cut) -> io::Result<()> {
    let source = source.canonicalize()?;
    let (parent, dest) = new_file(dest)?;
    let _pin = hold(&source)?;
    let input = describe(&source)?;
    let stems = clip_provenance::read_verified(store, &source).unwrap_or_default();
    let stage = Stage::create(&parent)?;
    let part = stage.0.join("candidate.mp4");
    let kept = render(&source, &part, &input, &stems, cut)?;
    if !kept.is_empty() {
        record(store, &part, &kept)?;
    }
    fs::OpenOptions::new().write(true).open(&part)?.sync_all()?;
    publish_new(&part, &dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip_provenance::StemRole;

    fn lane(stream: u32, keep: &[[u64; 2]], gain: f32) -> Lane {
        Lane {
            stream,
            keep: keep.to_vec(),
            gain,
        }
    }
    #[test]
    fn edits_are_checked_and_can_start_anywhere() {
        let cut = Cut {
            video: vec![[1000, 3000], [5000, 6000]],
            lanes: vec![lane(2, &[[0, 1500], [2000, 9000]], 1.0)],
            ..Default::default()
        };
        assert!(cut.validate(9000).is_ok());
        assert!(cut.validate(8000).is_err()); // sound outside the clip
        assert_eq!(cut.length_ms(), 3000);
        assert_eq!(cut.from(500).video, [[1500, 3000], [5000, 6000]]);
        assert_eq!(cut.from(2000).video, [[5000, 6000]]);
        assert_eq!(cut.from(2400).video, [[5400, 6000]]);
        assert!(cut.from(3000).video.is_empty());
        let mut bad = cut.clone();
        bad.video = vec![[1000, 3000], [2000, 4000]];
        assert!(bad.validate(9000).is_err());
        bad = cut.clone();
        bad.lanes.push(bad.lanes[0].clone());
        assert!(bad.validate(9000).is_err());
    }
    #[test]
    fn parts_can_run_at_their_own_speed() {
        let cut = Cut {
            video: vec![[0, 1000], [1000, 3000], [4000, 5000]],
            speed: vec![100, 50, 200],
            ..Default::default()
        };
        assert!(cut.validate(5000).is_ok());
        assert_eq!(cut.length_ms(), 1000 + 4000 + 500);
        let late = cut.from(3000); // half way through the slow part
        assert_eq!(late.video, [[2000, 3000], [4000, 5000]]);
        assert_eq!(late.speed, [50, 200]);
        assert!(cut.from(5500).video.is_empty());
        assert_eq!(tempo(25), ",atempo=0.5,atempo=0.5000");
        let mut bad = cut.clone();
        bad.speed.pop();
        assert!(bad.validate(5000).is_err());
        bad.speed = vec![100, 10, 100];
        assert!(bad.validate(5000).is_err());
    }
    fn colour(clip: &Path, at: &str) -> [u8; 3] {
        let mut c = crate::tools::command("ffmpeg");
        c.args(["-nostdin", "-v", "error", "-ss", at, "-i"])
            .arg(clip)
            .args(["-frames:v", "1", "-vf", "scale=1:1:flags=area", "-pix_fmt"])
            .args(["rgb24", "-f", "rawvideo", "-"]);
        let px = run(&mut c, Duration::from_secs(20)).unwrap();
        [px[0], px[1], px[2]]
    }
    #[test]
    #[ignore = "synthetic FFmpeg integration; run with --ignored"]
    fn speed_look_shape_and_joining_reach_the_saved_file() -> io::Result<()> {
        use crate::clip_style::Shape;
        let stage = Stage::create(&std::env::temp_dir())?;
        let store = stage.0.join("store");
        let make = |name: &str, color: &str, size: &str, rate: u32, secs: u32, hz: u32| {
            let to = stage.0.join(name);
            let mut f = crate::tools::command("ffmpeg");
            f.args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
                .arg(format!("color=c={color}:size={size}:rate={rate}:duration={secs},format=rgb24,scale=out_color_matrix=bt709,format=yuv420p"));
            if hz > 0 {
                f.args(["-f", "lavfi", "-i"])
                    .arg(format!("sine=f={hz}:sample_rate=48000:duration={secs}"));
            }
            if name.ends_with("webm") {
                f.args(["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8"]);
            } else {
                f.args(["-c:v", "libx264", "-c:a", "aac"]);
            }
            f.args(["-colorspace", "bt709"]).arg(&to);
            run(&mut f, Duration::from_secs(40)).map(|_| to)
        };
        let a = make("a.mp4", "0xA04060", "640x360", 60, 4, 400)?;
        // 1 s normal, 1 s at half speed, 1 s twice as fast = 3.5 s.
        let mut cut = Cut {
            video: vec![[0, 1000], [1000, 2000], [3000, 4000]],
            speed: vec![100, 50, 200],
            lanes: vec![lane(1, &[[0, 4000]], 1.0)],
            look: Look::Warm,
            strength: 1.0,
            ..Default::default()
        };
        cut.frame.shape = Shape::Tall;
        cut.frame.blur = true;
        let out = stage.0.join("out.mp4");
        export_cut(&a, &out, &store, &cut)?;
        assert!(inspect(&out)?.duration_ms.abs_diff(3500) < 80);
        let v = crate::clip_inspect::inspect_clip(&out)?.video.unwrap();
        assert_eq!((v.width, v.height), (360, 640));
        // The slowed sound has the same pitch.
        assert!(level(&out, 1, 400, "1.3", "1.2") > -40.0);
        assert!(level(&out, 1, 200, "1.3", "1.2") < level(&out, 1, 400, "1.3", "1.2") - 10.0);
        // The saved colour is the one the Editor shows.
        cut.frame = Default::default();
        let flat = stage.0.join("flat.mp4");
        export_cut(&a, &flat, &store, &cut)?;
        let mut want = [0xA0, 0x40, 0x60, 255];
        Tone::new(Look::Warm, 1.0).unwrap().paint(&mut want);
        let got = colour(&flat, "0.5");
        let play = crate::tools::command("ffmpeg")
            .args(play_args(&a, &cut, Some((64, 36, 60))))
            .output()?;
        assert_eq!(play.stdout.len() / (64 * 36 * 4), 210);
        for i in 0..3 {
            assert!(got[i].abs_diff(want[i]) < 6, "{got:?} {want:?}");
            assert!(play.stdout[i].abs_diff(want[i]) < 6, "{want:?}");
        }
        // Different kinds of files become one.
        let b = make("b.webm", "0x204080", "360x640", 30, 2, 900)?;
        let c = make("c.mkv", "0x208040", "1280x720", 60, 1, 0)?;
        let all = stage.0.join("all.mp4");
        join(&[a.clone(), b, c], &all)?;
        let info = crate::clip_inspect::inspect_clip(&all)?;
        assert!(info.duration_ms.unwrap().abs_diff(7000) < 200);
        assert_eq!(info.audio.len(), 1);
        let v = info.video.unwrap();
        assert_eq!((v.width, v.height), (640, 360));
        assert!(level(&all, 1, 900, "4.5", "1") > level(&all, 1, 400, "4.5", "1") + 15.0);
        assert!(level(&all, 1, 900, "6.2", "0.6") < -60.0);
        assert!(join(&[a.clone(), a.clone()], &all).is_err()); // never replaces
        assert!(join(&[a], &stage.0.join("one.mp4")).is_err());
        fs::remove_dir_all(&stage.0)
    }
    #[test]
    #[ignore = "synthetic FFmpeg integration; run with --ignored"]
    fn clip_cuts_between_pictures_repeat_none() -> io::Result<()> {
        let f = std::env::temp_dir().join(format!("replay-grid-{}.mp4", std::process::id()));
        let made = crate::tools::command("ffmpeg")
            .args(["-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i"])
            .args(["nullsrc=size=64x36:rate=60:duration=2,geq=lum='mod(N*7,220)+16':cb=128:cr=128"])
            .args(["-crf", "1", "-pix_fmt", "yuv420p"])
            .arg(&f)
            .status()?;
        assert!(made.success());
        for start in [500, 504, 508, 509, 512, 516] {
            let cut = Cut {
                video: vec![[start, start + 1000]],
                ..Default::default()
            };
            let out = crate::tools::command("ffmpeg")
                .args(play_args(&f, &cut, Some((64, 36, 60))))
                .output()?;
            let all: Vec<_> = out.stdout.chunks_exact(64 * 36 * 4).collect();
            assert_eq!(all.len(), 60, "{start}");
            assert!(all.windows(2).all(|w| w[0] != w[1]), "{start}");
        }
        fs::remove_file(f)
    }
    #[test]
    fn small_sizes_lower_the_picture_and_refuse_the_impossible() {
        let mut cut = Cut {
            video: vec![[0, 10_000]],
            ..Default::default()
        };
        assert_eq!(fit_size(&cut, 10_000_000, 1080).unwrap().0, 1080);
        cut.video = vec![[0, 40_000]];
        assert_eq!(fit_size(&cut, 10_000_000, 1080).unwrap().0, 720);
        cut.video = vec![[0, 3_600_000]];
        assert!(
            fit_size(&cut, 10_000_000, 1080)
                .unwrap_err()
                .to_string()
                .contains("too long")
        );
    }

    fn level(clip: &Path, track: u32, hz: u32, from: &str, len: &str) -> f64 {
        let mut c = crate::tools::command("ffmpeg");
        c.args(["-nostdin", "-v", "error", "-i"]).arg(clip).args([
            "-map",
            &format!("0:{track}"),
            "-af",
            &format!("atrim=start={from}:duration={len},bandpass=f={hz}:width_type=h:w=60,astats=metadata=1:reset=0,ametadata=print:key=lavfi.astats.Overall.RMS_level:file=-"),
            "-f",
            "null",
            "-",
        ]);
        let text = run(&mut c, Duration::from_secs(20)).unwrap();
        let text = String::from_utf8_lossy(&text).into_owned();
        let last = text.lines().rev().find_map(|l| l.split_once("RMS_level="));
        last.map_or(-200.0, |v| v.1.parse().unwrap_or(-200.0))
    }
    #[test]
    #[ignore = "synthetic FFmpeg integration; run with --ignored"]
    fn every_track_keeps_its_own_parts() -> io::Result<()> {
        let stage = Stage::create(&std::env::temp_dir())?;
        let store = stage.0.join("store");
        let clip = stage.0.join("source.mp4");
        let mut f = crate::tools::command("ffmpeg");
        f.args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=640x360:rate=60:duration=6");
        for hz in [400, 1500] {
            f.args(["-f", "lavfi", "-i"])
                .arg(format!("sine=f={hz}:sample_rate=48000:duration=6"));
        }
        f.args(["-filter_complex", "[1:a][2:a]amix=inputs=2:normalize=0[m]"])
            .args(["-map", "0:v", "-map", "[m]", "-map", "1:a", "-map", "2:a"])
            .args(["-metadata:s:a:0", "handler_name=Stereo mix"])
            .args(["-metadata:s:a:1", "handler_name=Game"])
            .args(["-metadata:s:a:2", "handler_name=Mic"])
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(&clip);
        run(&mut f, Duration::from_secs(30))?;
        let roles =
            [(2, StemRole::Game), (3, StemRole::Mic)].map(|(index, role)| Stem { index, role });
        clip_provenance::write_new(&store, &clip, &roles)?;
        let before = fs::read(&clip)?;

        // Result: 1..3 s then 4..5 s. The mic is only heard from 2 s, at double volume.
        let mut cut = Cut {
            video: vec![[1000, 3000], [4000, 5000]],
            lanes: vec![lane(2, &[[0, 6000]], 1.0), lane(3, &[[2000, 6000]], 2.0)],
            separate: true,
            ..Default::default()
        };
        let out = stage.0.join("out.mp4");
        export_cut(&clip, &out, &store, &cut)?;
        let info = inspect(&out)?;
        assert!(info.duration_ms.abs_diff(3000) < 60, "{}", info.duration_ms);
        let names: Vec<_> = info.audio.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(names, ["Stereo mix", "Game", "Mic"]);
        assert_eq!(clip_provenance::read_verified(&store, &out)?, roles);
        assert!(level(&out, 3, 1500, "0.1", "0.8") < -80.0);
        let (mic, game) = (
            level(&out, 3, 1500, "1.2", "1.5"),
            level(&out, 2, 400, "1.2", "1.5"),
        );
        assert!((mic - game - 6.0).abs() < 1.0, "{mic} {game}");
        assert!(level(&out, 1, 1500, "1.2", "0.6") > -40.0);
        assert!(export_cut(&clip, &out, &store, &cut).is_err()); // never replaces

        // Upright and small, one mixed track.
        (cut.separate, cut.max_bytes) = (false, Some(400_000));
        cut.frame.shape = crate::clip_style::Shape::Tall;
        let small = stage.0.join("small.mp4");
        export_cut(&clip, &small, &store, &cut)?;
        assert!(fs::metadata(&small)?.len() <= 400_000);
        assert_eq!(inspect(&small)?.audio.len(), 1);
        let shape = crate::clip_inspect::inspect_clip(&small)?.video.unwrap();
        assert!(shape.width * 16 <= shape.height * 9 + 32, "{shape:?}");

        // In place: the original stays next to it, byte for byte.
        (cut.separate, cut.max_bytes) = (true, None);
        cut.frame = Default::default();
        let old = rewrite_clip(&clip, &store, &Rewrite::Tracks(cut.clone()))?;
        assert_eq!(fs::read(&old)?, before);
        assert!(inspect(&clip)?.duration_ms.abs_diff(3000) < 60);
        assert_eq!(clip_provenance::read_verified(&store, &clip)?, roles);

        let wave = waveform(&old, 2, 6000, &AtomicBool::new(false))?;
        assert_eq!(wave.len(), 300);
        assert!(wave[20..280].iter().all(|v| *v > 10));
        let mut rows = vec![];
        film(&old, 6000, |row| {
            rows.push(row.to_vec());
            true
        })?;
        assert_eq!(rows.len(), 4);
        // Every place in the last row holds a picture; the first row is a quarter full.
        let full = |row: &[u8]| row.chunks_exact(4).filter(|p| p[3] == 255).count();
        assert_eq!(full(&rows[3]), FILM.0 * FILM.1 * FILM.2);
        assert_eq!(full(&rows[0]), 4 * FILM.1 * FILM.2);
        let png = stage.0.join("frame.png");
        save_frame(&old, 5990, &png)?;
        assert!(save_frame(&old, 0, &png).is_err()); // never replaces
        fs::remove_dir_all(&stage.0)
    }
}
