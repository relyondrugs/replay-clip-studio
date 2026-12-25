//! Shared experimental process-loopback driver. Never active unless expressly selected and armed.
//! Windows process loopback captures the selected process tree's render audio, not
//! one browser tab and not an endpoint. There is no exclude/default/mic fallback.
//! Pin on user selection, then explicitly arm on a dedicated MTA worker.
//! The only OS-backed test activates an interface on its own silent child;
//! it does NOT initialize/start a stream or read audio. Synthetic tests cover packets.
#![cfg(windows)]
use std::{
    marker::PhantomData,
    mem::{ManuallyDrop, size_of},
    os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{FILETIME, HANDLE, WAIT_TIMEOUT},
        Media::Audio::*,
        System::{
            Com::{
                BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
                StructuredStorage::{
                    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
                },
            },
            Threading::{
                CreateEventW, GetProcessId, GetProcessTimes, OpenProcess,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
            },
            Variant::VT_BLOB,
        },
    },
    core::{IUnknown, Interface, Ref, implement},
};
type R<T> = Result<T, String>;
pub const SAMPLE_RATE: u32 = 44_100;
pub const CHANNELS: u16 = 2;
// 128K frames / 512KiB per owned packet maximum; actual device packets are smaller.
const MAX_FRAMES: u32 = 128 * 1024;
fn msg(e: windows::core::Error) -> String {
    e.to_string()
}
fn valid_pid(pid: u32) -> R<()> {
    if pid <= 4 || pid == std::process::id() {
        Err("choose an explicit application, not System or this clipper".into())
    } else {
        Ok(())
    }
}
fn matches_identity(expected: AppIdentity, actual: AppIdentity, running: bool) -> R<()> {
    if !running || expected != actual {
        return Err("selected process exited or its identity changed; choose it again".into());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppIdentity {
    pub pid: u32,
    pub created_filetime: u64,
}
pub struct PinnedApp {
    handle: OwnedHandle,
    identity: AppIdentity,
}
impl PinnedApp {
    /// Metadata only. Call at the user's actual process-selection gesture, not by name.
    pub fn at_selection(pid: u32) -> R<Self> {
        valid_pid(pid)?;
        let h = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )
        }
        .map_err(msg)?;
        let handle = unsafe { OwnedHandle::from_raw_handle(h.0) };
        let (mut created, mut exited, mut kernel, mut user) = Default::default();
        unsafe { GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user) }
            .map_err(msg)?;
        let FILETIME {
            dwLowDateTime: lo,
            dwHighDateTime: hi,
        } = created;
        let identity = AppIdentity {
            pid,
            created_filetime: (u64::from(hi) << 32) | u64::from(lo),
        };
        let result = Self { handle, identity };
        result.alive()?;
        Ok(result)
    }
    /// Restoring a stale PID alone is forbidden. Never auto-refresh a failed identity.
    pub fn pin_expected(expected: AppIdentity) -> R<Self> {
        let pinned = Self::at_selection(expected.pid)?;
        matches_identity(expected, pinned.identity, true)?;
        Ok(pinned)
    }
    pub fn identity(&self) -> AppIdentity {
        self.identity
    }
    pub fn alive(&self) -> R<()> {
        let h = HANDLE(self.handle.as_raw_handle());
        if unsafe { GetProcessId(h) } != self.identity.pid
            || unsafe { WaitForSingleObject(h, 0) } != WAIT_TIMEOUT
        {
            return Err("selected application has exited or is inaccessible; no fallback".into());
        }
        Ok(())
    }
}

struct Apartment(PhantomData<Rc<()>>);
impl Apartment {
    fn enter() -> R<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(msg)?;
        Ok(Self(PhantomData))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

struct Args {
    // The held process handle prevents PID reuse even on a late completion.
    _target: Arc<PinnedApp>,
    _blob: Box<AUDIOCLIENT_ACTIVATION_PARAMS>,
    // windows-rs automatically PropVariantClear()s a normal PROPVARIANT. This BLOB is borrowed.
    prop: ManuallyDrop<PROPVARIANT>,
}
impl Args {
    fn for_target(target: Arc<PinnedApp>) -> Self {
        let mut blob = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: target.identity.pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        });
        let prop = PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                            pBlobData: (&raw mut *blob).cast(),
                        },
                    },
                }),
            },
        };
        Self {
            _target: target,
            _blob: blob,
            prop: ManuallyDrop::new(prop),
        }
    }
}
// PROPVARIANT only borrows the boxed payload; no mutation, VariantClear, or moving
// that allocation after construction. All participants use immutable Arc references.
unsafe impl Send for Args {}
unsafe impl Sync for Args {}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Done {
    signal: mpsc::SyncSender<()>,
    _args: Arc<Args>,
}
impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(
        &self,
        _: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        // No callback ever starts audio, including callbacks after cancellation/timeout.
        let _ = self.signal.try_send(());
        Ok(())
    }
}

pub type StopRequested = Arc<dyn Fn() -> bool + Send + Sync>;
fn check_cancel(cancel: &dyn Fn() -> bool) -> R<()> {
    if cancel() {
        Err("application capture cancelled".into())
    } else {
        Ok(())
    }
}
fn activate_client(target: Arc<PinnedApp>, cancel: &dyn Fn() -> bool) -> R<IAudioClient> {
    check_cancel(cancel)?;
    target.alive()?;
    let args = Arc::new(Args::for_target(target.clone()));
    let (tx, rx) = mpsc::sync_channel(1);
    let callback: IActivateAudioInterfaceCompletionHandler = Done {
        signal: tx,
        _args: args.clone(),
    }
    .into();
    let op = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*args.prop),
            &callback,
        )
    }
    .map_err(msg)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        check_cancel(cancel)?;
        target.alive()?;
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(()) => break,
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
            _ => return Err("process-loopback activation timed out or disconnected".into()),
        }
    }
    check_cancel(cancel)?;
    target.alive()?;
    let mut activation = windows::core::HRESULT(-1);
    let mut object: Option<IUnknown> = None;
    unsafe { op.GetActivateResult(&mut activation, &mut object) }.map_err(msg)?;
    activation.ok().map_err(msg)?;
    object
        .ok_or("activation yielded no audio interface")?
        .cast::<IAudioClient>()
        .map_err(msg)
}
#[derive(Debug)]
pub struct Packet {
    pub samples: Vec<i16>,
    pub frames: u32,
    pub qpc_100ns: Option<u64>,
    pub device_frame: u64,
    pub silent: bool,
    pub discontinuity: bool,
}
fn packet_shape(n: u32, flags: u32, qpc: u64) -> R<(usize, Option<u64>, bool, bool)> {
    if n > MAX_FRAMES {
        return Err("process audio packet exceeds size limit".into());
    }
    Ok((
        n as usize * CHANNELS as usize,
        (flags & 4 == 0).then_some(qpc),
        flags & 2 != 0,
        flags & 1 != 0,
    ))
}
/// No internal audio history, no retries on a new target. Keep/destroy on its owning thread.
pub struct ProcessCapture {
    active: Option<Active>,
    cancel: StopRequested,
}
struct Active {
    cap: IAudioCaptureClient,
    client: IAudioClient,
    ready: OwnedHandle,
    target: Arc<PinnedApp>,
    started: bool,
    _apt: Apartment,
}
impl Drop for Active {
    fn drop(&mut self) {
        if self.started {
            let _ = unsafe { self.client.Stop() };
        }
    }
}
impl ProcessCapture {
    /// Compatibility entry point for the isolated fixture only.
    pub fn start(target: PinnedApp, cancel: Arc<AtomicBool>) -> R<Self> {
        let mut cap = Self::prepare(
            Arc::new(target),
            Arc::new(move || cancel.load(Ordering::Acquire)),
        )?;
        cap.begin()?;
        Ok(cap)
    }
    /// Prepare on the worker without Start; the owner may enforce an all-routes barrier.
    pub fn prepare(target: Arc<PinnedApp>, cancel: StopRequested) -> R<Self> {
        check_cancel(&*cancel)?;
        let apt = Apartment::enter()?;
        // Scope order: on any setup failure, release the client before closing its bound event.
        let event = unsafe { CreateEventW(None, false, false, None) }.map_err(msg)?;
        let ready = unsafe { OwnedHandle::from_raw_handle(event.0) };
        let client = activate_client(target.clone(), &*cancel)?;
        // The process-loopback virtual interface need not support GetMixFormat.
        // Microsoft's sample uses fixed shared-mode 44.1k stereo PCM16 with auto-conversion.
        let fmt = WAVEFORMATEX {
            wFormatTag: 1,
            nChannels: CHANNELS,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM;
        check_cancel(&*cancel)?;
        target.alive()?;
        unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, &fmt, None) }
            .map_err(msg)?;
        unsafe { client.SetEventHandle(event) }.map_err(msg)?;
        let cap = unsafe { client.GetService::<IAudioCaptureClient>() }.map_err(msg)?;
        check_cancel(&*cancel)?;
        target.alive()?;
        let state = Self {
            active: Some(Active {
                cap,
                client,
                ready,
                started: false,
                target,
                _apt: apt,
            }),
            cancel,
        };
        // No caller sees an active object after a cancellation or root-process exit.
        check_cancel(&*state.cancel)?;
        state.active.as_ref().unwrap().target.alive()?;
        Ok(state)
    }
    /// Begin only once every requested route in the session has prepared.
    pub fn begin(&mut self) -> R<()> {
        check_cancel(&*self.cancel)?;
        let s = self.active.as_mut().ok_or("process capture stopped")?;
        s.target.alive()?;
        if s.started {
            return Err("process stream already started".into());
        }
        unsafe { s.client.Start() }.map_err(msg)?;
        s.started = true;
        check_cancel(&*self.cancel)?;
        s.target.alive()
    }
    /// Handles only for a borrowed native wait. The process must take precedence
    /// over ready audio when multiple handles signal; never follow a replacement.
    pub fn wait_handles(&self) -> R<(BorrowedHandle<'_>, BorrowedHandle<'_>)> {
        let s = self.active.as_ref().ok_or("process capture stopped")?;
        Ok((s.target.handle.as_handle(), s.ready.as_handle()))
    }
    /// Fixture convenience. For multi-route sessions use read_for_worker to allow
    /// the coordinator to revoke admission BEFORE a device Stop/Drop may block.
    pub fn try_read(&mut self) -> R<Option<Packet>> {
        let result = self.read_for_worker(&mut Vec::new());
        if result.is_err() {
            self.stop();
        }
        result
    }
    pub fn read_for_worker(&mut self, scratch: &mut Vec<i16>) -> R<Option<Packet>> {
        check_cancel(&*self.cancel)?;
        let s = self.active.as_ref().ok_or("process capture stopped")?;
        if !s.started {
            return Err("process stream not started".into());
        }
        s.target.alive()?;
        if unsafe { s.cap.GetNextPacketSize() }.map_err(msg)? == 0 {
            return Ok(None);
        }
        let (mut bytes, mut frames, mut flags, mut pos, mut qpc) =
            (core::ptr::null_mut(), 0, 0, 0, 0);
        unsafe {
            s.cap.GetBuffer(
                &mut bytes,
                &mut frames,
                &mut flags,
                Some(&mut pos),
                Some(&mut qpc),
            )
        }
        .map_err(msg)?;
        if frames == 0 {
            return Ok(None);
        } // AUDCLNT_S_BUFFER_EMPTY: nothing acquired
        let data = (|| {
            let (count, stamp, silent, discontinuity) = packet_shape(frames, flags, qpc)?;
            let mut pcm = std::mem::take(scratch);
            pcm.clear();
            pcm.try_reserve_exact(count)
                .map_err(|_| "PCM allocation failed")?;
            if silent {
                pcm.resize(count, 0)
            } else {
                if bytes.is_null() {
                    return Err("non-silent process packet has null data".into());
                }
                let native = unsafe { std::slice::from_raw_parts(bytes, count * 2) };
                pcm.extend(
                    native
                        .chunks_exact(2)
                        .map(|v| i16::from_le_bytes([v[0], v[1]])),
                );
            }
            Ok(Some(Packet {
                samples: pcm,
                frames,
                qpc_100ns: stamp,
                device_frame: pos,
                silent,
                discontinuity,
            }))
        })();
        unsafe { s.cap.ReleaseBuffer(frames) }.map_err(msg)?;
        check_cancel(&*self.cancel)?;
        s.target.alive()?;
        data
    }
    pub fn stop(&mut self) {
        self.active.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_pid_reuse_and_exit() {
        let target = AppIdentity {
            pid: 100,
            created_filetime: 21,
        };
        assert!(matches_identity(target, target, true).is_ok());
        assert!(
            matches_identity(
                target,
                AppIdentity {
                    created_filetime: 22,
                    ..target
                },
                true
            )
            .is_err()
        );
        assert!(matches_identity(target, target, false).is_err());
        assert!(valid_pid(0).is_err());
        assert!(valid_pid(std::process::id()).is_err())
    }
    #[test]
    fn qpc_silence_and_cap() {
        assert_eq!(packet_shape(2, 0, 4).unwrap(), (4, Some(4), false, false));
        assert_eq!(packet_shape(2, 7, 4).unwrap(), (4, None, true, true));
        assert!(packet_shape(u32::MAX, 0, 0).is_err());
        assert!(check_cancel(&|| true).is_err());
    }
    #[test]
    #[ignore = "owned child only; awaits parent stdin or pipe EOF"]
    fn silent_fixture_child() {
        use std::io::Read;
        let _ = std::io::stdin().read(&mut [0u8; 1]);
    }
    #[test]
    #[ignore = "explicit native activation-only proof; never starts or reads a stream"]
    fn owned_silent_child_activation() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        struct Fixture(std::process::Child);
        impl Drop for Fixture {
            fn drop(&mut self) {
                if let Some(mut io) = self.0.stdin.take() {
                    let _ = io.write_all(b"x");
                }
                let _ = self.0.wait();
            }
        }
        let child = Fixture(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::silent_fixture_child",
                    "--ignored",
                    "--quiet",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let _apt = Apartment::enter().unwrap();
        let pin = PinnedApp::at_selection(child.0.id()).unwrap();
        let stale = AppIdentity {
            created_filetime: pin.identity.created_filetime + 1,
            ..pin.identity
        };
        assert!(PinnedApp::pin_expected(stale).is_err());
        let client = activate_client(Arc::new(pin), &|| false).unwrap();
        drop(client); // zero IAudioClient::Initialize / Start / GetBuffer calls
    }
}
