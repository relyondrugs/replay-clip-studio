//! Read-only Windows Core Audio endpoint inventory; no audio streams are created.
//! Persist the opaque endpoint ID, not a display name (names need not be unique).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AudioFlow {
    Render,
    Capture,
}
impl AudioFlow {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Render => "render",
            Self::Capture => "capture",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub flow: AudioFlow,
}

/// Snapshot of active playback and recording endpoints. Does not open or monitor them.
pub fn list_audio_devices() -> Result<Vec<AudioDevice>, String> {
    // Window checks use made-up devices, so no real one is ever opened.
    #[cfg(feature = "ui-script")]
    if std::env::var_os("REPLAY_STUDIO_FAKE_SOUND").is_some() {
        let long = "(SteelSeries Sonar Virtual Audio Device)";
        return Ok([
            ("Gaming", AudioFlow::Render),
            ("Chat", AudioFlow::Render),
            ("Media", AudioFlow::Render),
            ("Aux", AudioFlow::Render),
            ("Microphone", AudioFlow::Capture),
            ("Stream", AudioFlow::Capture),
        ]
        .map(|(n, flow)| AudioDevice {
            id: format!("test-{n}"),
            name: format!("SteelSeries Sonar - {n} {long}"),
            flow,
        })
        .to_vec());
    }
    #[cfg(windows)]
    {
        win::list()
    }
    #[cfg(not(windows))]
    {
        Err("Audio endpoint enumeration requires Windows".into())
    }
}

#[cfg(windows)]
mod win {
    use super::{AudioDevice, AudioFlow};
    use std::{
        ffi::c_void,
        marker::PhantomData,
        ptr::{NonNull, null_mut},
        slice,
    };

    type Raw = *mut c_void;
    type Hr = i32;
    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    #[repr(C)]
    struct Key(Guid, u32);
    const CLSID: Guid = Guid(
        0xbcde0395,
        0xe52f,
        0x467c,
        [0x8e, 0x3d, 0xc4, 0x57, 0x92, 0x91, 0x69, 0x2e],
    );
    const IID: Guid = Guid(
        0xa95664d2,
        0x9614,
        0x4f35,
        [0xa7, 0x46, 0xde, 0x8d, 0xb6, 0x36, 0x17, 0xe6],
    );
    const FRIENDLY_NAME: Key = Key(
        Guid(
            0xa45c254e,
            0xdf1c,
            0x4efd,
            [0x80, 0x20, 0x67, 0xd1, 0x46, 0xa8, 0x50, 0xe0],
        ),
        14,
    );

    // Only metadata methods from mmdeviceapi.h and propsys.h are callable here.
    #[repr(C)]
    struct Unknown {
        _query: usize,
        _add_ref: usize,
        release: unsafe extern "system" fn(Raw) -> u32,
    }
    #[repr(C)]
    struct Enumerator {
        _base: Unknown,
        enumerate: unsafe extern "system" fn(Raw, i32, u32, *mut Raw) -> Hr,
    }
    #[repr(C)]
    struct Collection {
        _base: Unknown,
        count: unsafe extern "system" fn(Raw, *mut u32) -> Hr,
        item: unsafe extern "system" fn(Raw, u32, *mut Raw) -> Hr,
    }
    #[repr(C)]
    struct Device {
        _base: Unknown,
        _activate_unused: usize,
        open_props: unsafe extern "system" fn(Raw, u32, *mut Raw) -> Hr,
        get_id: unsafe extern "system" fn(Raw, *mut *mut u16) -> Hr,
    }
    #[repr(C)]
    struct Properties {
        _base: Unknown,
        _count: usize,
        _at: usize,
        value: unsafe extern "system" fn(Raw, *const Key, *mut Variant) -> Hr,
    }
    // Opaque PROPVARIANT buffer (24 bytes on Win64, 16 on Win32); zero means VT_EMPTY.
    #[repr(C, align(8))]
    struct Variant([u8; 24]);
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: Raw, flags: u32) -> Hr;
        fn CoUninitialize();
        fn CoCreateInstance(
            clsid: *const Guid,
            outer: Raw,
            context: u32,
            iid: *const Guid,
            object: *mut Raw,
        ) -> Hr;
        fn CoTaskMemFree(memory: Raw);
        fn PropVariantClear(var: *mut Variant) -> Hr;
    }
    #[link(name = "propsys")]
    unsafe extern "system" {
        fn PropVariantToStringAlloc(var: *const Variant, value: *mut *mut u16) -> Hr;
    }

    fn ok(status: Hr, method: &str) -> Result<(), String> {
        if status < 0 {
            Err(format!("{method}: HRESULT 0x{:08X}", status as u32))
        } else {
            Ok(())
        }
    }
    struct Apartment(bool);
    impl Apartment {
        fn enter() -> Result<Self, String> {
            let hr = unsafe { CoInitializeEx(null_mut(), 2) }; // apartment-threaded
            if hr as u32 == 0x80010106 {
                return Ok(Self(false));
            } // already initialized differently
            ok(hr, "CoInitializeEx")?;
            Ok(Self(true))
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
        fn get(method: &str, invoke: impl FnOnce(*mut Raw) -> Hr) -> Result<Self, String> {
            let mut p = null_mut();
            ok(invoke(&mut p), method)?;
            NonNull::new(p)
                .map(|v| Self(v, PhantomData))
                .ok_or_else(|| format!("{method}: null interface"))
        }
        fn raw(&self) -> Raw {
            self.0.as_ptr()
        }
        fn vt(&self) -> &V {
            // Each successful caller requests exactly V, and this wrapper owns one reference.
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
    impl Drop for Variant {
        fn drop(&mut self) {
            unsafe {
                PropVariantClear(self);
            }
        }
    }

    struct Wide(*mut u16);
    impl Wide {
        fn read(method: &str, invoke: impl FnOnce(*mut *mut u16) -> Hr) -> Result<String, String> {
            let mut value = Self(null_mut());
            ok(invoke(&mut value.0), method)?;
            if value.0.is_null() {
                return Err(format!("{method}: null string"));
            }
            // Both called APIs return a COM-allocated, NUL-terminated UTF-16 string.
            unsafe {
                let mut len = 0;
                while *value.0.add(len) != 0 {
                    len += 1;
                }
                String::from_utf16(slice::from_raw_parts(value.0, len))
                    .map_err(|_| format!("{method}: invalid UTF-16"))
            }
        }
    }
    impl Drop for Wide {
        fn drop(&mut self) {
            unsafe { CoTaskMemFree(self.0.cast()) }
        }
    }

    pub(super) fn list() -> Result<Vec<AudioDevice>, String> {
        let _com = Apartment::enter()?;
        let en = Com::<Enumerator>::get("create MMDeviceEnumerator", |p| unsafe {
            CoCreateInstance(&CLSID, null_mut(), 1, &IID, p)
        })?;
        let mut rows = Vec::new();
        for (flow, number) in [(AudioFlow::Render, 0), (AudioFlow::Capture, 1)] {
            let coll = Com::<Collection>::get("EnumAudioEndpoints", |p| unsafe {
                (en.vt().enumerate)(en.raw(), number, 1, p) // DEVICE_STATE_ACTIVE
            })?;
            let mut count = 0;
            ok(
                unsafe { (coll.vt().count)(coll.raw(), &mut count) },
                "GetCount",
            )?;
            for ix in 0..count {
                let dev =
                    Com::<Device>::get("Item", |p| unsafe { (coll.vt().item)(coll.raw(), ix, p) })?;
                let id = Wide::read("GetId", |p| unsafe { (dev.vt().get_id)(dev.raw(), p) })?;
                let props = Com::<Properties>::get("OpenPropertyStore", |p| unsafe {
                    (dev.vt().open_props)(dev.raw(), 0, p)
                })?;
                let mut value = Variant([0; 24]);
                ok(
                    unsafe { (props.vt().value)(props.raw(), &FRIENDLY_NAME, &mut value) },
                    "read friendly name",
                )?;
                let name = Wide::read("PropVariantToStringAlloc", |p| unsafe {
                    PropVariantToStringAlloc(&value, p)
                })?;
                rows.push(AudioDevice { id, name, flow });
            }
        }
        rows.sort_by_cached_key(|a| (a.flow, a.name.to_lowercase(), a.id.clone()));
        Ok(rows)
    }
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;
    use std::collections::HashSet;
    #[test]
    fn active_endpoint_ids_are_unique_and_directional() {
        let rows = list_audio_devices().expect("enumeration");
        let mut ids = HashSet::new();
        for row in rows {
            assert!(!row.id.is_empty());
            assert!(ids.insert(row.id));
            eprintln!("{} | {}", row.flow.as_str(), row.name);
        }
    }
}
