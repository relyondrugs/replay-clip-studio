//! Lossless VFR MP4 packaging of an admitted native H.264 snapshot, video only.
//! No decoder, encoder, command, media import or device API is used by the writer.
//! Media time zero = snapshot.start_qpc_100ns. DTS=PTS because the native ring
//! rejects B pictures. Each stts delta is the original duration in 100 ns, including
//! the last AU; stss is based on real IDR NALs. SPS/PPS bytes move into avcC, and
//! all remaining NAL payload bytes are copied, replacing Annex-B start codes by lengths.
use crate::native_replay::{NativeReplay, Snapshot};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const SCALE: u32 = 10_000_000;
const MAX_BYTES: usize = 512 * 1024 * 1024;
const MAX_UNITS: usize = 16384;
fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}

fn scan<'a>(b: &'a [u8], mut f: impl FnMut(&'a [u8]) -> io::Result<()>) -> io::Result<()> {
    let prefix = |i: usize| {
        b[i..]
            .windows(3)
            .position(|v| v == [0, 0, 1])
            .map(|p| p + i)
    };
    let mut i = prefix(0).ok_or_else(|| bad("missing Annex-B start code"))?;
    if b[..i].iter().any(|&x| x != 0) {
        return Err(bad("leading bytes before first NAL"));
    }
    loop {
        let start = i + 3;
        let next = prefix(start);
        let mut end = next.unwrap_or(b.len());
        while end > start && b[end - 1] == 0 {
            end -= 1;
        }
        if end <= start {
            return Err(bad("empty NAL"));
        }
        f(&b[start..end])?;
        match next {
            Some(k) => i = k,
            None => break,
        }
    }
    Ok(())
}

// Decode only the SPS fields defining dimensions and sample-aspect ratio. The full
// unmodified SPS (including any other VUI fields) is retained in avcC.
struct Bits {
    buf: Vec<u8>,
    p: usize,
}
impl Bits {
    fn n(&mut self, n: usize) -> Option<u32> {
        if self.p + n > self.buf.len() * 8 {
            return None;
        }
        let mut x = 0;
        for _ in 0..n {
            x = (x << 1) | u32::from((self.buf[self.p / 8] >> (7 - self.p % 8)) & 1);
            self.p += 1;
        }
        Some(x)
    }
    fn ue(&mut self) -> Option<u32> {
        let mut z = 0;
        while self.n(1)? == 0 {
            z += 1;
            if z > 30 {
                return None;
            }
        }
        Some((1u32 << z) - 1 + self.n(z)?)
    }
    fn se(&mut self) -> Option<i32> {
        let v = self.ue()?;
        Some(if v % 2 == 0 {
            -((v / 2) as i32)
        } else {
            ((v + 1) / 2) as i32
        })
    }
}
struct Format {
    w: u16,
    h: u16,
    sar: Option<(u16, u16)>,
}
fn format(sps: &[u8]) -> Option<Format> {
    let mut buf = vec![];
    let mut zeros = 0;
    for &v in sps.get(1..)? {
        if zeros == 2 && v == 3 {
            zeros = 0;
            continue;
        }
        buf.push(v);
        zeros = if v == 0 { (zeros + 1).min(2) } else { 0 };
    }
    let mut b = Bits { buf, p: 0 };
    let profile = b.n(8)?;
    b.n(16)?;
    b.ue()?;
    if profile == 100 {
        if b.ue()? != 1 || b.ue()? != 0 || b.ue()? != 0 {
            return None;
        }
        b.n(1)?;
        if b.n(1)? != 0 {
            for i in 0..8 {
                if b.n(1)? != 0 {
                    let (mut last, mut next) = (8, 8);
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if next != 0 {
                            let d = b.se()?;
                            if !(-128..=127).contains(&d) {
                                return None;
                            }
                            next = (last + d + 256) % 256;
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    } else if !matches!(profile, 66 | 77) {
        return None;
    }
    b.ue()?;
    match b.ue()? {
        0 => {
            b.ue()?;
        }
        1 => {
            b.n(1)?;
            b.se()?;
            b.se()?;
            let n = b.ue()?;
            if n > 255 {
                return None;
            }
            for _ in 0..n {
                b.se()?;
            }
        }
        2 => (),
        _ => return None,
    }
    b.ue()?;
    b.n(1)?;
    let cols = b.ue()?.checked_add(1)?;
    let rows = b.ue()?.checked_add(1)?;
    if b.n(1)? != 1 {
        return None;
    }
    b.n(1)?;
    let mut crop = [0u32; 4];
    if b.n(1)? != 0 {
        for c in &mut crop {
            *c = b.ue()?;
        }
    }
    let w = u16::try_from(
        cols.checked_mul(16)?
            .checked_sub(crop[0].checked_add(crop[1])?.checked_mul(2)?)?,
    )
    .ok()?;
    let h = u16::try_from(
        rows.checked_mul(16)?
            .checked_sub(crop[2].checked_add(crop[3])?.checked_mul(2)?)?,
    )
    .ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    let sar = if b.n(1)? != 0 && b.n(1)? != 0 {
        const RATIOS: [(u16, u16); 17] = [
            (0, 0),
            (1, 1),
            (12, 11),
            (10, 11),
            (16, 11),
            (40, 33),
            (24, 11),
            (20, 11),
            (32, 11),
            (80, 33),
            (18, 11),
            (15, 11),
            (64, 33),
            (160, 99),
            (4, 3),
            (3, 2),
            (2, 1),
        ];
        match b.n(8)? {
            0 => None,
            255 => {
                let x = b.n(16)? as u16;
                let y = b.n(16)? as u16;
                if x == 0 || y == 0 {
                    return None;
                }
                Some((x, y))
            }
            n => Some(*RATIOS.get(n as usize)?),
        }
    } else {
        None
    };
    Some(Format { w, h, sar })
}

type B = Vec<u8>;
fn u16be(b: &mut B, v: u16) {
    b.extend(v.to_be_bytes())
}
fn u32be(b: &mut B, v: u32) {
    b.extend(v.to_be_bytes())
}
fn u64be(b: &mut B, v: u64) {
    b.extend(v.to_be_bytes())
}
// Only used for bounded header tables, never for mdat.
fn atom(tag: &[u8; 4], p: B) -> B {
    let mut v = Vec::with_capacity(8 + p.len());
    u32be(&mut v, (p.len() + 8) as u32);
    v.extend(tag);
    v.extend(p);
    v
}
fn full(tag: &[u8; 4], vf: u32, p: B) -> B {
    let mut v = vf.to_be_bytes().to_vec();
    v.extend(p);
    atom(tag, v)
}
fn matrix(b: &mut B) {
    for x in [0x00010000, 0, 0, 0, 0x00010000, 0, 0, 0, 0x40000000] {
        u32be(b, x)
    }
}
fn clock(b: &mut B, d: u64) {
    b.extend([0; 16]);
    u32be(b, SCALE);
    u64be(b, d)
}
fn ftyp() -> B {
    let mut p = b"isom".to_vec();
    u32be(&mut p, 0x200);
    p.extend(b"isomiso6avc1mp41");
    atom(b"ftyp", p)
}
struct Sample {
    size: u32,
    delta: u32,
    key: bool,
}
struct Plan {
    sps: B,
    pps: B,
    fmt: Format,
    samples: Vec<Sample>,
    total: u32,
    duration: u64,
}
fn plan(s: &Snapshot) -> io::Result<Plan> {
    if s.bytes == 0 || s.bytes > MAX_BYTES || s.units.is_empty() || s.units.len() > MAX_UNITS {
        return Err(bad("snapshot exceeds mux bounds or is empty"));
    }
    let duration = s
        .end_qpc_100ns
        .checked_sub(s.start_qpc_100ns)
        .filter(|d| *d > 0)
        .ok_or_else(|| bad("invalid snapshot range"))?;
    // Snapshot fields are public: do not trust a forged byte budget, times or parameter sets.
    let mut verify = NativeReplay::new(s.generation, duration, s.bytes)
        .map_err(|_| bad("invalid snapshot configuration"))?;
    let (mut sps, mut pps, mut total) = (Vec::new(), Vec::new(), 0u32);
    let mut samples = Vec::with_capacity(s.units.len());
    for au in &s.units {
        verify
            .push(au.clone())
            .map_err(|e| bad(&format!("AU admission failed: {e:?}")))?;
        let (mut key, mut n) = (false, 0u32);
        scan(&au.annex_b, |nal| {
            match nal[0] & 31 {
                7 => {
                    if sps.is_empty() {
                        sps.extend(nal)
                    } else if sps != nal {
                        return Err(bad("SPS changed"));
                    }
                }
                8 => {
                    if pps.is_empty() {
                        pps.extend(nal)
                    } else if pps != nal {
                        return Err(bad("PPS changed"));
                    }
                }
                ty => {
                    key |= ty == 5;
                    n = n
                        .checked_add(4 + u32::try_from(nal.len()).map_err(|_| bad("oversize NAL"))?)
                        .ok_or_else(|| bad("oversize sample"))?;
                }
            }
            Ok(())
        })?;
        if n == 0 {
            return Err(bad("empty video sample"));
        }
        total = total.checked_add(n).ok_or_else(|| bad("oversize mdat"))?;
        samples.push(Sample {
            size: n,
            delta: u32::try_from(au.duration_100ns)
                .map_err(|_| bad("sample duration exceeds MP4 bound"))?,
            key,
        });
    }
    if verify.unit_count() != s.units.len()
        || verify.bytes() != s.bytes
        || verify.bounds() != Some((s.start_qpc_100ns, s.end_qpc_100ns))
        || !samples[0].key
    {
        return Err(bad("snapshot interval, count or byte length mismatch"));
    }
    let fmt = format(&sps).ok_or_else(|| bad("unsupported H.264 SPS dimensions or aspect"))?;
    Ok(Plan {
        sps,
        pps,
        fmt,
        samples,
        total,
        duration,
    })
}
fn avc1(p: &Plan) -> B {
    let mut avcc = vec![1, p.sps[1], p.sps[2], p.sps[3], 0xff, 0xe1];
    u16be(&mut avcc, p.sps.len() as u16);
    avcc.extend(&p.sps);
    avcc.push(1);
    u16be(&mut avcc, p.pps.len() as u16);
    avcc.extend(&p.pps);
    if p.sps[1] == 100 {
        avcc.extend([0xfd, 0xf8, 0xf8, 0]);
    }
    let mut v = vec![0; 6];
    u16be(&mut v, 1);
    v.extend([0; 16]);
    u16be(&mut v, p.fmt.w);
    u16be(&mut v, p.fmt.h);
    u32be(&mut v, 72 << 16);
    u32be(&mut v, 72 << 16);
    u32be(&mut v, 0);
    u16be(&mut v, 1);
    v.extend([0; 32]);
    u16be(&mut v, 0x18);
    u16be(&mut v, 0xffff);
    v.extend(atom(b"avcC", avcc));
    if let Some((x, y)) = p.fmt.sar {
        let mut a = vec![];
        u32be(&mut a, x as u32);
        u32be(&mut a, y as u32);
        v.extend(atom(b"pasp", a));
    }
    atom(b"avc1", v)
}
fn moov(p: &Plan, chunk: u32) -> io::Result<B> {
    let (mut mv, mut tk, mut md, mut hd) = (vec![], vec![], vec![], vec![]);
    clock(&mut mv, p.duration);
    u32be(&mut mv, 1 << 16);
    u16be(&mut mv, 1 << 8);
    mv.extend([0; 10]);
    matrix(&mut mv);
    mv.extend([0; 24]);
    u32be(&mut mv, 2);
    tk.extend([0; 16]);
    u32be(&mut tk, 1);
    u32be(&mut tk, 0);
    u64be(&mut tk, p.duration);
    tk.extend([0; 16]);
    matrix(&mut tk);
    let (xn, xd) = p.fmt.sar.unwrap_or((1, 1));
    let display_w = u64::from(p.fmt.w) * 65536 * u64::from(xn) / u64::from(xd);
    u32be(
        &mut tk,
        u32::try_from(display_w).map_err(|_| bad("display width outside MP4 track bound"))?,
    );
    u32be(&mut tk, (p.fmt.h as u32) << 16);
    clock(&mut md, p.duration);
    u16be(&mut md, 0x55c4);
    u16be(&mut md, 0);
    hd.extend([0; 4]);
    hd.extend(b"vide");
    hd.extend([0; 12]);
    hd.extend(b"Video\0");
    let mut dref = vec![];
    u32be(&mut dref, 1);
    dref.extend(full(b"url ", 1, vec![]));
    let mut stsd = vec![];
    u32be(&mut stsd, 1);
    stsd.extend(avc1(p));
    let mut runs: Vec<(u32, u32)> = vec![];
    let mut keys = vec![];
    let mut stsz = vec![];
    u32be(&mut stsz, 0);
    u32be(&mut stsz, p.samples.len() as u32);
    for (i, s) in p.samples.iter().enumerate() {
        if let Some(v) = runs.last_mut().filter(|v| v.1 == s.delta) {
            v.0 += 1;
        } else {
            runs.push((1, s.delta));
        }
        if s.key {
            keys.push((i + 1) as u32);
        }
        u32be(&mut stsz, s.size);
    }
    let mut stts = vec![];
    u32be(&mut stts, runs.len() as u32);
    for (n, d) in runs {
        u32be(&mut stts, n);
        u32be(&mut stts, d);
    }
    let mut stss = vec![];
    u32be(&mut stss, keys.len() as u32);
    for k in keys {
        u32be(&mut stss, k);
    }
    let mut stsc = vec![];
    for x in [1, 1, p.samples.len() as u32, 1] {
        u32be(&mut stsc, x);
    }
    let mut stco = vec![];
    u32be(&mut stco, 1);
    u32be(&mut stco, chunk);
    let stbl = atom(
        b"stbl",
        [
            full(b"stsd", 0, stsd),
            full(b"stts", 0, stts),
            full(b"stss", 0, stss),
            full(b"stsc", 0, stsc),
            full(b"stsz", 0, stsz),
            full(b"stco", 0, stco),
        ]
        .concat(),
    );
    let minf = atom(
        b"minf",
        [
            full(b"vmhd", 1, vec![0; 8]),
            atom(b"dinf", full(b"dref", 0, dref)),
            stbl,
        ]
        .concat(),
    );
    let mdia = atom(
        b"mdia",
        [full(b"mdhd", 1 << 24, md), full(b"hdlr", 0, hd), minf].concat(),
    );
    let trak = atom(b"trak", [full(b"tkhd", (1 << 24) | 7, tk), mdia].concat());
    Ok(atom(b"moov", [full(b"mvhd", 1 << 24, mv), trak].concat()))
}

static COUNTER: AtomicU64 = AtomicU64::new(0);
struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn stage(parent: &Path) -> io::Result<(Stage, File)> {
    for _ in 0..64 {
        let p = parent.join(format!(
            ".native-mux-{}-{}.part",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        match OpenOptions::new().create_new(true).write(true).open(&p) {
            Ok(f) => return Ok((Stage(p), f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "staging names unavailable",
    ))
}
fn publish(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileW(src: *const u16, dst: *const u16) -> i32;
        }
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let a = wide(src);
        let b = wide(dst);
        if unsafe { MoveFileW(a.as_ptr(), b.as_ptr()) } == 0 {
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

/// Package an immutable snapshot as a NEW, fast-start MP4 with no audio; use the
/// matching absolute [start_qpc_100ns,end_qpc_100ns) for independent audio stems.
pub fn write_new(snapshot: &Snapshot, destination: &Path) -> io::Result<()> {
    let name = destination
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| bad("missing filename"))?;
    if !destination
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|x| x.eq_ignore_ascii_case("mp4"))
        || name.contains([':', '/', '\\'])
        || name.chars().any(char::is_control)
    {
        return Err(bad("choose a new MP4 filename"));
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let dest = parent.join(name);
    match fs::symlink_metadata(&dest) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "will not replace existing destination",
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    let p = plan(snapshot)?;
    let head = ftyp();
    let first = moov(&p, 0)?.len() + head.len() + 8;
    let moov = moov(
        &p,
        u32::try_from(first).map_err(|_| bad("oversize MP4 header"))?,
    )?;
    let (stage, f) = stage(&parent)?;
    {
        let mut w = BufWriter::with_capacity(128 * 1024, f);
        w.write_all(&head)?;
        w.write_all(&moov)?;
        w.write_all(
            &p.total
                .checked_add(8)
                .ok_or_else(|| bad("oversize data"))?
                .to_be_bytes(),
        )?;
        w.write_all(b"mdat")?;
        for au in &snapshot.units {
            scan(&au.annex_b, |nal| {
                if !matches!(nal[0] & 31, 7 | 8) {
                    w.write_all(&(nal.len() as u32).to_be_bytes())?;
                    w.write_all(nal)?;
                }
                Ok(())
            })?;
        }
        w.flush()?;
        w.get_ref().sync_all()?;
    }
    publish(&stage.0, &dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_replay::AccessUnit;
    use std::{collections::BTreeMap, process::Command, sync::Arc};
    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            for f in ["reference.h264", "new.mp4", "invalid.mp4"] {
                let _ = fs::remove_file(self.0.join(f));
            }
            let _ = fs::remove_dir(&self.0);
        }
    }
    fn cmd(c: &mut Command) -> io::Result<String> {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        let o = c.env_remove("FFREPORT").output()?;
        if !o.status.success() {
            return Err(io::Error::other(
                String::from_utf8_lossy(&o.stderr).into_owned(),
            ));
        }
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    }
    fn decode(path: &Path) -> io::Result<Vec<String>> {
        let s = cmd(crate::tools::command("ffmpeg")
            .args(["-nostdin", "-v", "error", "-xerror", "-threads", "1", "-i"])
            .arg(path)
            .args([
                "-map",
                "0:v:0",
                "-fps_mode",
                "passthrough",
                "-f",
                "framemd5",
                "pipe:1",
            ]))?;
        Ok(s.lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
            .collect())
    }
    #[test]
    fn mismatched_snapshot_rejected_before_file_write() {
        let s = Snapshot {
            generation: 1,
            start_qpc_100ns: 10,
            end_qpc_100ns: 11,
            units: vec![],
            bytes: 128,
        };
        assert!(plan(&s).is_err());
    }
    #[test]
    #[ignore = "requires FFmpeg/ffprobe; generates tiny test patterns, never opens devices"]
    fn synthetic_vfr_matches_original_frames_and_all_times() -> io::Result<()> {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp =
            Dir(std::env::temp_dir().join(format!("rcs-vfr-fixture-{}-{ns}", std::process::id())));
        fs::create_dir(&tmp.0)?;
        let source = tmp.0.join("reference.h264");
        let out = tmp.0.join("new.mp4");
        let invalid = tmp.0.join("invalid.mp4");
        cmd(crate::tools::command("ffmpeg")
            .args([
                "-nostdin",
                "-n",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=96x64:rate=10:duration=0.6",
                "-frames:v",
                "6",
                "-c:v",
                "libx264",
                "-threads:v",
                "1",
                "-profile:v",
                "high",
                "-pix_fmt",
                "yuv420p",
                "-g",
                "3",
                "-keyint_min",
                "3",
                "-sc_threshold",
                "0",
                "-bf",
                "0",
                "-x264-params",
                "aud=1:repeat-headers=1",
                "-f",
                "h264",
            ])
            .arg(&source))?;
        let raw = fs::read(&source)?;
        let mut aus = Vec::<Vec<u8>>::new();
        scan(&raw, |nal| {
            if nal[0] & 31 == 9 {
                aus.push(vec![]);
            }
            let cur = aus.last_mut().ok_or_else(|| bad("fixture missing AUD"))?;
            cur.extend([0, 0, 0, 1]);
            cur.extend(nal);
            Ok(())
        })?;
        let deltas = [166_667u64, 380_111, 150_123, 299_909, 177_770, 401_099];
        assert_eq!(aus.len(), deltas.len());
        let mut ring = NativeReplay::new(2, 5_000_000, 2_000_000).unwrap();
        let origin = 41_012_345_679u64;
        let mut start = origin;
        for (au, dt) in aus.into_iter().zip(deltas) {
            ring.push(AccessUnit {
                generation: 2,
                capture_qpc_100ns: start,
                presentation_qpc_100ns: start,
                duration_100ns: dt,
                annex_b: Arc::from(au),
            })
            .map_err(|e| bad(&format!("fixture not admitted: {e:?}")))?;
            start += dt;
        }
        let mut s = ring.snapshot(5_000_000).unwrap();
        write_new(&s, &out)?;
        let st = cmd(crate::tools::command("ffprobe")
            .args([
                "-v",
                "error",
                "-count_frames",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=codec_name,width,height,time_base,duration_ts,nb_read_frames",
                "-of",
                "default=noprint_wrappers=1",
            ])
            .arg(&out))?;
        for v in [
            "codec_name=h264",
            "width=96",
            "height=64",
            "time_base=1/10000000",
            "nb_read_frames=6",
        ] {
            assert!(st.lines().any(|l| l == v), "{st}");
        }
        assert!(
            st.lines()
                .any(|l| l == format!("duration_ts={}", start - origin))
        );
        let packets = cmd(crate::tools::command("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_packets",
                "-show_entries",
                "packet=pts,dts,duration,flags",
                "-of",
                "compact=p=0:nk=0",
            ])
            .arg(&out))?;
        let lines = packets.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), deltas.len());
        let mut t = 0;
        for (i, (line, delta)) in lines.iter().zip(deltas).enumerate() {
            let m: BTreeMap<_, _> = line.split('|').filter_map(|v| v.split_once('=')).collect();
            for k in ["pts", "dts"] {
                assert_eq!(m[k].parse::<u64>().unwrap(), t, "{line}");
            }
            assert_eq!(m["duration"].parse::<u64>().unwrap(), delta);
            assert_eq!(m["flags"].contains('K'), i == 0 || i == 3);
            t += delta;
        }
        let h = decode(&source)?;
        assert_eq!(h.len(), 6);
        assert!(h.windows(2).any(|w| w[0] != w[1]));
        assert_eq!(h, decode(&out)?);
        let before = fs::read(&out)?;
        assert!(write_new(&s, &out).is_err());
        assert_eq!(before, fs::read(&out)?);
        s.end_qpc_100ns += 1;
        assert!(write_new(&s, &invalid).is_err());
        assert!(!invalid.exists());
        Ok(())
    }
}
