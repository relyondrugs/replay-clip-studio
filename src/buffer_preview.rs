//! On-demand buffered preview. Decodes an existing complete replay segment in memory.
//! This is not a second screen capture and is intentionally not full-rate live video.
use crate::Segment;
use std::{
    io::{self, Read, Write},
    os::windows::process::CommandExt,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};
pub const WIDTH: usize = 480;
pub const HEIGHT: usize = 270;
const BYTES: usize = WIDTH * HEIGHT * 4;
pub fn decode(segment: Segment) -> io::Result<Vec<u8>> {
    let mut child=crate::tools::command("ffmpeg").creation_flags(0x08000000).env_remove("FFREPORT")
        .args(["-hide_banner","-nostdin","-loglevel","error","-f","mpegts","-i","pipe:0",
            "-map","0:v:0","-an","-sn","-dn","-vf","scale=480:270:force_original_aspect_ratio=decrease,pad=480:270:(ow-iw)/2:(oh-ih)/2,format=rgba",
            "-frames:v","1","-f","rawvideo","-pix_fmt","rgba","pipe:1"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("preview input unavailable"))?;
    let output = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("preview output unavailable"))?;
    let writer = thread::spawn(move || {
        let _ = input.write_all(&segment.encoded);
    });
    let reader = thread::spawn(move || {
        let mut bytes = Vec::with_capacity(BYTES);
        output.take((BYTES + 1) as u64).read_to_end(&mut bytes)?;
        Ok::<Vec<u8>, io::Error>(bytes)
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Ok(s),
            Ok(None) if start.elapsed() < Duration::from_secs(3) => {
                thread::sleep(Duration::from_millis(15))
            }
            x => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(x.err().unwrap_or_else(|| {
                    io::Error::new(io::ErrorKind::TimedOut, "preview decoder timed out.")
                }));
            }
        }
    };
    let _ = writer.join();
    let pixels = reader
        .join()
        .map_err(|_| io::Error::other("preview reader stopped."))??;
    if !status?.success() || pixels.len() != BYTES {
        return Err(io::Error::other("preview frame invalid."));
    }
    Ok(pixels)
}
