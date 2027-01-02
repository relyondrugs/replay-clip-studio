//! Edits where the picture and every sound track have their own kept parts.
//! Parts cut from the picture are gone from the result; parts cut from a sound
//! track are silent. Exports use a software H.264 encode, like every other trim.
use super::*;
use crate::{
    clip_provenance::{self, Stem},
    clip_layers::{self, Added, Extra, Layer, Parts, What},
    clip_style::{Frame, Look, Tone},
};
use std::{
    ffi::OsString,
    sync::{Arc, atomic::AtomicBool},
};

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
    /// Moved sources, and added text, pictures and music.
    pub extra: Extra,
    /// The second video that moved sources come from.
    pub parts: Option<Arc<Parts>>,
}
impl Cut {
    /// The second video, but only when something in it was moved.
    pub fn second(&self) -> Option<&Arc<Parts>> {
        self.parts.as_ref().filter(|_| !self.extra.moved.is_empty())
    }
    pub fn has_sound(&self) -> bool {
        !self.lanes.is_empty() || self.extra.music.is_some()
    }
    /// Position in the result of a moment of the clip.
    pub fn result_at(&self, ms: u64) -> u64 {
        let each = self.video.iter().enumerate();
        each.map(|(i, [a, b])| (ms.clamp(*a, *b) - a) * 100 / self.pace(i)).sum()
    }
    /// The moment of the clip, in microseconds, that the result shows at a position.
    pub fn source_at_us(&self, mut us: u64) -> u64 {
        for (i, [a, _]) in self.video.iter().enumerate() {
            let long = self.part_ms(i) * 1000;
            if us < long || i + 1 == self.video.len() {
                return a * 1000 + us.min(long) * self.pace(i) / 100;
            }
            us -= long;
        }
        0
    }
    /// When an added thing shows in the result.
    pub fn when(&self, a: &Added) -> [u64; 2] {
        a.span.map(|t| self.result_at(t))
    }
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
            || !self.extra.valid()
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
        if let Some(m) = &mut cut.extra.music {
            m.skip_ms += at_ms.saturating_sub(m.at_ms);
            m.begun |= at_ms > m.at_ms;
            m.at_ms = m.at_ms.saturating_sub(at_ms);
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
/// The song over the whole result, named `[song]`.
fn song_graph(cut: &Cut, input: usize) -> Option<String> {
    let m = cut.extra.music.as_ref()?;
    let len = cut.length_ms();
    let mut g = format!("[{input}:a:0]aresample=48000:first_pts=0,{SILENT},volume={:.4}", m.gain);
    if m.fade && !m.begun {
        g += ",afade=t=in:d=0.8";
    }
    g += &format!(",adelay={}:all=1,apad,atrim=end={}", m.at_ms, secs(len));
    if m.fade {
        let f = (len / 4).clamp(1, 1500);
        g += &format!(",afade=t=out:st={}:d={}", secs(len - f.min(len)), secs(f));
    }
    Some(g + "[song]")
}
fn song_input(cmd: &mut Command, cut: &Cut) {
    if let Some(m) = &cut.extra.music {
        cmd.args(["-protocol_whitelist", "file", "-ss", &secs(m.skip_ms), "-i"])
            .arg(&m.path);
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

// ---------------------------------------------------- moved and added things
const TO_RGB: &str = "in_color_matrix=bt709:in_range=tv,format=gbrap";
const TO_YUV: &str = "scale=out_color_matrix=bt709:out_range=tv,format=yuva420p";
/// Opens the second video for the same parts as the clip.
fn second_inputs(cmd: &mut Command, cut: &Cut, parts: &Parts) {
    for [a, b] in &cut.video {
        let from = (*a as i64 - parts.offset_us / 1000).max(0) as u64;
        cmd.args(["-protocol_whitelist", "file", "-f", "mov"])
            .args(["-ss", &secs(from), "-t", &secs(b - a), "-i"])
            .arg(&parts.file);
    }
}
/// The second video as `[2v0]`, `[2v1]` and so on, on the same pictures as the clip.
fn second_graph(cut: &Cut, parts: &Parts, first: usize, fps: &str, taps: usize) -> Vec<String> {
    let n = cut.video.len();
    let mut out: Vec<_> = (cut.video.iter().enumerate())
        .map(|(i, [a, _])| {
            let pace = match cut.pace(i) {
                100 => String::new(),
                p => format!("*100/{p}"),
            };
            // It can begin a little after the clip; its first picture stands until then.
            let late = (parts.offset_us / 1000 - *a as i64).max(0) as u64 * 100 / cut.pace(i);
            let late = match late {
                0 => String::new(),
                ms => format!(",tpad=start_mode=clone:start_duration={}", secs(ms)),
            };
            format!(
                "[{}:v:0]setpts='(PTS-mod(STARTPTS*TB,1/{fps})/TB){pace}',fps={fps}:start_time=0{late},tpad=stop_mode=clone:stop_duration=1,trim=end={},setsar=1,format=yuv420p[q{i}]",
                first + i,
                secs(cut.part_ms(i))
            )
        })
        .collect();
    let all: String = (0..n).map(|i| format!("[q{i}]")).collect();
    let names: String = (0..taps).map(|i| format!("[2v{i}]")).collect();
    let join = if n == 1 { String::new() } else { format!("concat=n={n}:v=1:a=0,") };
    out.push(format!("{all}{join}split={taps}{names}"));
    out
}
/// One source in one place, and when it was there.
struct Stay<'a> {
    layer: &'a Layer,
    /// Seconds in the result.
    when: Vec<[f64; 2]>,
    /// It is only put back because it overlaps another one that was moved.
    back: bool,
}
fn stays<'a>(cut: &Cut, parts: &'a Parts, fps: f64) -> io::Result<Vec<Stay<'a>>> {
    let mut out: Vec<Stay> = vec![];
    let mut base = 0.0;
    for (i, [a, b]) in cut.video.iter().enumerate() {
        let (a, b, pace) = (*a as f64 / 1000.0, *b as f64 / 1000.0, cut.pace(i) as f64 / 100.0);
        // The first picture that is used, which moved onto the grid of the result.
        let first = (a * fps - 1e-3).ceil() / fps;
        for (n, l) in parts.layouts.iter().enumerate() {
            let from = l.at_us as f64 / 1e6;
            let to = parts.layouts.get(n + 1).map_or(f64::MAX, |l| l.at_us as f64 / 1e6);
            if to <= a || from >= b {
                continue;
            }
            let at = |t: f64| base + ((t - first) / pace).max(0.0);
            let end = base + (b - a) / pace;
            let when = [if from <= first { base } else { at(from) }, if to >= b { end } else { at(to) }];
            let (off, back) = clip_layers::affected(&l.layers, &cut.extra.moved);
            for i in off {
                let (layer, back) = (&l.layers[i], back.contains(&i));
                match out.iter_mut().find(|s| s.layer == layer && s.back == back) {
                    Some(s) => match s.when.last_mut() {
                        Some(w) if (w[1] - when[0]).abs() < 1e-4 => w[1] = when[1],
                        _ => s.when.push(when),
                    },
                    None => out.push(Stay { layer, when: vec![when], back }),
                }
            }
        }
        base += (b - a) / pace;
    }
    if out.len() > 48 {
        return Err(invalid(
            "The sources moved around too often in this clip. Cut it into a shorter piece first.",
        ));
    }
    Ok(out)
}
/// Filters between the joined parts `from` and the finished picture, which gets no name:
/// takes out moved sources, colours and shapes the picture, and lays everything on top.
struct Over<'a> {
    cut: &'a Cut,
    size: [u32; 2],
    fps: &'a str,
    /// Number of the first input for added things.
    first: usize,
}
impl Over<'_> {
    fn graph(&self, tone: &str, stays: &[Stay]) -> String {
        let (cut, mut g, mut n) = (self.cut, String::new(), 0);
        let half = 0.5 / self.fps.parse::<f64>().unwrap_or(60.0);
        let enable = |when: &[[f64; 2]]| {
            let all: Vec<_> = when
                .iter()
                .map(|[a, b]| format!("gte(t,{:.5})*lt(t,{:.5})", a - half, b - half))
                .collect();
            format!("enable='{}'", all.join("+"))
        };
        let mut tap = 0;
        let mut take = || {
            tap += 1;
            format!("[2v{}]", tap - 1)
        };
        let crop = |[x, y, w, h]: clip_layers::Area| format!("crop={w}:{h}:{x}:{y}");
        if !stays.is_empty() {
            g += "[on0]";
        }
        for s in stays {
            let l = s.layer;
            let [x, y, w, h] = l.area;
            g += &format!(";{}{},scale={w}:{h}", take(), crop(l.back));
            if let Some(c) = l.cover {
                g += &format!(
                    "[b{n}];{}{},scale={w}:{h},format=yuv420p,extractplanes=y,lut=c0='if(gt(val,23),255,0)',dilation,dilation,dilation[c{n}];[b{n}][c{n}]alphamerge",
                    take(),
                    crop(c)
                );
            }
            g += &format!("[p{n}];[on{n}][p{n}]overlay={x}:{y}:{}[on{}]", enable(&s.when), n + 1);
            n += 1;
        }
        // A source in its own colours at a size, without the black it was drawn on.
        let mut source = |l: &Layer, [w, h]: [i32; 2], tone: &str, n: usize| {
            let (_, look, cover) = clip_layers::shown(l);
            let mut g = format!(";{}{}", take(), crop(look));
            match cover {
                Some(c) => {
                    g += &format!(
                        "[b{n}];{}{},format=yuv420p,extractplanes=y,lut=c0='clip((val-21)*255/208,0,255)'[c{n}];[b{n}][c{n}]alphamerge,scale={w}:{h}:{TO_RGB},setparams=alpha_mode=premultiplied,unpremultiply=inplace=1,setparams=alpha_mode=straight",
                        take(),
                        crop(c)
                    );
                }
                None => g += &format!(",format=yuva420p,scale={w}:{h}:{TO_RGB}"),
            }
            g + &format!("{tone},{TO_YUV}[p{n}]")
        };
        for s in stays.iter().filter(|s| s.back) {
            let [x, y, w, h] = s.layer.pic;
            g += &source(s.layer, [w, h], "", n);
            g += &format!(";[on{n}][p{n}]overlay={x}:{y}:{}[on{}]", enable(&s.when), n + 1);
            n += 1;
        }
        if !stays.is_empty() {
            g += &format!(";[on{n}]null");
            n += 1;
        }
        if !tone.is_empty() {
            g += &format!(
                ",format=gbrp{tone},scale=out_color_matrix=bt709:out_range=tv,format=yuv420p"
            );
        }
        g += &cut.frame.graph(self.size);
        let on_top: Vec<_> = (stays.iter().filter(|s| !s.back))
            .filter_map(|s| {
                let m = cut.extra.moved.iter().find(|m| m.id == s.layer.id)?;
                Some((s, m.to?))
            })
            .collect();
        if on_top.is_empty() && cut.extra.added.is_empty() {
            return g;
        }
        g += &format!("[on{n}]");
        let canvas = cut.frame.canvas(self.size);
        for (s, to) in on_top {
            let r = clip_layers::moved_rect(s.layer, to, canvas.map(|n| n as f32));
            let [x, y, w, h] = r.map(|v| v.round() as i32);
            g += &source(s.layer, [w.max(2), h.max(2)], tone, n);
            g += &format!(";[on{n}][p{n}]overlay={x}:{y}:{}[on{}]", enable(&s.when), n + 1);
            n += 1;
        }
        let len = cut.length_ms();
        for (k, a) in cut.extra.added.iter().enumerate() {
            let [from, to] = cut.when(a);
            if from >= to {
                // Cut out of the clip; its input still has to go somewhere.
                g += &format!(";[{}:v:0]nullsink", self.first + k);
                continue;
            }
            let [w, h] = clip_layers::pixels(a, canvas);
            let [x, y, ..] = a.rect(canvas.map(|n| n as f32)).map(|v| v.round() as i32);
            let fps = self.fps;
            g += &format!(";[{}:v:0]", self.first + k);
            g += &match gif(a) {
                true => format!("fps={fps},setpts=PTS-STARTPTS+{}/TB", secs(from)),
                false => format!("loop=loop=-1:size=1,setpts=N/{fps}/TB,trim=end={}", secs(len)),
            };
            g += &format!(",format=rgba,scale={w}:{h}:flags=lanczos");
            if a.fade {
                let f = clip_layers::fade_ms([from, to]);
                g += &format!(
                    ",fade=t=in:st={}:d={}:alpha=1,fade=t=out:st={}:d={}:alpha=1",
                    secs(from), secs(f), secs(to - f), secs(f)
                );
            }
            let when = [[from as f64 / 1000.0, to as f64 / 1000.0]];
            g += &format!(
                ",{TO_YUV}[p{n}];[on{n}][p{n}]overlay={x}:{y}:eof_action=pass:{}[on{}]",
                enable(&when),
                n + 1
            );
            n += 1;
        }
        g + &format!(";[on{n}]null")
    }
    /// How many times the second video is used.
    fn taps(&self, stays: &[Stay]) -> usize {
        let twice = |s: &Stay| 1 + usize::from(s.layer.cover.is_some());
        let drawn = |s: &&Stay| {
            s.back || self.cut.extra.moved.iter().any(|m| m.id == s.layer.id && m.to.is_some())
        };
        stays.iter().map(twice).sum::<usize>() + stays.iter().filter(drawn).map(twice).sum::<usize>()
    }
}
fn gif(a: &Added) -> bool {
    matches!(&a.what, What::Picture(p, _) if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("gif")))
}
/// Opens every added picture; text is drawn here, at the size it gets in the file.
fn added_inputs(cmd: &mut Command, cut: &Cut, size: [u32; 2], fps: &str, work: &Path) -> io::Result<()> {
    let canvas = cut.frame.canvas(size);
    for (k, a) in cut.extra.added.iter().enumerate() {
        cmd.args(["-protocol_whitelist", "file"]);
        match &a.what {
            What::Words(t) => {
                let [w, h] = clip_layers::pixels(a, canvas);
                let file = work.join(format!("text{k}.rgba"));
                fs::write(&file, clip_layers::draw(t, [w, h]))?;
                cmd.args(["-f", "rawvideo", "-pix_fmt", "rgba", "-framerate", fps])
                    .args(["-video_size", &format!("{w}x{h}"), "-i"])
                    .arg(file);
            }
            What::Picture(p, _) => {
                if !p.is_file() {
                    let name = p.file_name().unwrap_or_default().to_string_lossy();
                    return Err(invalid(&format!("The picture {name} is not there any more.")));
                }
                if gif(a) {
                    cmd.args(["-ignore_loop", "0", "-t", &secs(cut.length_ms())]);
                }
                cmd.arg("-i").arg(p);
            }
        }
    }
    Ok(())
}
/// A picture from a file for the window: width, height and every frame of it, at most
/// `side` pixels wide and high. Only GIFs have more than one frame, 15 a second.
pub fn load_picture(path: &Path, side: u32) -> io::Result<(usize, usize, Vec<Vec<u8>>)> {
    let moving = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gif"));
    let mut ask = crate::tools::command("ffprobe");
    ask.args(["-v", "error", "-protocol_whitelist", "file", "-select_streams", "v:0"])
        .args(["-show_entries", "stream=width,height", "-of", "csv=p=0"])
        .arg(path);
    let text = String::from_utf8_lossy(&run(&mut ask, Duration::from_secs(10))?).into_owned();
    let mut n = text.trim().split(',').filter_map(|n| n.trim().parse::<u32>().ok());
    let (Some(w), Some(h)) = (n.next(), n.next()) else {
        return Err(io::Error::other("this file has no picture"));
    };
    if w == 0 || h == 0 || w > 16_384 || h > 16_384 {
        return Err(io::Error::other("this picture is too large"));
    }
    let k = (f64::from(side) / f64::from(w.max(h))).min(1.0);
    let [w, h] = [w, h].map(|n| ((f64::from(n) * k).round() as usize).max(1));
    let mut cmd = crate::tools::command("ffmpeg");
    cmd.args(["-nostdin", "-v", "error", "-protocol_whitelist", "file,pipe", "-i"]).arg(path);
    cmd.args(["-frames:v", if moving { "150" } else { "1" }, "-vf"]);
    cmd.arg(format!("{}scale={w}:{h},format=rgba", if moving { "fps=15," } else { "" }));
    cmd.args(["-f", "rawvideo", "pipe:1"]);
    let px = run_up_to(&mut cmd, Duration::from_secs(20), 150 * w * h * 4)?;
    let frames: Vec<_> = px.chunks_exact(w * h * 4).map(<[u8]>::to_vec).collect();
    match frames.is_empty() {
        true => Err(io::Error::other("this picture could not be read")),
        false => Ok((w, h, frames)),
    }
}
/// How long a song is, in milliseconds.
pub fn song_length(path: &Path) -> io::Result<u64> {
    let mut ask = crate::tools::command("ffprobe");
    ask.args(["-v", "error", "-protocol_whitelist", "file", "-select_streams", "a:0"])
        .args(["-show_entries", "stream=index:format=duration", "-of", "csv=p=0"])
        .arg(path);
    let text = String::from_utf8_lossy(&run(&mut ask, Duration::from_secs(10))?).into_owned();
    let mut lines = text.lines();
    let sound = lines.next().is_some_and(|l| l.trim().parse::<u32>().is_ok());
    let long = lines.next().and_then(|l| l.trim().parse::<f64>().ok());
    match long.filter(|l| sound && *l > 0.1) {
        Some(l) => Ok((l * 1000.0) as u64),
        None => Err(io::Error::other("this file has no sound")),
    }
}
/// One picture of the second video for the paused Editor, RGBA, scaled to this size.
pub fn second_still(parts: &Parts, at_ms: u64, [w, h]: [usize; 2]) -> io::Result<Vec<u8>> {
    let at = (at_ms as i64 - parts.offset_us / 1000).max(0) as u64;
    // Near the very end there may be no later picture.
    for back in [0, 20, 200] {
        let mut cmd = crate::tools::command("ffmpeg");
        cmd.args(["-nostdin", "-v", "error", "-threads", "2"])
            .args(["-protocol_whitelist", "file,pipe", "-f", "mov"])
            .args(["-ss", &secs(at.saturating_sub(back)), "-i"])
            .arg(&parts.file)
            .args(["-an", "-frames:v", "1", "-vf", &format!("scale={w}:{h}")])
            .args(["-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"]);
        let px = run_up_to(&mut cmd, Duration::from_secs(10), w * h * 4)?;
        if px.len() == w * h * 4 {
            return Ok(px);
        }
    }
    Err(io::Error::other("no picture"))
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
    if let (Some((w, h, fps)), Some(parts)) = (picture, cut.second()) {
        second_inputs(&mut cmd, cut, parts);
        let fps = fps.to_string();
        let mut graph = video_graph(cut, "v:0", &fps, &format!(",scale={w}:{h}[one];[one]null"));
        let last = graph.pop().unwrap();
        // The look comes here, where several cores share it; only the spots that change
        // get it later.
        let look = Tone::new(cut.look, cut.strength).map_or(String::new(), |t| t.graph());
        graph.push(format!("{},format=rgba{look}[top]", last.strip_suffix("[vout]").unwrap()));
        graph.extend(second_graph(cut, parts, cut.video.len(), &fps, 1));
        graph.push(format!("[2v0]scale={w}:{h},format=rgba[low];[top][low]vstack[vout]"));
        cmd.args(["-filter_complex", &graph.join(";"), "-map", "[vout]", "-an"]);
        cmd.args(["-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"]);
    } else if let Some((w, h, fps)) = picture {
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
        let mut names: Vec<_> = (0..cut.lanes.len()).map(|k| format!("t{k}")).collect();
        song_input(&mut cmd, cut);
        if let Some(song) = song_graph(cut, cut.video.len()) {
            graph.push(song);
            names.push("song".into());
        }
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
        0 => usize::from(cut.extra.music.is_some()),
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
        let parts = match &cut.parts {
            _ if cut.extra.moved.is_empty() => None,
            Some(p) if p.size == input.size => Some(p),
            _ => return Err(invalid("The sources of this clip can not be moved any more.")),
        };
        let n = cut.video.len();
        let (second, added) = (parts.map_or(0, |_| n), cut.extra.added.len());
        let stays = match parts {
            Some(p) => stays(cut, p, fps.parse().unwrap_or(60.0))?,
            None => vec![],
        };
        let over = Over { cut, size: input.size, fps: &fps, first: n + second };
        let tone = Tone::new(cut.look, cut.strength).map_or(String::new(), |t| t.graph());
        let mut after = over.graph(&tone, &stays);
        if let Some((short, _)) = size {
            // The short side, so an upright video keeps its sharpness too.
            after += &format!(
                ",scale='if(lt(iw,ih),trunc(min(iw,{short})/2)*2,-2)':'if(lt(iw,ih),-2,trunc(min(ih,{short})/2)*2)'"
            );
        }
        let mut graph = video_graph(cut, &input.video_index.to_string(), &fps, &after);
        if let (Some(p), false) = (parts, stays.is_empty()) {
            graph.extend(second_graph(cut, p, n, &fps, over.taps(&stays)));
        }
        graph.extend(lane_graph(cut));
        let several = audio_count(cut) > 1;
        let mut names: Vec<_> = (0..cut.lanes.len())
            .map(|k| match several {
                true => {
                    graph.push(format!("[t{k}]asplit=2[m{k}][s{k}]"));
                    format!("m{k}")
                }
                false => format!("t{k}"),
            })
            .collect();
        if let Some(song) = song_graph(cut, n + second + added) {
            graph.push(song);
            names.push("song".into());
        }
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
        if let Some(p) = parts {
            second_inputs(&mut cmd, cut, p);
        }
        let work = part.parent().ok_or_else(|| invalid("clip folder missing"))?;
        added_inputs(&mut cmd, cut, input.size, &fps, work)?;
        song_input(&mut cmd, cut);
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
        if !tone.is_empty() || !cut.extra.moved.is_empty() || added > 0 {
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
                (_, 1) if cut.extra.music.is_none() => label(tracks, cut.lanes[0].stream),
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
    let mut input = describe(&source)?;
    let stems = clip_provenance::read_verified(store, &source).unwrap_or_default();
    let names = crate::clip_inspect::stem_names(&source);
    let named = names.len() + 1 == input.info.audio.len();
    for (i, t) in input.info.audio.iter_mut().enumerate() {
        if !crate::clip_inspect::no_name(&t.label) {
            continue;
        }
        let role = stems.iter().find(|s| s.index == t.index).map(|s| s.role.label());
        let own = i.checked_sub(1).filter(|_| named).map(|i| names[i].as_str());
        if let Some(name) = own.filter(|n| !n.is_empty()).or(role) {
            t.label = name.to_owned();
        }
    }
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
    /// A clip with a camera that moves after 2 s and a see-through disc, and its second
    /// video, made the way the recorder makes them. Also the same clip without them.
    fn apart(dir: &Path) -> io::Result<(PathBuf, PathBuf)> {
        let (clip, clean) = (dir.join("apart.mp4"), dir.join("clean.mp4"));
        let second = clip_layers::parts_file(&clip).unwrap();
        fs::create_dir_all(second.parent().unwrap())?;
        let made = dir.join("second.mp4");
        let disc = "color=white:s=80x80:r=60:d=4,format=gbrap,geq=r=40:g=220:b=60:a='if(lt(hypot(X-40,Y-40),38),160,0)'";
        let graph = format!(
            "testsrc2=s=640x360:r=60:d=4,format=yuv444p,split=5[g][g1][g2][g3][g4];[g4]scale=out_color_matrix=bt709:out_range=tv[clean];\
             color=0xC03050:s=120x80:r=60:d=4,format=gbrp,split=3[k1][k2][k3];{disc},split=3[d1][d2][d3];\
             [g][k1]overlay=20:20:format=rgb:enable='lt(t,1.995)'[a];[a][k2]overlay=400:200:format=rgb:enable='gte(t,1.995)'[b];\
             [b][d1]overlay=100:60:format=rgb,scale=out_color_matrix=bt709:out_range=tv[clip];\
             color=black:s=640x360:r=60:d=4,format=gbrp[e];[e][k3]overlay=6:6:format=rgb[e1];\
             [g1]crop=132:92:14:14[b1];[g2]crop=132:92:394:194[b2];[e1][b1]overlay=160:0:format=rgb:enable='lt(t,1.995)'[e2];\
             [e2][b2]overlay=160:0:format=rgb:enable='gte(t,1.995)'[e3];[e3][d2]overlay=326:6:format=rgb[e4];\
             [g3]crop=92:92:94:54[b3];[e4][b3]overlay=432:0:format=rgb[e5];\
             [d3]alphaextract,format=gbrp,pad=92:92:6:6[m];[e5][m]overlay=536:0:format=rgb,scale=out_color_matrix=bt709:out_range=tv[second]"
        );
        let mut c = crate::tools::command("ffmpeg");
        c.args(["-nostdin", "-v", "error", "-filter_complex", &graph]);
        for (name, to) in [("clip", &clip), ("second", &made), ("clean", &clean)] {
            c.args(["-map", &format!("[{name}]")]);
            c.args(["-c:v", "libx264", "-crf", "12", "-preset", "veryfast", "-pix_fmt", "yuv420p"]);
            c.args(["-colorspace", "bt709", "-color_range", "tv"]).arg(to);
        }
        run(&mut c, Duration::from_secs(60))?;
        let camera = |x: i32, y: i32| {
            format!(r#"{{"id":"c","kind":"camera","name":"","box":[{},{},132,92],"pic":[{x},{y},120,80],"look":[0,0,132,92],"back":[160,0,132,92]}}"#, x - 6, y - 6)
        };
        let disc = r#"{"id":"d","kind":"image","name":"","box":[94,54,92,92],"pic":[100,60,80,80],"look":[320,0,92,92],"back":[432,0,92,92],"cover":[536,0,92,92]}"#;
        let list = format!(
            r#"{{"v":1,"clip":{},"w":640,"h":360,"offsetUs":0,"layouts":[{{"atUs":0,"layers":[{},{disc}]}},{{"atUs":2000000,"layers":[{},{disc}]}}]}}"#,
            fs::metadata(&clip)?.len(), camera(20, 20), camera(400, 200)
        );
        let mut all = fs::read(&made)?;
        all.extend((list.len() as u32 + 20).to_be_bytes());
        all.extend(b"free");
        all.extend(list.as_bytes());
        all.extend((list.len() as u32).to_le_bytes());
        all.extend(b"RCSPART1");
        fs::write(second, all)?;
        Ok((clip, clean))
    }
    fn picture(clip: &Path, at: f64) -> Vec<u8> {
        let mut c = crate::tools::command("ffmpeg");
        c.args(["-nostdin", "-v", "error", "-ss", &format!("{at:.4}"), "-i"]).arg(clip);
        c.args(["-frames:v", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"]);
        run_up_to(&mut c, Duration::from_secs(20), 1 << 24).unwrap()
    }
    /// How far two pictures are apart on average inside one area.
    fn off(a: &[u8], b: &[u8], wide: usize, [x, y, w, h]: [usize; 4]) -> f64 {
        let mut sum = 0u64;
        for y in y..y + h {
            for i in (y * wide + x) * 3..(y * wide + x + w) * 3 {
                sum += u64::from(a[i].abs_diff(b[i]));
            }
        }
        sum as f64 / (w * h * 3) as f64
    }
    #[test]
    #[cfg(feature = "desktop-ui")]
    #[ignore = "synthetic FFmpeg integration; run with --ignored"]
    fn sources_move_or_go_and_text_pictures_and_music_arrive() -> io::Result<()> {
        use crate::clip_layers::{Edge, Font, Moved, Music, Place, Words};
        use crate::clip_style::Shape;
        let stage = Stage::create(&std::env::temp_dir())?;
        let dir = stage.0.canonicalize()?;
        let store = dir.join("store");
        let (clip, clean) = apart(&dir)?;
        let parts = Parts::of(&clip).expect("its second video");
        let gone = |id: &str| Moved { id: id.into(), to: None };
        let base = Cut { video: vec![[0, 4000]], parts: Some(parts.clone()), ..Default::default() };
        // Both gone: the same as if they had never been there, on both sides of the change.
        let mut cut = base.clone();
        cut.extra.moved = vec![gone("c"), gone("d")];
        let out = dir.join("gone.mp4");
        export_cut(&clip, &out, &store, &cut)?;
        for n in [30, 118, 119, 120, 121, 210] {
            let t = f64::from(n) / 60.0 - 0.004; // just before, so exactly this picture
            let (a, b) = (picture(&out, t), picture(&clean, t));
            assert!(off(&a, &b, 640, [0, 0, 640, 360]) < 2.0, "{t}");
            assert!(off(&a, &b, 640, [14, 14, 170, 130]) < 6.0, "{t}");
            // Random dots, which never compress twice the same way.
            assert!(off(&a, &b, 640, [394, 194, 132, 92]) < 9.0, "{t}");
            let place = if n < 120 { [14, 14, 132, 92] } else { [394, 194, 132, 92] };
            let with = off(&picture(&clip, t), &b, 640, place);
            assert!(with > 27.0, "the camera itself is far from both limits: {with}");
        }
        // Only the camera: the disc that overlaps it is still whole.
        cut.extra.moved = vec![Moved { id: "c".into(), to: Some(Place { x: 0.8, y: 0.8, size: 0.2 }) }];
        let out = dir.join("moved.mp4");
        export_cut(&clip, &out, &store, &cut)?;
        for t in [1.0, 3.0] {
            let (a, b, was) = (picture(&out, t), picture(&clean, t), picture(&clip, t));
            assert!(off(&a, &b, 640, [20, 20, 74, 30]) < 6.0, "{t}");
            assert!(off(&a, &was, 640, [145, 65, 30, 70]) < 6.0, "{t}");
            let mid = (288 * 640 + 512) * 3;
            for (v, want) in a[mid..mid + 3].iter().zip([0xC0, 0x30, 0x50]) {
                assert!(v.abs_diff(want) < 12, "{t} {:?}", &a[mid..mid + 3]);
            }
        }
        // Parts, speed, shape, look, text, picture and music in one. What plays is the same.
        cut.video = vec![[500, 1500], [1700, 2500]];
        cut.speed = vec![100, 50];
        cut.frame.shape = Shape::Tall;
        cut.look = Look::Warm;
        cut.strength = 1.0;
        let mut png = crate::tools::command("ffmpeg");
        png.args(["-nostdin", "-v", "error", "-f", "lavfi", "-i", "color=0x2040F0:s=50x50", "-frames:v", "1"]);
        run(png.arg(dir.join("p.png")), Duration::from_secs(10))?;
        let mut song = crate::tools::command("ffmpeg");
        song.args(["-nostdin", "-v", "error", "-f", "lavfi", "-i", "sine=f=700:d=6"]);
        run(song.arg(dir.join("s.wav")), Duration::from_secs(10))?;
        assert!(song_length(&dir.join("s.wav"))?.abs_diff(6000) < 20 && song_length(&dir.join("p.png")).is_err());
        assert_eq!(load_picture(&dir.join("p.png"), 25)?.2[0].len(), 25 * 25 * 4);
        let added = |key, what, y, span, fade| Added { key, what, place: Place { x: 0.5, y, size: 0.3 }, span, fade };
        let words = Words { text: "HI".into(), font: Font::Heavy, color: [255, 255, 255], edge: Edge::Box };
        cut.extra.added = vec![
            added(1, What::Picture(dir.join("p.png"), 1.0), 0.2, [0, 1000], false),
            added(2, What::Words(words), 0.5, [1000, 4000], true),
        ];
        cut.extra.music = Some(Music { path: dir.join("s.wav"), gain: 0.5, skip_ms: 1000, at_ms: 1000, fade: false, len_ms: 6000, begun: false });
        assert_eq!((cut.length_ms(), cut.when(&cut.extra.added[0]), cut.source_at_us(1_200_000)), (2600, [0, 500], 1_800_000));
        let out = dir.join("all.mp4");
        export_cut(&clip, &out, &store, &cut)?;
        let v = crate::clip_inspect::inspect_clip(&out)?;
        assert_eq!(v.video.map(|v| [v.width, v.height]), Some([360, 640]));
        let (a, b) = (picture(&out, 0.3), picture(&out, 0.7));
        let at = |px: &[u8], x: usize, y: usize| [0, 1, 2].map(|i| px[(y * 360 + x) * 3 + i]);
        assert!(at(&a, 180, 128)[2] > 220 && at(&b, 180, 128)[2] != at(&a, 180, 128)[2]);
        let white = |px: &[u8]| (270..370).flat_map(|y| (100..260).map(move |x| (x, y))).filter(|(x, y)| at(px, *x, *y).iter().all(|v| *v > 225)).count();
        assert!(white(&picture(&out, 1.5)) > 400 && white(&a) < 50, "{} {}", white(&picture(&out, 1.5)), white(&a));
        // The song itself is at -24 dB in stereo; half of that is 6 dB less.
        let heard = [level(&out, 1, 700, "0.1", "0.7"), level(&out, 1, 700, "1.2", "0.6")];
        assert!(heard[0] < -60.0 && (-32.0..-29.0).contains(&heard[1]), "{heard:?}");
        // The player: clip and second video in one picture, then put together here.
        let (w, h) = (320, 180);
        let play = crate::tools::command("ffmpeg").args(play_args(&clip, &cut, Some((w, h, 60)))).output()?;
        assert_eq!(play.stdout.len() / (w * h * 8), 156, "{}", String::from_utf8_lossy(&play.stderr));
        let one = &play.stdout[30 * w * h * 8..31 * w * h * 8];
        let (main, second) = one.split_at(w * h * 4);
        let (mut main, us) = (main.to_vec(), cut.source_at_us(500_000));
        let sheet = clip_layers::compose(&mut main, second, [w, h], &parts, parts.at_us(us), &cut.extra.moved, None, false);
        let want = picture(&clean, us as f64 / 1e6);
        let (x, y) = (20, 20);
        for i in 0..3 {
            assert!(main[(y * w + x) * 4 + i].abs_diff(want[(2 * y * 640 + 2 * x) * 3 + i]) < 20);
            assert!(sheet[(y * w + x) * 4 + i].abs_diff([0xC0, 0x30, 0x50][i]) < 12);
        }
        let still = second_still(&parts, 1000, [w, h])?;
        assert!(still[(20 * w + 20) * 4].abs_diff(0xC0) < 12);
        drop(stage);
        let _ = fs::remove_dir_all(dir);
        Ok(())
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
