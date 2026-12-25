//! Edits that change the selected clip itself: Trim in Place and Save Mix.
//! The finished file is checked first, then swapped in with ReplaceFileW, which
//! keeps the untouched original as a second file. The caller decides what happens
//! to that original (the app moves it to the Recycle Bin); it is never deleted here.
use super::*;
use crate::clip_provenance::{self, Stem};
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt};

pub enum Rewrite {
    /// Keeps every audio track, including the mix.
    Trim { start_ms: u64, end_ms: u64 },
    /// Rebuilds the first (mixed) track from these levels. Video and the separate
    /// tracks are copied untouched.
    Mix { levels: Vec<StemLevel> },
    /// Every track with its own kept parts; see `clip_tracks`.
    Tracks(Cut),
}

/// Returns where the original now is.
pub fn rewrite_clip(source: &Path, store: &Path, what: &Rewrite) -> io::Result<PathBuf> {
    let source = source.canonicalize()?;
    let parent = source
        .parent()
        .ok_or_else(|| invalid("clip folder missing"))?;
    if !source
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("mp4"))
    {
        return Err(invalid("only MP4 clips can be changed in place"));
    }
    // Nobody can write to, rename or delete the clip while it is being read.
    let pin = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&source)
        .map_err(|e| io::Error::other(format!("The clip is in use by another program: {e}")))?;
    let input = describe(&source)?;
    let stems = clip_provenance::read_verified(store, &source).unwrap_or_default();
    let stage = Stage::create(parent)?;
    let part = stage.0.join("candidate.mp4");
    let kept: Vec<Stem> = match what {
        Rewrite::Trim { start_ms, end_ms } => {
            if *start_ms == 0 && *end_ms >= input.info.duration_ms {
                return Err(invalid("move In or Out first; the whole clip is selected"));
            }
            let all: Vec<u32> = input.info.audio.iter().map(|a| a.index).collect();
            export_inner(
                &source,
                &part,
                *start_ms,
                *end_ms,
                &all,
                &all,
                AudioMode::SeparateTracks,
                None,
                &[],
                true,
            )?;
            // The trimmed file holds the video first, then the same audio order.
            stems
                .iter()
                .filter_map(|s| {
                    let n = all.iter().position(|i| *i == s.index)?;
                    Some(Stem {
                        index: n as u32 + 1,
                        role: s.role,
                    })
                })
                .collect()
        }
        Rewrite::Mix { levels } => {
            remix(&source, &part, &input, &stems, levels)?;
            stems.clone()
        }
        // Checks its own tracks and length.
        Rewrite::Tracks(cut) => clip_tracks::render(&source, &part, &input, &stems, cut)?,
    };
    let got = describe(&part)?;
    if !matches!(what, Rewrite::Tracks(_)) && got.info.audio.len() != input.info.audio.len() {
        return Err(io::Error::other(
            "The new file did not keep every audio track. The clip was not changed.",
        ));
    }
    if !kept.is_empty() {
        clip_tracks::record(store, &part, &kept)?;
    }
    fs::OpenOptions::new().write(true).open(&part)?.sync_all()?;
    drop(pin);
    let backup = free_name(&source)?;
    replace(&source, &part, &backup)?;
    if describe(&source).is_ok_and(|d| d.info.duration_ms == got.info.duration_ms) {
        return Ok(backup);
    }
    // Put the original back over the file that did not verify.
    let bad = stage.0.join("candidate.mp4");
    match replace(&source, &backup, &bad) {
        Ok(()) => Err(io::Error::other(
            "The new file could not be verified, so the original was put back.",
        )),
        Err(e) => Err(io::Error::other(format!(
            "The new file could not be verified ({e}). The original is safe at {}",
            backup.display()
        ))),
    }
}

fn remix(
    source: &Path,
    part: &Path,
    input: &Details,
    stems: &[Stem],
    levels: &[StemLevel],
) -> io::Result<()> {
    let tracks = &input.info.audio;
    let mix = tracks.first().ok_or_else(|| invalid("no audio to mix"))?;
    if levels.is_empty()
        || levels.len() > 8
        || stems.is_empty()
        || stems.len() + 1 != tracks.len()
        || stems.iter().any(|s| s.index == mix.index)
        || levels
            .iter()
            .any(|l| !(-60..=0).contains(&l.gain_db) || !stems.iter().any(|s| s.index == l.index))
    {
        return Err(invalid("Save Mix needs a clip with separate sound tracks"));
    }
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
    .arg(source)
    .args([
        "-filter_complex",
        &gain_graph(levels, &[]),
        "-map",
        &format!("0:{}", input.video_index),
        "-map",
        "[aout]",
    ]);
    for t in &tracks[1..] {
        cmd.args(["-map", &format!("0:{}", t.index)]);
    }
    cmd.args(["-map_metadata", "-1", "-map_chapters", "-1", "-c", "copy"]);
    if let Some(v) = input.copy_timeline {
        cmd.args(["-video_track_timescale", &v.timescale.to_string()]);
    }
    cmd.args([
        "-c:a:0",
        "aac",
        "-aac_coder",
        "fast",
        "-b:a:0",
        "192k",
        "-ac:a:0",
        "2",
        "-movflags",
        "+faststart",
    ]);
    for (n, t) in tracks.iter().enumerate() {
        cmd.args([
            format!("-metadata:s:a:{n}").as_str(),
            &format!("handler_name={}", t.label),
            &format!("-disposition:a:{n}"),
            if n == 0 { "default" } else { "0" },
        ]);
    }
    run(cmd.arg(part), Duration::from_secs(600))?;
    let got = describe(part)?;
    if got.copy_timeline != input.copy_timeline
        || got.info.duration_ms.abs_diff(input.info.duration_ms) > 100
    {
        return Err(io::Error::other(
            "The copied video did not match. The clip was not changed.",
        ));
    }
    Ok(())
}

fn free_name(source: &Path) -> io::Result<PathBuf> {
    let stem = source
        .file_stem()
        .and_then(OsStr::to_str)
        .ok_or_else(|| invalid("invalid clip name"))?;
    for n in 1..100 {
        let extra = if n == 1 {
            String::new()
        } else {
            format!(" {n}")
        };
        let p = source.with_file_name(format!("{stem} (original{extra}).mp4"));
        if fs::symlink_metadata(&p).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            return Ok(p);
        }
    }
    Err(invalid("too many originals are already kept for this clip"))
}

fn replace(target: &Path, new: &Path, backup: &Path) -> io::Result<()> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReplaceFileW(
            replaced: *const u16,
            replacement: *const u16,
            backup: *const u16,
            flags: u32,
            a: *mut std::ffi::c_void,
            b: *mut std::ffi::c_void,
        ) -> i32;
    }
    let w = |p: &Path| {
        p.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    let (t, n, b) = (w(target), w(new), w(backup));
    // SAFETY: three null-terminated paths that outlive the call.
    let ok = unsafe {
        ReplaceFileW(
            t.as_ptr(),
            n.as_ptr(),
            b.as_ptr(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok != 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    Err(if backup.exists() && !target.exists() {
        io::Error::other(format!("{e}. The original is safe at {}", backup.display()))
    } else {
        io::Error::other(format!("The clip could not be replaced: {e}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip_provenance::StemRole;
    #[test]
    #[ignore = "synthetic FFmpeg integration; run with --ignored"]
    fn trim_and_mix_replace_the_clip_and_keep_the_original() -> io::Result<()> {
        let stage = Stage::create(&std::env::temp_dir())?;
        let dir = stage.0.join("clips");
        let store = stage.0.join("store");
        fs::create_dir(&dir)?;
        let clip = dir.join("Replay.mp4");
        let mut f = crate::tools::command("ffmpeg");
        f.args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=320x180:rate=60:duration=4");
        for hz in [400, 1500] {
            f.args(["-f", "lavfi", "-i"])
                .arg(format!("sine=f={hz}:sample_rate=48000:duration=4"));
        }
        f.args([
            "-filter_complex",
            "[1:a][2:a]amix=inputs=2:normalize=0[m]",
            "-map",
            "0:v",
            "-map",
            "[m]",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-metadata:s:a:0",
            "handler_name=Stereo mix",
            "-metadata:s:a:1",
            "handler_name=Game",
            "-metadata:s:a:2",
            "handler_name=Mic",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&clip);
        run(&mut f, Duration::from_secs(20))?;
        let first = fs::read(&clip)?;
        let roles = [
            Stem {
                index: 2,
                role: StemRole::Game,
            },
            Stem {
                index: 3,
                role: StemRole::Mic,
            },
        ];
        clip_provenance::write_new(&store, &clip, &roles)?;
        assert!(
            rewrite_clip(
                &clip,
                &store,
                &Rewrite::Trim {
                    start_ms: 0,
                    end_ms: 9000
                }
            )
            .is_err()
        );
        assert_eq!(fs::read(&clip)?, first);

        // Mix: only Game in the new mix, video and stems unchanged.
        let old = rewrite_clip(
            &clip,
            &store,
            &Rewrite::Mix {
                levels: vec![StemLevel {
                    index: 2,
                    gain_db: 0,
                }],
            },
        )?;
        assert_eq!(fs::read(&old)?, first);
        assert_eq!(clip_provenance::read_verified(&store, &clip)?, roles);
        let loud = |track: u32, hz: u32| -> io::Result<f64> {
            let mut c = crate::tools::command("ffmpeg");
            c.args(["-nostdin", "-v", "error", "-i"]).arg(&clip).args([
                "-map",
                &format!("0:{track}"),
                "-af",
                &format!("bandpass=f={hz}:width_type=h:w=60,astats=metadata=1:reset=0,ametadata=print:key=lavfi.astats.Overall.RMS_level:file=-"),
                "-f",
                "null",
                "-",
            ]);
            let text = run(&mut c, Duration::from_secs(20))?;
            String::from_utf8_lossy(&text)
                .lines()
                .rev()
                .find_map(|l| l.split_once("RMS_level=")?.1.parse().ok())
                .ok_or_else(|| invalid("no level"))
        };
        assert!(loud(1, 400)? > loud(1, 1500)? + 15.0);
        assert!(loud(3, 1500)? > loud(3, 400)? + 15.0);

        // Trim keeps all three tracks and their roles.
        let before = fs::read(&clip)?;
        let old2 = rewrite_clip(
            &clip,
            &store,
            &Rewrite::Trim {
                start_ms: 1000,
                end_ms: 3000,
            },
        )?;
        assert_ne!(old, old2);
        assert_eq!(fs::read(&old2)?, before);
        let info = inspect(&clip)?;
        assert!(info.duration_ms.abs_diff(2000) <= 45);
        assert_eq!(
            info.audio
                .iter()
                .map(|a| a.label.as_str())
                .collect::<Vec<_>>(),
            ["Stereo mix", "Game", "Mic"]
        );
        assert_eq!(clip_provenance::read_verified(&store, &clip)?, roles);
        // No staging folder is left behind.
        assert_eq!(fs::read_dir(&dir)?.count(), 3);
        fs::remove_dir_all(&stage.0)?;
        Ok(())
    }
}
