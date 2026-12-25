//! User-armed capture of one exact Windows Core Audio endpoint. No default fallback.
//! Create, drain, and drop on the same dedicated thread; never call start for discovery.
//! Render loopback means *all* applications routed to that endpoint, not one application.
//! Reads do not wait. The normal session polls; the native-event-audio experiment
//! wakes on a device-ready or Stop event. An undrained device can lose packets.
//! No disk writes or internal PCM history. Clip storage belongs to the caller.
use crate::audio_devices::AudioFlow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
    /// WAVEFORMATEXTENSIBLE speaker mask; 0 means not supplied.
    pub channel_mask: u32,
}

#[derive(Debug)]
pub struct AudioPacket {
    /// Native sample rate and layout, signed interleaved PCM16.
    pub samples: Vec<i16>,
    pub frames: u32,
    /// First frame's system QPC in 100ns units (not a raw counter tick or a video PTS).
    /// None when WASAPI flags the timestamp as unreliable.
    pub qpc_100ns: Option<u64>,
    /// First frame offset in this device stream only, not comparable across devices.
    pub device_frame: u64,
    pub discontinuity: bool,
    pub silent: bool,
}

const MAX_SAMPLES: usize = 256 * 1024;
// Typical 48 kHz stereo packets are 960 samples/10 ms. Limit steady scratch to
// 16 KiB per armed route: a large driver packet must never permanently grow it.
const MAX_RECYCLED_SAMPLES: usize = 8 * 1024;

impl AudioPacket {
    pub(crate) fn recycle(self, scratch: &mut Vec<i16>) {
        let mut samples = self.samples;
        if samples.capacity() <= MAX_RECYCLED_SAMPLES {
            samples.clear();
            *scratch = samples;
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sample {
    Unsigned8,
    Signed16,
    Signed24,
    Signed32,
    Float32,
}
impl Sample {
    fn width(self) -> usize {
        match self {
            Self::Unsigned8 => 1,
            Self::Signed16 => 2,
            Self::Signed24 => 3,
            Self::Signed32 | Self::Float32 => 4,
        }
    }
}
#[derive(Clone, Copy)]
struct Mix {
    fmt: AudioFormat,
    sample: Sample,
}

fn parse_mix(b: &[u8]) -> Result<Mix, String> {
    if b.len() < 18 {
        return Err("truncated WAVEFORMATEX".into());
    }
    let short = |n: usize| u16::from_le_bytes([b[n], b[n + 1]]);
    let word = |n: usize| u32::from_le_bytes([b[n], b[n + 1], b[n + 2], b[n + 3]]);
    let mut tag = u32::from(short(0));
    let channels = short(2);
    let sample_rate = word(4);
    let stride = short(12);
    let bits = short(14);
    let mut channel_mask = 0;
    let mut valid_bits = bits;
    if tag == 0xfffe {
        if b.len() < 40 || short(16) < 22 {
            return Err("truncated WAVEFORMATEXTENSIBLE".into());
        }
        // PCM and IEEE float share this exact KSDATAFORMAT subtype GUID tail.
        if b[28..40] != [0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71] {
            return Err("unsupported audio subtype GUID".into());
        }
        tag = word(24);
        channel_mask = word(20);
        valid_bits = short(18);
    }
    let sample = match (tag, bits) {
        (1, 8) => Sample::Unsigned8,
        (1, 16) => Sample::Signed16,
        (1, 24) => Sample::Signed24,
        (1, 32) => Sample::Signed32,
        (3, 32) => Sample::Float32,
        _ => return Err(format!("unsupported WASAPI mix tag {tag}, {bits} bits")),
    };
    if channels == 0
        || channels > 32
        || !(8_000..=384_000).contains(&sample_rate)
        || usize::from(stride) != usize::from(channels) * sample.width()
        || valid_bits == 0
        || valid_bits > bits
        || (sample == Sample::Float32 && valid_bits != 32)
        || (channel_mask != 0 && channel_mask.count_ones() != u32::from(channels))
    {
        return Err("unsupported or inconsistent endpoint mix layout".into());
    }
    Ok(Mix {
        sample,
        fmt: AudioFormat {
            sample_rate,
            channels,
            channel_mask,
        },
    })
}

fn sample_count(frames: u32, channels: u16) -> Result<usize, String> {
    let count = (frames as usize)
        .checked_mul(channels as usize)
        .ok_or("packet too large")?;
    if count > MAX_SAMPLES {
        return Err("audio packet exceeded memory cap".into());
    }
    Ok(count)
}
#[cfg(test)]
fn decode(fmt: Sample, count: usize, src: Option<&[u8]>) -> Result<Vec<i16>, String> {
    decode_reusing(fmt, count, src, &mut Vec::new())
}

fn decode_reusing(
    fmt: Sample,
    count: usize,
    src: Option<&[u8]>,
    out: &mut Vec<i16>,
) -> Result<Vec<i16>, String> {
    if count > MAX_SAMPLES {
        return Err("audio packet exceeded memory cap".into());
    }
    if src.is_some_and(|b| b.len() != count * fmt.width()) {
        return Err("wrong packet byte count".into());
    }
    out.clear();
    if count > out.capacity() {
        out.try_reserve_exact(count)
            .map_err(|_| "cannot reserve audio packet")?;
    }
    let Some(bytes) = src else {
        out.resize(count, 0);
        return Ok(std::mem::take(out));
    };
    for x in bytes.chunks_exact(fmt.width()) {
        // Native PCM valid bits in extensible formats are left-aligned in the container.
        let v = match fmt {
            Sample::Unsigned8 => (i16::from(x[0]) - 128) << 8,
            Sample::Signed16 => i16::from_le_bytes([x[0], x[1]]),
            Sample::Signed24 => i16::from_le_bytes([x[1], x[2]]),
            Sample::Signed32 => i16::from_le_bytes([x[2], x[3]]),
            Sample::Float32 => {
                let f = f32::from_le_bytes([x[0], x[1], x[2], x[3]]);
                if f.is_finite() {
                    (f.clamp(-1.0, 1.0) * 32768.0).round() as i16
                } else {
                    0
                }
            }
        };
        out.push(v);
    }
    Ok(std::mem::take(out))
}
fn metadata(qpc: u64, flags: u32) -> (Option<u64>, bool, bool) {
    (
        (flags & 4 == 0).then_some(qpc),
        flags & 1 != 0,
        flags & 2 != 0,
    )
}
fn endpoint_text(id: &str) -> Result<Vec<u16>, String> {
    if id.trim().is_empty() || id.as_bytes().contains(&0) || id.len() > 16_384 {
        return Err("an explicit, valid endpoint ID is required".into());
    }
    Ok(id.encode_utf16().chain(Some(0)).collect())
}

/// This handle is intentionally thread-affine and cannot be sent to another worker.
pub struct EndpointCapture {
    #[cfg(windows)]
    native: Option<win::Stream>,
    fmt: AudioFormat,
}
impl EndpointCapture {
    /// Starts capture only on the exact named endpoint, after validating its flow.
    pub fn start(id: &str, flow: AudioFlow) -> Result<Self, String> {
        let mut device = Self::prepare(id, flow, || Ok(()))?;
        device.begin()?;
        Ok(device)
    }
    /// Configure the explicitly selected device without starting its audio engine.
    pub(crate) fn prepare(
        id: &str,
        flow: AudioFlow,
        check: impl Fn() -> Result<(), String>,
    ) -> Result<Self, String> {
        Self::prepare_with_event(id, flow, std::ptr::null_mut(), check)
    }
    #[cfg(feature = "native-event-audio")]
    pub(crate) fn prepare_event(
        id: &str,
        flow: AudioFlow,
        event: &std::os::windows::io::OwnedHandle,
        check: impl Fn() -> Result<(), String>,
    ) -> Result<Self, String> {
        use std::os::windows::io::AsRawHandle;
        Self::prepare_with_event(id, flow, event.as_raw_handle(), check)
    }
    fn prepare_with_event(
        id: &str,
        flow: AudioFlow,
        event: *mut std::ffi::c_void,
        check: impl Fn() -> Result<(), String>,
    ) -> Result<Self, String> {
        check()?;
        let wide = endpoint_text(id)?;
        #[cfg(windows)]
        {
            let (stream, fmt) = win::Stream::prepare(&wide, flow, event, check)?;
            Ok(Self {
                native: Some(stream),
                fmt,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (wide, flow, event);
            Err("WASAPI requires Windows".into())
        }
    }
    pub(crate) fn begin(&mut self) -> Result<(), String> {
        #[cfg(windows)]
        {
            self.native.as_mut().ok_or("capture is stopped")?.begin()
        }
        #[cfg(not(windows))]
        {
            Err("WASAPI requires Windows".into())
        }
    }
    pub fn format(&self) -> AudioFormat {
        self.fmt
    }
    /// One packet, None if idle. Any read error closes the stream rather than switching devices.
    pub fn try_read(&mut self) -> Result<Option<AudioPacket>, String> {
        self.try_read_reusing(&mut Vec::new())
    }
    // Native replay workers return ownership of the preceding packet's scratch
    // only after the ring and meters finish with it. None leaves it in place.
    pub(crate) fn try_read_reusing(
        &mut self,
        scratch: &mut Vec<i16>,
    ) -> Result<Option<AudioPacket>, String> {
        #[cfg(windows)]
        {
            let result = self.read_for_worker(scratch);
            if result.is_err() {
                self.stop()
            }
            result
        }
        #[cfg(not(windows))]
        {
            let _ = scratch;
            Err("WASAPI requires Windows".into())
        }
    }
    // Session worker owns the stream. On error it first revokes admission and
    // signals sibling waits, then drops the device. No COM work during revocation.
    #[cfg(windows)]
    pub(crate) fn read_for_worker(
        &mut self,
        scratch: &mut Vec<i16>,
    ) -> Result<Option<AudioPacket>, String> {
        self.native
            .as_mut()
            .ok_or("capture is stopped")?
            .read(scratch)
    }
    pub fn stop(&mut self) {
        #[cfg(windows)]
        {
            self.native.take();
        }
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::{
        ffi::c_void,
        marker::PhantomData,
        ptr::{NonNull, null, null_mut},
        rc::Rc,
        slice,
    };
    type Raw = *mut c_void;
    type Hr = i32;
    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    const CLSID: Guid = Guid(
        0xbcde0395,
        0xe52f,
        0x467c,
        [0x8e, 0x3d, 0xc4, 0x57, 0x92, 0x91, 0x69, 0x2e],
    );
    const ENUM: Guid = Guid(
        0xa95664d2,
        0x9614,
        0x4f35,
        [0xa7, 0x46, 0xde, 0x8d, 0xb6, 0x36, 0x17, 0xe6],
    );
    const ENDPOINT: Guid = Guid(
        0x1be09788,
        0x6894,
        0x4089,
        [0x85, 0x86, 0x9a, 0x2a, 0x6c, 0x26, 0x5a, 0xc5],
    );
    const CLIENT: Guid = Guid(
        0x1cb9ad4c,
        0xdbfa,
        0x4c32,
        [0xb1, 0x78, 0xc2, 0xf5, 0x68, 0xa7, 0x03, 0xb2],
    );
    const CAPTURE: Guid = Guid(
        0xc8adbd64,
        0xe71e,
        0x48a0,
        [0xa4, 0xde, 0x18, 0x5c, 0x39, 0x5c, 0xd3, 0x17],
    );
    #[repr(C)]
    struct Unknown {
        query: unsafe extern "system" fn(Raw, *const Guid, *mut Raw) -> Hr,
        _add: usize,
        release: unsafe extern "system" fn(Raw) -> u32,
    }
    #[repr(C)]
    struct Enumerator {
        _base: Unknown,
        _enum: usize,
        _unused_default: usize,
        get: unsafe extern "system" fn(Raw, *const u16, *mut Raw) -> Hr,
    }
    #[repr(C)]
    struct Device {
        base: Unknown,
        activate: unsafe extern "system" fn(Raw, *const Guid, u32, *const c_void, *mut Raw) -> Hr,
    }
    #[repr(C)]
    struct Endpoint {
        _base: Unknown,
        flow: unsafe extern "system" fn(Raw, *mut i32) -> Hr,
    }
    #[repr(C)]
    struct Client {
        _base: Unknown,
        initialize:
            unsafe extern "system" fn(Raw, i32, u32, i64, i64, *const u8, *const Guid) -> Hr,
        _size: usize,
        _latency: usize,
        _padding: usize,
        _supported: usize,
        mix: unsafe extern "system" fn(Raw, *mut *mut u8) -> Hr,
        _period: usize,
        start: unsafe extern "system" fn(Raw) -> Hr,
        stop: unsafe extern "system" fn(Raw) -> Hr,
        _reset: usize,
        set_event: unsafe extern "system" fn(Raw, Raw) -> Hr,
        service: unsafe extern "system" fn(Raw, *const Guid, *mut Raw) -> Hr,
    }
    #[repr(C)]
    struct Capture {
        _base: Unknown,
        buffer: unsafe extern "system" fn(
            Raw,
            *mut *mut u8,
            *mut u32,
            *mut u32,
            *mut u64,
            *mut u64,
        ) -> Hr,
        release_buffer: unsafe extern "system" fn(Raw, u32) -> Hr,
        next: unsafe extern "system" fn(Raw, *mut u32) -> Hr,
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: Raw, flags: u32) -> Hr;
        fn CoUninitialize();
        fn CoCreateInstance(
            clsid: *const Guid,
            outer: Raw,
            ctx: u32,
            iid: *const Guid,
            obj: *mut Raw,
        ) -> Hr;
        fn CoTaskMemFree(p: Raw);
    }
    fn ok(hr: Hr, ctx: &str) -> Result<(), String> {
        if hr < 0 {
            Err(format!("{ctx}: HRESULT 0x{:08X}", hr as u32))
        } else {
            Ok(())
        }
    }
    struct Apartment(bool, PhantomData<Rc<()>>);
    impl Apartment {
        fn enter() -> Result<Self, String> {
            let hr = unsafe { CoInitializeEx(null_mut(), 2) };
            if hr as u32 == 0x80010106 {
                return Ok(Self(false, PhantomData));
            }
            ok(hr, "CoInitializeEx")?;
            Ok(Self(true, PhantomData))
        }
    }
    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() }
            }
        }
    }
    struct Com<V>(NonNull<c_void>, PhantomData<V>);
    impl<V> Com<V> {
        fn get(ctx: &str, f: impl FnOnce(*mut Raw) -> Hr) -> Result<Self, String> {
            let mut p = null_mut();
            ok(f(&mut p), ctx)?;
            NonNull::new(p)
                .map(|p| Self(p, PhantomData))
                .ok_or_else(|| format!("{ctx} returned null"))
        }
        fn raw(&self) -> Raw {
            self.0.as_ptr()
        }
        fn vt(&self) -> &V {
            unsafe { &**self.raw().cast::<*const V>() }
        }
    }
    impl<V> Drop for Com<V> {
        fn drop(&mut self) {
            unsafe {
                let vt = &**self.raw().cast::<*const Unknown>();
                (vt.release)(self.raw());
            }
        }
    }
    struct MixMemory(*mut u8);
    impl Drop for MixMemory {
        fn drop(&mut self) {
            unsafe { CoTaskMemFree(self.0.cast()) }
        }
    }
    pub(super) struct Stream {
        cap: Com<Capture>,
        client: Com<Client>,
        mix: Mix,
        _apartment: Apartment,
        started: bool,
    }
    impl Stream {
        pub(super) fn prepare(
            id: &[u16],
            flow: AudioFlow,
            event: Raw,
            check: impl Fn() -> Result<(), String>,
        ) -> Result<(Self, AudioFormat), String> {
            let apt = Apartment::enter()?;
            let en = Com::<Enumerator>::get("MMDeviceEnumerator", |p| unsafe {
                CoCreateInstance(&CLSID, null_mut(), 1, &ENUM, p)
            })?;
            check()?;
            let dev = Com::<Device>::get("GetDevice(selected endpoint)", |p| unsafe {
                (en.vt().get)(en.raw(), id.as_ptr(), p)
            })?;
            let endpoint = Com::<Endpoint>::get("QueryInterface(IMMEndpoint)", |p| unsafe {
                (dev.vt().base.query)(dev.raw(), &ENDPOINT, p)
            })?;
            let mut actual = -1;
            ok(
                unsafe { (endpoint.vt().flow)(endpoint.raw(), &mut actual) },
                "GetDataFlow",
            )?;
            let (want, flags) = match flow {
                AudioFlow::Render => (0, 0x0002_0000),
                AudioFlow::Capture => (1, 0),
            };
            if want != actual {
                return Err("selected device has a different direction; not opening it".into());
            }
            check()?;
            let client = Com::<Client>::get("Activate(IAudioClient)", |p| unsafe {
                (dev.vt().activate)(dev.raw(), &CLIENT, 1, null(), p)
            })?;
            check()?;
            let mut native = MixMemory(null_mut());
            ok(
                unsafe { (client.vt().mix)(client.raw(), &mut native.0) },
                "GetMixFormat",
            )?;
            if native.0.is_null() {
                return Err("GetMixFormat returned null".into());
            }
            // Windows returns a WAVEFORMATEX plus cbSize bytes. Only read the 22-byte
            // extensible prefix if present; cbSize for other formats is not needed.
            let head = unsafe { slice::from_raw_parts(native.0, 18) };
            let tag = u16::from_le_bytes([head[0], head[1]]);
            let cb = u16::from_le_bytes([head[16], head[17]]);
            let len = if tag == 0xfffe && cb >= 22 { 40 } else { 18 };
            let mix = parse_mix(unsafe { slice::from_raw_parts(native.0, len) })?;
            check()?;
            ok(
                unsafe {
                    (client.vt().initialize)(
                        client.raw(),
                        0,
                        flags | if event.is_null() { 0 } else { 0x0004_0000 },
                        1_000_000,
                        0,
                        native.0,
                        null(),
                    )
                },
                "Initialize shared endpoint",
            )?;
            check()?;
            if !event.is_null() {
                ok(
                    unsafe { (client.vt().set_event)(client.raw(), event) },
                    "SetEventHandle(selected endpoint)",
                )?;
                check()?;
            }
            let cap = Com::<Capture>::get("GetService(IAudioCaptureClient)", |p| unsafe {
                (client.vt().service)(client.raw(), &CAPTURE, p)
            })?;
            check()?;
            Ok((
                Self {
                    cap,
                    client,
                    mix,
                    _apartment: apt,
                    started: false,
                },
                mix.fmt,
            ))
        }
        pub(super) fn begin(&mut self) -> Result<(), String> {
            if self.started {
                return Err("audio endpoint already started".into());
            }
            ok(
                unsafe { (self.client.vt().start)(self.client.raw()) },
                "Start",
            )?;
            self.started = true;
            Ok(())
        }
        pub(super) fn read(
            &mut self,
            scratch: &mut Vec<i16>,
        ) -> Result<Option<AudioPacket>, String> {
            if !self.started {
                return Err("audio endpoint not started".into());
            }
            let mut ready = 0;
            ok(
                unsafe { (self.cap.vt().next)(self.cap.raw(), &mut ready) },
                "GetNextPacketSize",
            )?;
            if ready == 0 {
                return Ok(None);
            }
            let (mut p, mut frames, mut flags, mut dev, mut qpc) = (null_mut(), 0, 0, 0, 0);
            let hr = unsafe {
                (self.cap.vt().buffer)(
                    self.cap.raw(),
                    &mut p,
                    &mut frames,
                    &mut flags,
                    &mut dev,
                    &mut qpc,
                )
            };
            if hr as u32 == 0x08890001 {
                return Ok(None);
            } // AUDCLNT_S_BUFFER_EMPTY: no outstanding buffer.
            ok(hr, "GetBuffer")?;
            // Once acquired, release even when input limits or format checks below fail.
            let result = (|| {
                let n = sample_count(frames, self.mix.fmt.channels)?;
                let (qpc_100ns, discontinuity, silent) = metadata(qpc, flags);
                let src = if silent || n == 0 {
                    None
                } else {
                    if p.is_null() {
                        return Err("non-silent WASAPI packet was null".into());
                    }
                    Some(unsafe { slice::from_raw_parts(p, n * self.mix.sample.width()) })
                };
                Ok(Some(AudioPacket {
                    samples: decode_reusing(self.mix.sample, n, src, scratch)?,
                    frames,
                    qpc_100ns,
                    device_frame: dev,
                    discontinuity,
                    silent,
                }))
            })();
            ok(
                unsafe { (self.cap.vt().release_buffer)(self.cap.raw(), frames) },
                "ReleaseBuffer",
            )?;
            result
        }
    }
    impl Drop for Stream {
        fn drop(&mut self) {
            if self.started {
                unsafe {
                    (self.client.vt().stop)(self.client.raw());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wave(tag: u16, channels: u16, bits: u16) -> Vec<u8> {
        let mut v = vec![0; 18];
        v[0..2].copy_from_slice(&tag.to_le_bytes());
        v[2..4].copy_from_slice(&channels.to_le_bytes());
        v[4..8].copy_from_slice(&48_000u32.to_le_bytes());
        v[12..14].copy_from_slice(&(channels * (bits / 8)).to_le_bytes());
        v[14..16].copy_from_slice(&bits.to_le_bytes());
        v
    }
    #[test]
    fn no_implicit_endpoint() {
        assert!(endpoint_text(" ").is_err());
        assert!(endpoint_text("A\0B").is_err());
    }
    #[test]
    fn pcm_widths() {
        assert_eq!(
            decode(Sample::Unsigned8, 3, Some(&[0, 128, 255])).unwrap(),
            [-32768, 0, 32512]
        );
        assert_eq!(
            decode(Sample::Signed16, 2, Some(&[0, 128, 255, 127])).unwrap(),
            [-32768, 32767]
        );
        assert_eq!(
            decode(Sample::Signed24, 2, Some(&[0, 0, 128, 255, 255, 127])).unwrap(),
            [-32768, 32767]
        );
        assert_eq!(
            decode(
                Sample::Signed32,
                2,
                Some(&[0, 0, 0, 128, 255, 255, 255, 127])
            )
            .unwrap(),
            [-32768, 32767]
        );
    }
    #[test]
    fn float_bounds_nan_and_interleave() {
        let v: Vec<u8> = [-2.0f32, 0.5, f32::NAN, 1.1]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(
            decode(Sample::Float32, 4, Some(&v)).unwrap(),
            [-32768, 16384, 0, 32767]
        );
    }
    #[test]
    fn bounded_silence_and_bad_packets() {
        assert_eq!(decode(Sample::Float32, 4, None).unwrap(), [0; 4]);
        assert!(sample_count(u32::MAX, 32).is_err());
        assert!(decode(Sample::Float32, MAX_SAMPLES + 1, None).is_err());
        assert!(decode(Sample::Float32, 2, Some(&[0; 2])).is_err());
    }
    #[test]
    fn replay_reuses_decode_storage_across_signal_silence_and_variable_lengths() {
        let mut scratch = Vec::new();
        let pcm = [123i16.to_le_bytes(); 960].concat();
        let mut first_ptr = None;
        let mut fresh_growths = 0usize;
        let mut reuse_growths = 0usize;
        for i in 0..1_000 {
            let n = if i % 3 == 0 { 960 } else { 480 };
            let bytes = (i % 5 != 0).then_some(&pcm[..n * 2]);
            let fresh = decode(Sample::Signed16, n, bytes).unwrap();
            fresh_growths += usize::from(fresh.capacity() > 0);
            let cap = scratch.capacity();
            let values = decode_reusing(Sample::Signed16, n, bytes, &mut scratch).unwrap();
            reuse_growths += usize::from(values.capacity() > cap);
            assert_eq!(values.as_slice(), fresh.as_slice());
            assert_eq!(*first_ptr.get_or_insert(values.as_ptr()), values.as_ptr());
            let p = AudioPacket {
                samples: values,
                frames: (n / 2) as u32,
                qpc_100ns: Some(i * 100_000),
                device_frame: i * 480,
                discontinuity: false,
                silent: bytes.is_none(),
            };
            p.recycle(&mut scratch);
            assert_eq!(scratch.len(), 0);
        }
        eprintln!(
            "synthetic 1,000 packet decode: fresh-buffer capacity growths={fresh_growths}; reused={reuse_growths}; retained {} bytes",
            scratch.capacity() * 2
        );
        assert_eq!((fresh_growths, reuse_growths), (1_000, 1));
        // Even a legal large outlier must not increase the worker's steady scratch.
        let oversize = MAX_RECYCLED_SAMPLES + 1;
        let data = decode_reusing(Sample::Signed16, oversize, None, &mut scratch).unwrap();
        let p = AudioPacket {
            samples: data,
            frames: oversize as u32,
            qpc_100ns: None,
            device_frame: 0,
            discontinuity: true,
            silent: true,
        };
        p.recycle(&mut scratch);
        assert_eq!(scratch.capacity(), 0);
        assert!(decode_reusing(Sample::Signed16, 2, Some(&pcm[..1]), &mut scratch).is_err());
        assert_eq!(scratch.capacity(), 0);
    }
    #[test]
    fn qpc_flags() {
        assert_eq!(metadata(123, 0), (Some(123), false, false));
        assert_eq!(metadata(123, 7), (None, true, true))
    }
    #[test]
    fn mix_validation() {
        let mut b = wave(3, 2, 32);
        assert_eq!(parse_mix(&b).unwrap().fmt.channels, 2);
        b[12] = 1;
        assert!(parse_mix(&b).is_err());
        assert!(parse_mix(&[0; 10]).is_err());
        let mut b = wave(0xfffe, 2, 32);
        b.resize(40, 0);
        b[16] = 22;
        b[18] = 24;
        b[20] = 3;
        b[24] = 1;
        b[28..40].copy_from_slice(&[0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]);
        assert_eq!(parse_mix(&b).unwrap().sample, Sample::Signed32);
        b[38] = 0;
        assert!(parse_mix(&b).is_err());
    }
}
