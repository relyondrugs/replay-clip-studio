//! Probe the single MP4 selected in Library. No scans, capture, or decoder loop.
//! Indexes are absolute container stream IDs suitable for FFmpeg "-map 0:N".
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read},
    path::Path,
    process::{Child, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoStream {
    pub index: u32,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps_ratio: Option<(u32, u32)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioStream {
    pub index: u32,
    pub label: String,
    pub codec: String,
    pub channels: Option<u16>,
    pub sample_rate: Option<u32>,
    pub is_default: bool,
    /// A label explicitly says it is a mix. False does NOT prove isolation.
    pub labeled_mix: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipInfo {
    pub duration_ms: Option<u64>,
    pub video: Option<VideoStream>,
    pub audio: Vec<AudioStream>,
}

fn input(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}
fn bad(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

impl ClipInfo {
    pub fn editor_ready(&self) -> bool {
        self.video.is_some() && self.duration_ms.is_some_and(|n| n > 0)
    }
    /// Empty selection is a silent clip. Refuse combining known mixes with stems.
    /// This does not prove an encoder is installed or that source tracks are isolated.
    pub fn validate_edit(&self, start_ms: u64, end_ms: u64, keep: &[u32]) -> io::Result<()> {
        if !self.editor_ready() {
            return Err(input("no editable video with a known duration"));
        }
        if start_ms >= end_ms || end_ms > self.duration_ms.unwrap_or(0) {
            return Err(input("trim must be within the clip"));
        }
        let mut seen = HashSet::new();
        for i in keep {
            let audio = self
                .audio
                .iter()
                .find(|a| a.index == *i)
                .ok_or_else(|| input("audio stream not in this clip"))?;
            if !seen.insert(i) {
                return Err(input("duplicate audio stream"));
            }
            if audio.labeled_mix && keep.len() > 1 {
                return Err(input("do not combine a mix with other tracks"));
            }
        }
        Ok(())
    }
}

// FFprobe compact's C escaping quotes its delimiter and backslashes and encodes
// newlines in tag values. Do not split naively: clip labels may contain '|'.
fn fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut field = String::new();
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            field.push(match ch {
                'n' | 'r' | 't' | 'f' | 'b' => ' ',
                _ => ch,
            });
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '|' {
            out.push(std::mem::take(&mut field));
        } else {
            field.push(ch);
        }
    }
    if escaped {
        field.push('\\');
    }
    out.push(field);
    out
}

fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
        .take(100)
        .collect::<String>()
        .trim()
        .to_owned()
}
fn ms(s: &str) -> Option<u64> {
    let (sec, frac) = s.split_once('.').unwrap_or((s, ""));
    if sec.is_empty()
        || !sec.bytes().all(|x| x.is_ascii_digit())
        || !frac.bytes().all(|x| x.is_ascii_digit())
    {
        return None;
    }
    let fraction = frac
        .bytes()
        .take(3)
        .enumerate()
        .fold(0, |acc, (i, n)| acc + (n - b'0') as u64 * [100, 10, 1][i]);
    sec.parse::<u64>()
        .ok()?
        .checked_mul(1000)?
        .checked_add(fraction)
}
fn parse(text: &str) -> io::Result<ClipInfo> {
    let mut info = ClipInfo {
        duration_ms: None,
        video: None,
        audio: Vec::new(),
    };
    let mut indexes = HashSet::new();
    for line in text.lines() {
        let parts = fields(line);
        let keys: HashMap<&str, &str> = parts
            .iter()
            .skip(1)
            .filter_map(|s| s.split_once('='))
            .collect();
        let get = |key: &str| keys.get(key).copied().unwrap_or("");
        if parts[0] == "format" {
            info.duration_ms = ms(get("duration"));
            continue;
        }
        if parts[0] != "stream" {
            continue;
        }
        let id = get("index")
            .parse::<u32>()
            .map_err(|_| bad("missing stream index"))?;
        if !indexes.insert(id) {
            return Err(bad("duplicate stream index"));
        }
        let codec = clean(get("codec_name"));
        if get("codec_type") == "video"
            && info.video.is_none()
            && get("disposition:attached_pic") != "1"
        {
            if let (Ok(w), Ok(h)) = (get("width").parse(), get("height").parse()) {
                if w > 0 && h > 0 {
                    let fps_ratio = get("avg_frame_rate")
                        .split_once('/')
                        .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
                        .filter(|(a, b)| *a > 0 && *b > 0);
                    // Phones store an upright video on its side.
                    let turned = keys
                        .iter()
                        .find(|(k, _)| k.ends_with("rotation"))
                        .and_then(|(_, v)| v.parse::<i32>().ok())
                        .is_some_and(|r| r.abs() % 180 == 90);
                    let (w, h) = if turned { (h, w) } else { (w, h) };
                    info.video = Some(VideoStream {
                        index: id,
                        codec,
                        width: w,
                        height: h,
                        fps_ratio,
                    });
                }
            }
        } else if get("codec_type") == "audio" {
            let tags = [clean(get("tag:title")), clean(get("tag:handler_name"))];
            let label = tags
                .iter()
                .find(|val| !val.is_empty() && !val.eq_ignore_ascii_case("SoundHandler"))
                .cloned()
                .unwrap_or_else(|| format!("Audio {}", info.audio.len() + 1));
            let labeled_mix = tags.iter().any(|s| {
                matches!(
                    s.to_lowercase().as_str(),
                    "mix" | "full mix" | "mixed" | "selected audio mix"
                )
            });
            info.audio.push(AudioStream {
                index: id,
                label,
                codec,
                channels: get("channels").parse().ok(),
                sample_rate: get("sample_rate").parse().ok(),
                is_default: get("disposition:default") == "1",
                labeled_mix,
            });
        }
    }
    if info.video.is_none() && info.audio.is_empty() {
        return Err(bad("no usable video or audio streams"));
    }
    Ok(info)
}

#[cfg(windows)]
fn local_drive(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(p)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(d) | Prefix::VerbatimDisk(d)) = p.kind() else {
        return false;
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    let root = [d as u16, b':' as u16, b'\\' as u16, 0];
    // NUL-terminated UTF-16 drive root remains valid for this call.
    matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6)
}

struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

pub fn inspect_clip(path: &Path) -> io::Result<ClipInfo> {
    let mut info = probe_clip(path)?;
    name_tracks(&mut info, &stem_names(path));
    Ok(info)
}
/// A label that only counts: the file has no name for that track.
pub fn no_name(label: &str) -> bool {
    let l = label.trim().to_lowercase();
    let rest = l.strip_prefix("audio").or(l.strip_prefix("sound")).unwrap_or(&l);
    rest == "handler" || rest.trim().bytes().all(|b| b.is_ascii_digit())
}
/// The recorder writes what each track is called at the end of its files, in order and
/// without the mix that comes first. Empty for every other video.
pub fn stem_names(path: &Path) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    const MARK: &[u8] = b"RCSSTEM1";
    let read = || -> Option<Vec<String>> {
        let mut f = fs::File::open(path).ok()?;
        let len = f.metadata().ok()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(16 * 1024))).ok()?;
        let mut end = Vec::new();
        f.take(16 * 1024).read_to_end(&mut end).ok()?;
        let rest = end.strip_suffix(MARK)?;
        let (rest, size) = rest.split_last_chunk::<4>()?;
        let json = &rest[rest.len().checked_sub(u32::from_le_bytes(*size) as usize)?..];
        let v: serde_json::Value = serde_json::from_slice(json).ok()?;
        v["names"].as_array()?.iter().map(|n| Some(clean(n.as_str()?))).collect()
    };
    read().unwrap_or_default()
}
fn name_tracks(info: &mut ClipInfo, names: &[String]) {
    // Only an exact match says which name belongs to which track.
    if names.is_empty() || names.len() + 1 != info.audio.len() {
        return;
    }
    if no_name(&info.audio[0].label) {
        info.audio[0].label = "Stereo mix".into();
        info.audio[0].labeled_mix = true;
    }
    for (a, name) in info.audio[1..].iter_mut().zip(names) {
        if no_name(&a.label) && !name.is_empty() {
            a.label = name.clone();
        }
    }
}
fn probe_clip(path: &Path) -> io::Result<ClipInfo> {
    const OUTPUT_LIMIT: usize = 128 * 1024;
    let reader = crate::gallery::container(path).ok_or_else(|| input("select a local video"))?;
    let path = std::path::absolute(path)?;
    #[cfg(windows)]
    if !local_drive(&path) {
        return Err(input("select a local drive"));
    }
    let path = fs::canonicalize(path)?;
    #[cfg(windows)]
    if !local_drive(&path) {
        return Err(input("select a local drive"));
    }
    let meta = path.metadata()?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(input("select a nonempty regular file"));
    }
    let mut command = crate::tools::command("ffprobe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut child=Guard(command.args(["-hide_banner","-v","error","-protocol_whitelist","file","-f",reader,
        "-max_alloc","134217728","-show_entries",
        "stream=index,codec_type,codec_name,width,height,avg_frame_rate,channels,sample_rate:stream_tags=title,handler_name:stream_disposition=default,attached_pic:stream_side_data=rotation:format=duration",
        "-of","compact=p=1:nk=0:escape=c","-i"]).arg(path).stdin(Stdio::null()).stderr(Stdio::null()).stdout(Stdio::piped()).spawn()?);
    let pipe = child
        .0
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("probe pipe unavailable"))?;
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("clip-probe-pipe".into())
        .spawn(move || {
            let mut out = Vec::new();
            let result = pipe
                .take((OUTPUT_LIMIT + 1) as u64)
                .read_to_end(&mut out)
                .map(|_| out);
            let _ = tx.send(result);
        })?;
    let timeout = || io::Error::new(io::ErrorKind::TimedOut, "clip inspection timed out");
    let bytes = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|err| match err {
            mpsc::RecvTimeoutError::Timeout => timeout(),
            _ => io::Error::other("clip metadata reader stopped"),
        })??;
    if bytes.len() > OUTPUT_LIMIT {
        return Err(bad("clip metadata is too large"));
    }
    loop {
        if let Some(result) = child.0.try_wait()? {
            if !result.success() {
                return Err(bad("not a readable MP4"));
            }
            return parse(&String::from_utf8_lossy(&bytes));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(timeout());
        }
        thread::sleep(left.min(Duration::from_millis(5)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_names_in_a_recording_are_read() {
        let p = std::env::temp_dir().join(format!("rcs-names-{}.mp4", std::process::id()));
        let json = br#"{"names":["Game","My mic"]}"#;
        let mut file = vec![7u8; 40_000];
        file.extend((json.len() as u32 + 20).to_be_bytes());
        file.extend(b"free");
        file.extend(json);
        file.extend((json.len() as u32).to_le_bytes());
        file.extend(b"RCSSTEM1");
        fs::write(&p, &file).unwrap();
        let names = stem_names(&p);
        file.truncate(file.len() - 1);
        fs::write(&p, &file).unwrap();
        let none = stem_names(&p);
        let _ = fs::remove_file(&p);
        assert_eq!((names.as_slice(), none.len()), (&["Game".to_owned(), "My mic".to_owned()][..], 0));

        let info = |n: usize| ClipInfo {
            audio: (1..=n).map(|i| AudioStream { label: format!("Audio {i}"), ..Default::default() }).collect(),
            ..Default::default()
        };
        let mut three = info(3);
        name_tracks(&mut three, &names);
        let labels: Vec<_> = three.audio.iter().map(|a| (a.label.as_str(), a.labeled_mix)).collect();
        assert_eq!(labels, [("Stereo mix", true), ("Game", false), ("My mic", false)]);
        let mut four = info(4);
        name_tracks(&mut four, &names);
        assert_eq!(four, info(4));
        for l in ["", "SoundHandler", "Audio 2", "Sound 3", "audio"] {
            assert!(no_name(l), "{l}");
        }
        for l in ["Mic", "Audio Technica", "Soundboard", "Stereo mix", "Game 2"] {
            assert!(!no_name(l), "{l}");
        }
    }
    #[test]
    fn partial_metadata_and_mixed_track_policy() {
        let meta=parse("stream|index=2|codec_type=video|width=80|height=40|avg_frame_rate=0/0\nstream|index=4|codec_type=audio|tag:handler_name=Full mix\nstream|index=5|codec_type=audio|tag:title=A\\|B\\\\C\nformat|duration=1.009999").unwrap();
        assert_eq!(meta.duration_ms, Some(1009));
        assert_eq!(meta.audio[1].label, "A|B\\C");
        assert!(meta.editor_ready());
        assert!(meta.validate_edit(100, 1009, &[]).is_ok());
        assert!(meta.validate_edit(0, 1009, &[4, 5]).is_err());
        assert!(meta.validate_edit(0, 1009, &[5, 5]).is_err());
        assert!(meta.validate_edit(0, 1010, &[4]).is_err());
        assert!(meta.validate_edit(0, 1000, &[1]).is_err());
        assert!(
            !parse("stream|index=0|codec_type=audio")
                .unwrap()
                .editor_ready()
        );
    }
    #[test]
    #[ignore = "requires FFprobe/FFmpeg; only our synthetic fixture is opened"]
    fn synthetic_multitrack() -> io::Result<()> {
        let d = std::env::temp_dir().join(format!(
            "replay-inspect-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&d)?;
        let p = d.join("fixture [clip].mp4");
        struct Fixture<'a>(&'a Path, &'a Path);
        impl Drop for Fixture<'_> {
            fn drop(&mut self) {
                let _ = fs::remove_file(self.0);
                let _ = fs::remove_dir(self.1);
            }
        }
        let _guard = Fixture(&p, &d);
        let status = crate::tools::command("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=red:size=64x40:rate=10:duration=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=400:sample_rate=48000:duration=1",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "1:a",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
                "-metadata:s:a:0",
                "handler_name=Gaming",
                "-metadata:s:a:1",
                "handler_name=Team | Chat",
                "-disposition:a:0",
                "default",
                "-disposition:a:1",
                "0",
            ])
            .arg(&p)
            .status()?;
        assert!(status.success());
        let result = inspect_clip(&p)?;
        assert!(result.editor_ready());
        assert_eq!(result.audio.len(), 2);
        assert_eq!(result.audio[0].label, "Gaming");
        assert_eq!(result.audio[1].label, "Team | Chat");
        assert_eq!((result.audio[0].index, result.audio[1].index), (1, 2));
        assert_eq!(result.audio[0].sample_rate, Some(48000));
        assert!(result.audio[0].is_default);
        let v = result.video.as_ref().unwrap();
        assert_eq!((v.width, v.height, v.fps_ratio), (64, 40, Some((10, 1))));
        assert!(result.validate_edit(100, 900, &[1]).is_ok());
        fs::write(&p, b"broken")?;
        assert!(inspect_clip(&p).is_err());
        Ok(())
    }
}
