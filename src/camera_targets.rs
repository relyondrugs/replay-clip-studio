//! Media Foundation camera inventory. Reads metadata only; never activates a
//! source, opens a camera, samples pixels, or asks for camera permission.
//! Treat the symbolic link as opaque. Disappearance requires a fresh pick.

use std::io;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraTarget {
    /// Opaque MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK.
    pub id: String,
    /// Human-readable label, not an identity or a fallback selection.
    pub name: String,
}

impl CameraTarget {
    pub fn is_valid(&self) -> bool {
        valid_id(&self.id) && list().is_ok_and(|rows| matches_inventory(self, &rows))
    }
}

fn valid_id(id: &str) -> bool {
    !id.trim().is_empty() && !id.contains('\0')
}

fn matches_inventory(target: &CameraTarget, rows: &[CameraTarget]) -> bool {
    valid_id(&target.id)
        && rows
            .iter()
            .filter(|r| r.id.eq_ignore_ascii_case(&target.id))
            .count()
            == 1
        && rows.iter().any(|r| r.id == target.id)
}

fn eligible(rows: Vec<CameraTarget>) -> Vec<CameraTarget> {
    let mut result: Vec<_> = rows
        .iter()
        .filter(|row| matches_inventory(row, &rows))
        .cloned()
        .collect();
    result.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    result
}

/// An empty inventory does not mean that camera access was granted or tested.
/// Enumeration may block; GUI callers should refresh on demand off the UI thread.
pub fn list() -> io::Result<Vec<CameraTarget>> {
    platform::list()
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::{
        ffi::c_void,
        ptr::{NonNull, null_mut},
    };

    type Hr = i32;
    #[repr(C)]
    struct Guid {
        a: u32,
        b: u16,
        c: u16,
        d: [u8; 8],
    }

    // IMFActivate inherits IMFAttributes. Only Release, GetStringLength,
    // GetString and SetGUID are callable from this prefix. ActivateObject is
    // intentionally NOT part of this ABI surface. Slots match mfobjects.h.
    #[repr(C)]
    struct Attributes {
        vtable: *const AttrVtable,
    }
    type Raw = *mut Attributes;
    #[repr(C)]
    struct AttrVtable {
        _unknown: [usize; 2],
        release: unsafe extern "system" fn(Raw) -> u32,
        _slots_3_to_10: [usize; 8],
        string_len: unsafe extern "system" fn(Raw, *const Guid, *mut u32) -> Hr,
        string: unsafe extern "system" fn(Raw, *const Guid, *mut u16, u32, *mut u32) -> Hr,
        _slots_13_to_23: [usize; 11],
        set_guid: unsafe extern "system" fn(Raw, *const Guid, *const Guid) -> Hr,
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, flags: u32) -> Hr;
        fn CoUninitialize();
        fn CoTaskMemFree(ptr: *mut c_void);
    }
    #[link(name = "mfplat")]
    unsafe extern "system" {
        fn MFStartup(version: u32, flags: u32) -> Hr;
        fn MFShutdown() -> Hr;
        fn MFCreateAttributes(store: *mut Raw, initial: u32) -> Hr;
    }
    #[link(name = "mf")]
    unsafe extern "system" {
        fn MFEnumDeviceSources(attrs: Raw, items: *mut *mut Raw, count: *mut u32) -> Hr;
    }
    #[link(name = "mfuuid", kind = "static", modifiers = "-bundle")]
    unsafe extern "C" {
        static MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE: Guid;
        static MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID: Guid;
        static MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK: Guid;
        static MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME: Guid;
    }

    fn checked(hr: Hr, op: &str) -> io::Result<()> {
        if hr < 0 {
            Err(io::Error::other(format!(
                "{op} failed (HRESULT 0x{:08X})",
                hr as u32
            )))
        } else {
            Ok(())
        }
    }
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    struct Foundation;
    impl Drop for Foundation {
        fn drop(&mut self) {
            unsafe {
                MFShutdown();
            }
        }
    }
    struct Owned(NonNull<Attributes>);
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe {
                ((*(*self.0.as_ptr()).vtable).release)(self.0.as_ptr());
            }
        }
    }
    struct ActivationArray {
        ptr: *mut Raw,
        count: u32,
    }
    impl Drop for ActivationArray {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                for n in 0..self.count as usize {
                    if let Some(item) = NonNull::new(unsafe { *self.ptr.add(n) }) {
                        drop(Owned(item));
                    }
                }
                unsafe {
                    CoTaskMemFree(self.ptr.cast());
                }
            }
        }
    }

    fn attribute(obj: NonNull<Attributes>, key: &Guid) -> Option<String> {
        let raw = obj.as_ptr();
        let v = unsafe { &*(*raw).vtable };
        let mut n = 0;
        if unsafe { (v.string_len)(raw, key, &mut n) } < 0 || n == 0 || n > 32767 {
            return None;
        }
        let mut buf = vec![0u16; n as usize + 1];
        let mut copied = 0;
        if unsafe { (v.string)(raw, key, buf.as_mut_ptr(), n + 1, &mut copied) } < 0
            || copied != n
            || buf[n as usize] != 0
            || buf[..n as usize].contains(&0)
        {
            return None;
        }
        String::from_utf16(&buf[..n as usize]).ok()
    }

    fn enumerate() -> io::Result<Vec<CameraTarget>> {
        // Use a private, non-MF-worker MTA. Balance startup even for an empty inventory.
        checked(unsafe { CoInitializeEx(null_mut(), 0) }, "CoInitializeEx")?;
        let _com = Apartment;
        checked(unsafe { MFStartup(0x0002_0070, 1) }, "MFStartup")?; // MF_VERSION, MFSTARTUP_LITE
        let _mf = Foundation;
        let mut raw = null_mut();
        checked(
            unsafe { MFCreateAttributes(&mut raw, 1) },
            "MFCreateAttributes",
        )?;
        let attrs =
            Owned(NonNull::new(raw).ok_or_else(|| io::Error::other("Missing MF attributes"))?);
        let raw = attrs.0.as_ptr();
        checked(
            unsafe {
                ((*(*raw).vtable).set_guid)(
                    raw,
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
                )
            },
            "SetGUID(video capture)",
        )?;

        let mut ptr = null_mut();
        let mut count = 0;
        checked(
            unsafe { MFEnumDeviceSources(raw, &mut ptr, &mut count) },
            "MFEnumDeviceSources",
        )?;
        let found = ActivationArray { ptr, count };
        if found.count != 0 && found.ptr.is_null() {
            return Err(io::Error::other("Missing MF metadata array"));
        }
        let mut rows = Vec::new();
        for i in 0..found.count as usize {
            let Some(obj) = NonNull::new(unsafe { *found.ptr.add(i) }) else {
                continue;
            };
            let Some(id) = attribute(obj, unsafe {
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK
            }) else {
                continue;
            };
            let name = attribute(obj, unsafe { &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME })
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| "Camera (unnamed)".to_string());
            rows.push(CameraTarget { id, name });
        }
        Ok(eligible(rows))
    }

    pub(super) fn list() -> io::Result<Vec<CameraTarget>> {
        std::thread::Builder::new()
            .name("camera-inventory".into())
            .spawn(enumerate)?
            .join()
            .map_err(|_| io::Error::other("Camera metadata worker stopped."))?
    }
}

#[cfg(not(windows))]
mod platform {
    pub(super) fn list() -> super::io::Result<Vec<super::CameraTarget>> {
        Err(super::io::Error::new(
            super::io::ErrorKind::Unsupported,
            "Windows camera enumeration only",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cam(id: &str, name: &str) -> CameraTarget {
        CameraTarget {
            id: id.into(),
            name: name.into(),
        }
    }

    #[test]
    fn labels_are_not_identity_and_absence_never_selects_a_replacement() {
        let selected = cam("path/device-A", "USB camera");
        let renamed = cam("path/device-A", "Renamed camera");
        let other = cam("path/device-B", "USB camera");
        assert!(matches_inventory(&selected, &[renamed]));
        assert!(!matches_inventory(&selected, std::slice::from_ref(&other)));
        assert!(!matches_inventory(&selected, &[]));
        assert_eq!(eligible(vec![selected, other]).len(), 2);
    }

    #[test]
    fn ambiguous_invalid_and_case_mutated_ids_fail_closed() {
        let selected = cam("path/A", "first");
        assert!(!matches_inventory(&selected, &[cam("path/a", "first")]));
        assert!(
            eligible(vec![
                selected,
                cam("path/a", "second"),
                cam("", "bad"),
                cam("bad\0id", "bad")
            ])
            .is_empty()
        );
    }

    #[cfg(windows)]
    #[test]
    fn read_only_windows_camera_inventory() {
        let cameras = list().expect("enumerate camera metadata without activating any device");
        eprintln!("Eligible camera metadata rows: {}", cameras.len());
        for camera in cameras {
            assert!(camera.is_valid());
            assert!(
                !CameraTarget {
                    id: String::new(),
                    name: camera.name
                }
                .is_valid()
            );
        }
    }
}
