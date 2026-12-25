//! Explicit integration smokes. Only the LIVE test opens the fixed owned HWND.
//! Both modes generate PCM in memory on three independent real AudioSession workers.
//! Neither mode opens any Windows audio endpoint, microphone, or render stream.
//!   cargo test --locked --offline --lib owned_smoke::archived_owned_av -- --ignored --nocapture
//!   cargo test --locked --offline --lib owned_smoke::live_owned_av -- --ignored --nocapture
use super::*;
use crate::{
    audio_devices::{AudioDevice, AudioFlow},
    audio_plan::AudioPlan,
    audio_session::{AudioSelection, TestPackets},
    clip_inspect,
    clip_provenance::{self, Stem, StemRole},
    wasapi_capture::{AudioFormat, AudioPacket},
    window_identity::PinnedWindowIdentity,
    window_targets::WindowTarget,
};
use std::{
    ffi::c_void,
    fs,
    io::{Read, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Child, Command, Stdio},
    time::{Instant, SystemTime, UNIX_EPOCH},
};
const RATE: u64 = 48_000;
const TICKS: u64 = 10_000_000;
const HZ: [u64; 3] = [997, 1601, 2141];
const LABELS: [&str; 3] = ["Game", "Chat", "Mic"];
const CYCLE: u64 = 28_800;
const PREFIX: &str = "ReplayPrivateAvSmoke-";
const CHILD: &str = "bound_sibling_test.exe";
const HELPER: &str = "replay-window-broker.exe";
const STAGE_KEY: &str = "REPLAY_AV_OWNED_TEST_STAGE";
fn ensure(ok: bool, msg: impl Into<String>) -> R<()> {
    if ok { Ok(()) } else { Err(msg.into()) }
}
fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn project_bin(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(name)
}
fn quiet(path: impl AsRef<Path>) -> Command {
    let mut c = Command::new(path.as_ref());
    c.creation_flags(0x08000000);
    c
}
struct Temp(PathBuf);
impl Temp {
    fn create() -> R<Self> {
        let p = std::env::temp_dir().join(format!(
            "{PREFIX}{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(fail)?
                .as_nanos()
        ));
        fs::create_dir(&p).map_err(fail)?;
        Ok(Self(p))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        // Only files under directories created exclusively for this run. Never recurse.
        for sub in ["clips", "proof"] {
            let dir = self.0.join(sub);
            if let Ok(files) = fs::read_dir(&dir) {
                for f in files.flatten() {
                    if f.file_type().is_ok_and(|t| t.is_file()) {
                        let _ = fs::remove_file(f.path());
                    }
                }
            }
            let _ = fs::remove_dir(dir);
        }
        for n in ["owned-av-qa.exe", HELPER] {
            let _ = fs::remove_file(self.0.join(n));
        }
        let _ = fs::remove_dir(&self.0);
    }
}
fn wait(mut ok: impl FnMut() -> bool, seconds: u64, msg: &str) -> R<()> {
    let until = Instant::now() + Duration::from_secs(seconds);
    while !ok() {
        ensure(Instant::now() < until, msg)?;
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}
fn grid(q: u64) -> u64 {
    ((u128::from(q) * u128::from(RATE) + u128::from(TICKS / 2)) / u128::from(TICKS)) as u64
}
fn stamp(f: u64) -> u64 {
    ((u128::from(f) * u128::from(TICKS) + u128::from(RATE / 2)) / u128::from(RATE)) as u64
}
fn pulse(n: u64, i: usize) -> bool {
    (n + CYCLE - i as u64 * 3840) % CYCLE < 12_000
}
fn tone(n: u64, i: usize) -> i16 {
    if !pulse(n, i) {
        return 0;
    }
    ((std::f64::consts::TAU * (n % RATE) as f64 * HZ[i] as f64 / RATE as f64).sin() * 8500.).round()
        as i16
}
fn generated(sel: &AudioSelection) -> R<TestPackets> {
    let i = LABELS
        .iter()
        .position(|&n| n == sel.label)
        .ok_or("unexpected generated source")?;
    ensure(
        sel.device.id == format!("generated-only-{i}"),
        "not a generated route; refusing",
    )?;
    let zero = grid(crate::native_broker::qpc_now().map_err(fail)?);
    let mut cursor = zero;
    Ok((
        AudioFormat {
            sample_rate: RATE as u32,
            channels: 1,
            channel_mask: 0,
        },
        Box::new(move || {
            let end = cursor + 480;
            if end > grid(crate::native_broker::qpc_now().map_err(fail)?) {
                return Ok(None);
            }
            let n = cursor;
            cursor = end;
            Ok(Some(AudioPacket {
                qpc_100ns: Some(stamp(n)),
                frames: 480,
                device_frame: n - zero,
                discontinuity: false,
                silent: false,
                samples: (n..end).map(|x| tone(x, i)).collect(),
            }))
        }),
    ))
}
#[derive(Default, Clone)]
struct Receipt {
    start: u64,
    end: u64,
    pts: Vec<(u64, u64)>,
}
struct Observed {
    audio: NativeAudioBinding,
    record: Arc<Mutex<Receipt>>,
}
impl Audio for Observed {
    fn meters(&self) -> Option<AudioMeters> {
        self.audio.meters()
    }
    fn generation(&self) -> u64 {
        self.audio.generation()
    }
    fn status(&self) -> R<()> {
        self.audio.status()
    }
    fn stop(&self) {
        self.audio.stop()
    }
    fn prepare_save(&self, v: Snapshot, p: &Path, s: &Path) -> R<SaveJob> {
        let r = Receipt {
            start: v.start_qpc_100ns,
            end: v.end_qpc_100ns,
            pts: v
                .units
                .iter()
                .map(|u| {
                    (
                        u.presentation_qpc_100ns - v.start_qpc_100ns,
                        u.duration_100ns,
                    )
                })
                .collect(),
        };
        let job = Audio::prepare_save(&self.audio, v, p, s)?;
        *self.record.lock().unwrap() = r;
        Ok(job)
    }
}
fn exercise(v: Arc<dyn Video>, tmp: &Path) -> R<()> {
    wait(
        || v.phase() == BrokerPhase::Bound,
        5,
        "owned video never bound",
    )?;
    let devices: Vec<_> = LABELS
        .iter()
        .enumerate()
        .map(|(i, n)| AudioDevice {
            id: format!("generated-only-{i}"),
            name: format!("Synthetic {n}"),
            flow: if i == 2 {
                AudioFlow::Capture
            } else {
                AudioFlow::Render
            },
        })
        .collect();
    let mut plan = AudioPlan::default();
    for (d, label) in devices.iter().zip(LABELS) {
        plan.add(d, label)?
    }
    let prepared = plan.prepare(&devices, NativeAvRuntime::audio_history_ms(15)?, 12 << 20)?;
    let (pending, cancel) = FrozenAudioArm::freeze(v.id(), prepared)?.into_pending();
    let record = Arc::new(Mutex::new(Receipt::default()));
    let note = record.clone();
    let d = ReplayDispatch::new(|| {});
    let clips = tmp.join("clips");
    let proof = tmp.join("proof");
    let rt = NativeAvRuntime::start(v, cancel, 15, &d, clips.clone(), proof.clone(), move || {
        Ok(Arc::new(Observed {
            audio: pending.arm_generated(generated)?,
            record: note,
        }))
    })?;
    let mut seen = [false; 3];
    wait(
        || {
            if let Some(m) = rt.meters() {
                for (row, i) in m.read().iter().zip(0..3) {
                    if row.label.as_ref() == LABELS[i]
                        && row.health == crate::audio_session::MeterHealth::Signal
                        && row.peak_dbfs.is_some_and(|db| db > -13.0 && db < -10.0)
                    {
                        seen[i] = true
                    }
                }
            }
            (rt.ready_ms() >= 1250 && seen.iter().all(|x| *x))
                || matches!(rt.phase(), AvPhase::Ended(_) | AvPhase::Stopping(_))
        },
        9,
        "did not get 1.25s of owned video",
    )?;
    ensure(
        rt.ready_ms() >= 1250,
        format!("not ready: {:?}", rt.phase()),
    )?;
    rt.request_save()?;
    let mut notice = None;
    wait(
        || {
            notice = d.drain().into_iter().next();
            notice.is_some()
        },
        15,
        "no save receipt",
    )?;
    let saved = notice.unwrap()?;
    ensure(
        saved.warnings.is_empty(),
        format!("save warnings: {:?}", saved.warnings),
    )?;
    let meters = rt.meters().ok_or("no detached meters during smoke")?;
    rt.stop();
    ensure(
        meters
            .read()
            .iter()
            .all(|r| r.health == crate::audio_session::MeterHealth::Ended && r.peak_dbfs.is_none()),
        "meters continued after Stop",
    )?;
    wait(|| rt.cleanup_complete(), 6, "owned session not cleaned")?;
    ensure(
        rt.request_save().is_err(),
        "stopped generation admitted another clip",
    )?;
    let note = record.lock().unwrap().clone();
    let out = saved.path;
    ensure(
        out.parent().unwrap().canonicalize().map_err(fail)?
            == clips.canonicalize().map_err(fail)?,
        "unexpected export path",
    )?;
    let verified = clip_provenance::open_verified(&proof, &out).map_err(fail)?;
    ensure(
        verified.stems()
            == [
                Stem {
                    index: 1,
                    role: StemRole::Other,
                },
                Stem {
                    index: 2,
                    role: StemRole::Other,
                },
                Stem {
                    index: 3,
                    role: StemRole::Mic,
                },
            ],
        "sidecar missing or mislabeled",
    )?;
    let info = clip_inspect::inspect_clip(&out).map_err(fail)?;
    ensure(
        info.audio.len() == 3
            && info.audio.iter().enumerate().all(|(i, a)| {
                a.index == i as u32 + 1
                    && a.label == LABELS[i]
                    && a.channels == Some(1)
                    && a.sample_rate == Some(48000)
                    && a.codec == "aac"
            }),
        format!("bad muxed streams: {:?}", info.audio),
    )?;
    let vid = info.video.ok_or("missing video")?;
    ensure(
        vid.width == 160 && vid.height == 96 && vid.codec == "h264",
        "not the owned 160x96 H.264 card",
    )?;
    let tb = media(
        "ffprobe",
        &out,
        &[
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=time_base",
            "-of",
            "csv=p=0",
        ],
    )?;
    ensure(
        String::from_utf8(tb).map_err(fail)?.trim() == "1/10000000",
        "wrong video timebase",
    )?;
    let timing = String::from_utf8(media(
        "ffprobe",
        &out,
        &[
            "-select_streams",
            "v:0",
            "-show_packets",
            "-show_entries",
            "packet=pts,dts,duration",
            "-of",
            "csv=p=0",
        ],
    )?)
    .map_err(fail)?;
    ensure(
        timing
            .lines()
            .eq(note.pts.iter().map(|(t, d)| format!("{t},{t},{d}"))),
        "mux changed native video timestamps/durations",
    )?;
    let mut err = Vec::new();
    for i in 0..3 {
        let bytes = media(
            "ffmpeg",
            &out,
            &[
                "-map",
                &format!("0:a:{i}"),
                "-vn",
                "-ac",
                "1",
                "-ar",
                "48000",
                "-c:a",
                "pcm_s16le",
                "-f",
                "s16le",
                "pipe:1",
            ],
        )?;
        ensure(bytes.len().is_multiple_of(2), "truncated decoded PCM")?;
        let pcm: Vec<i16> = bytes
            .chunks_exact(2)
            .map(|x| i16::from_le_bytes([x[0], x[1]]))
            .collect();
        err.push(assess(
            &pcm,
            grid(note.start),
            grid(note.end) - grid(note.start),
            i,
        )?);
    }
    println!(
        "PASS: real Save/mux/sidecar; {} owned frames, QPC duration {} ms; separate generated Game/Chat/Mic. Worst decoded envelope-onset errors (ms): {err:?}",
        note.pts.len(),
        (note.end - note.start) / 10000
    );
    Ok(())
}
fn media(tool: &str, p: &Path, args: &[&str]) -> R<Vec<u8>> {
    let mut c = quiet(tool);
    c.stdin(Stdio::null()).env_remove("FFREPORT").args([
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-f",
        "mov",
        "-enable_drefs",
        "0",
    ]);
    if tool == "ffmpeg" {
        c.args(["-nostdin", "-xerror"]);
    }
    let o = c.arg("-i").arg(p).args(args).output().map_err(fail)?;
    ensure(
        o.status.success(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )?;
    Ok(o.stdout)
}
// Validate AAC by measuring each expected absolute-QPC onset AND its frequency;
// merely checking track tags or aggregate duration would miss swapped/drifting stems.
fn assess(samples: &[i16], start: u64, count: u64, i: usize) -> R<f64> {
    ensure(
        (samples.len() as u64).abs_diff(count) <= 1024,
        format!(
            "{}: audio duration differs by more than one AAC packet",
            LABELS[i]
        ),
    )?;
    let n = (count as usize).min(samples.len());
    let rms =
        |s: &[i16]| (s.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / s.len() as f64).sqrt();
    let mut worst = 0f64;
    let mut seen = 0;
    for j in 1000..n.saturating_sub(4800) {
        if !pulse(start + j as u64, i) || pulse(start + j as u64 - 1, i) {
            continue;
        }
        let a = j - 960;
        let cross = (a..j + 961)
            .step_by(48)
            .find(|&k| rms(&samples[k..k + 48]) >= 2200.)
            .ok_or_else(|| format!("{} missing QPC-timed tone onset", LABELS[i]))?;
        worst = worst.max(cross.abs_diff(j) as f64 / 48.);
        let win = &samples[j + 1200..j + 3600];
        let amp = |hz: u64| {
            let mut z = (0., 0.);
            for (k, &v) in win.iter().enumerate() {
                let phase = std::f64::consts::TAU * k as f64 * hz as f64 / RATE as f64;
                let w =
                    0.5 - 0.5 * (std::f64::consts::TAU * k as f64 / (win.len() - 1) as f64).cos();
                z.0 += w * f64::from(v) * phase.cos();
                z.1 += w * f64::from(v) * phase.sin()
            }
            z.0.hypot(z.1) * 4. / win.len() as f64
        };
        let own = amp(HZ[i]);
        ensure(
            own > 4000.,
            format!("{} missing/wrong frequency", LABELS[i]),
        )?;
        for (k, &hz) in HZ.iter().enumerate() {
            if k != i {
                ensure(amp(hz) / own < 0.02, "unexpected foreign source tone")?
            }
        }
        seen += 1;
    }
    ensure(
        seen >= 1 && worst <= 12.,
        format!("{}: no valid pulse or onset offset {worst} ms", LABELS[i]),
    )?;
    Ok(worst)
}
#[test]
fn pure_detector_rejects_swaps_and_delay() {
    let n = 80_000;
    let start = 12_000;
    let x: Vec<_> = (start..start + n).map(|v| tone(v, 0)).collect();
    assert!(assess(&x, start, n, 0).is_ok());
    assert!(assess(&x, start, n, 1).is_err());
    assert!(assess(&x, start + 960, n, 0).is_err());
}

struct Archive {
    encoded: Snapshot,
    phase: Mutex<BrokerPhase>,
    open: Arc<AtomicBool>,
    handler: Mutex<Option<Handler>>,
    start: AtomicU64,
}
impl Archive {
    fn load() -> R<Self> {
        use crate::{
            native_replay::NativeReplay,
            native_stream::{SelectedEnd, SelectedIdentity, SelectedRecord, SelectedStream},
        };
        let id = SelectedIdentity {
            source_pid: 18176,
            source_hwnd: 10552858,
            source_creation_filetime: 134423993665262379,
            producer_pid: 7184,
            generation: 202,
        };
        // Exactly one known owned color-card file; no arbitrary file or PID argument.
        let mut stream = SelectedStream::open(
            io::BufReader::new(
                fs::File::open(project_bin("bound-sibling-v2-7184-569965460689.rclp"))
                    .map_err(fail)?,
            ),
            id,
        )
        .map_err(fail)?;
        let mut ring =
            NativeReplay::new(id.generation, 15 * TICKS, 64 << 20).map_err(|e| format!("{e:?}"))?;
        loop {
            match stream.next_record().map_err(fail)? {
                SelectedRecord::Unit(u) => ring.push(u).map_err(|e| format!("{e:?}"))?,
                SelectedRecord::End(end) => {
                    ensure(
                        end == SelectedEnd::RequestedStop,
                        "invalid owned archive terminator",
                    )?;
                    break;
                }
            }
        }
        let encoded = ring
            .snapshot_for(id.generation, 15 * TICKS)
            .map_err(|e| format!("{e:?}"))?;
        ensure(encoded.units.len() == 52, "wrong archived fixture")?;
        Ok(Self {
            encoded,
            phase: Mutex::new(BrokerPhase::Bound),
            open: Arc::new(AtomicBool::new(true)),
            handler: Mutex::new(None),
            start: AtomicU64::new(0),
        })
    }
}
impl Video for Archive {
    fn id(&self) -> u64 {
        self.encoded.generation
    }
    fn seconds(&self) -> u32 {
        15
    }
    fn phase(&self) -> BrokerPhase {
        *self.phase.lock().unwrap()
    }
    fn guard(&self) -> Check {
        let b = self.open.clone();
        Arc::new(move || b.load(Ordering::Acquire))
    }
    fn click_qpc(&self) -> R<u64> {
        crate::native_broker::qpc_now().map_err(fail)
    }
    fn terminal(&self, h: Handler) -> R<()> {
        let mut g = self.handler.lock().unwrap();
        ensure(g.is_none(), "already bound")?;
        *g = Some(h);
        Ok(())
    }
    fn arm(&self) -> R<()> {
        let mut g = self.phase.lock().unwrap();
        ensure(*g == BrokerPhase::Bound, "bad fake arm")?;
        self.start.store(self.click_qpc()?, Ordering::Release);
        *g = BrokerPhase::Streaming;
        Ok(())
    }
    fn stop(&self) {
        self.open.store(false, Ordering::Release);
        *self.phase.lock().unwrap() = BrokerPhase::Ended(Termination::Stopped);
        let f = self.handler.lock().unwrap().take();
        if let Some(f) = f {
            f(Termination::Stopped)
        }
    }
    fn snapshot(&self, g: u64, _: u64) -> R<Snapshot> {
        ensure(
            g == self.id() && self.phase() == BrokerPhase::Streaming,
            "archive not active",
        )?;
        let start = self.start.load(Ordering::Acquire);
        let old = self.encoded.start_qpc_100ns;
        let mut s = self.encoded.clone();
        s.start_qpc_100ns = start;
        s.end_qpc_100ns = start + (s.end_qpc_100ns - old);
        for u in &mut s.units {
            u.capture_qpc_100ns = start + (u.capture_qpc_100ns - old);
            u.presentation_qpc_100ns = start + (u.presentation_qpc_100ns - old);
        }
        Ok(s)
    }
    fn ready_ms(&self) -> u64 {
        let duration = self.encoded.end_qpc_100ns - self.encoded.start_qpc_100ns;
        let age = self
            .click_qpc()
            .unwrap_or(0)
            .saturating_sub(self.start.load(Ordering::Acquire));
        // Wait until all archived AUs have actually occurred on the rebased test clock.
        if age > duration + 200_000 {
            duration / 10000
        } else {
            0
        }
    }
    fn reaped(&self) -> bool {
        !self.open.load(Ordering::Acquire)
    }
}
#[test]
#[ignore = "requires fixed owned RCLP archive, ffmpeg, and ffprobe; NEVER activates capture or audio devices"]
fn archived_owned_av() {
    let tmp = Temp::create().unwrap();
    let v = Arc::new(Archive::load().unwrap());
    exercise(v, &tmp.0).unwrap();
}
#[repr(C)]
#[derive(Default)]
struct Ft {
    lo: u32,
    hi: u32,
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetProcessTimes(
        h: *mut c_void,
        created: *mut Ft,
        exited: *mut Ft,
        kernel: *mut Ft,
        user: *mut Ft,
    ) -> i32;
}
#[link(name = "user32")]
unsafe extern "system" {
    fn GetWindowThreadProcessId(win: *mut c_void, pid: *mut u32) -> u32;
}
struct Owned(Child);
impl Owned {
    fn open() -> R<Self> {
        Ok(Self(
            quiet(project_bin(CHILD))
                .arg("--owned-child")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(fail)?,
        ))
    }
    fn target(&mut self) -> R<WindowTarget> {
        // Sole input is our held child's own HWND pipe and independently held process handle.
        let mut bytes = [0; 8];
        let mut out = self.0.stdout.take().ok_or("no fixture pipe")?;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        thread::spawn(move || {
            let read = out.read_exact(&mut bytes).map(|_| bytes);
            let _ = tx.send(read);
        });
        let bytes = rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(fail)?
            .map_err(fail)?;
        let hwnd = usize::try_from(u64::from_le_bytes(bytes)).map_err(fail)?;
        let (mut pid, mut birth, mut e, mut k, mut u) = (
            0,
            Ft::default(),
            Ft::default(),
            Ft::default(),
            Ft::default(),
        );
        ensure(
            unsafe { GetWindowThreadProcessId(hwnd as *mut c_void, &mut pid) } != 0
                && pid == self.0.id()
                && hwnd != 0,
            "foreign source HWND",
        )?;
        ensure(
            unsafe { GetProcessTimes(self.0.as_raw_handle(), &mut birth, &mut e, &mut k, &mut u) }
                != 0,
            "could not verify owned process handle",
        )?;
        let t = WindowTarget {
            hwnd,
            pid,
            title: "Owned fixture color card".into(),
        };
        let pin = PinnedWindowIdentity::pin(&t).map_err(fail)?;
        ensure(
            pin.creation_filetime() == (u64::from(birth.hi) << 32 | u64::from(birth.lo))
                && pin.pid() == pid
                && pin.hwnd() == hwnd,
            "fixture identity changed",
        )?;
        Ok(t)
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        if let Some(mut stdin) = self.0.stdin.take() {
            let _ = stdin.write_all(b"X");
        }
        if wait(
            || self.0.try_wait().is_ok_and(|s| s.is_some()),
            1,
            "child still present",
        )
        .is_err()
        {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}
#[test]
#[ignore = "OPT-IN live capture ONLY the project's own generated 160x96 sibling HWND; no display/camera/mic/audio endpoint; wait for idle GPU"]
fn live_owned_av() {
    if let Ok(parent_hint) = std::env::var(STAGE_KEY) {
        let stage = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap();
        assert_eq!(Path::new(&parent_hint).canonicalize().unwrap(), stage);
        assert_eq!(
            stage.parent(),
            Some(std::env::temp_dir().canonicalize().unwrap().as_path())
        );
        assert!(
            stage
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(PREFIX)
        );
        assert_eq!(
            fs::read(project_bin(HELPER)).unwrap(),
            fs::read(stage.join(HELPER)).unwrap()
        );
        let mut child = Owned::open().unwrap();
        let t = child.target().unwrap();
        let broker = Arc::new(NativeBroker::bind_selected_with_seconds(&t, 15).unwrap());
        exercise(broker, &stage).unwrap();
        return;
    }
    // Production broker resolves the helper relative to its own executable. Stage
    // the copy of THIS test executable with a matched sibling, never place it in the app.
    let tmp = Temp::create().unwrap();
    let host = tmp.0.join("owned-av-qa.exe");
    fs::copy(std::env::current_exe().unwrap(), &host).unwrap();
    fs::copy(project_bin(HELPER), tmp.0.join(HELPER)).unwrap();
    let output = quiet(host)
        .env(STAGE_KEY, &tmp.0)
        .current_dir(&tmp.0)
        .stdin(Stdio::null())
        .args([
            "--ignored",
            "--exact",
            "native_av_runtime::owned_smoke::live_owned_av",
            "--nocapture",
        ])
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&output.stdout);
    print!("{out}");
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success() && out.contains("PASS: real Save/mux/sidecar"),
        "staged live AV test failed"
    );
}
