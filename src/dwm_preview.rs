//! Display a **source** preview, not a recording, in an owned top-level window.
//! Windows' desktop compositor renders the selected client directly: no pixel
//! readback, encoder, microphone, disk buffer, or global capture session.
//! Create/update/drop on the UI thread. Hide or drop on tab/visibility changes.
use crate::window_targets::WindowTarget;
use std::{ffi::c_void, io, marker::PhantomData, rc::Rc};

type Hwnd = *mut c_void;
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}
impl From<[i32; 4]> for Rect {
    fn from(r: [i32; 4]) -> Self {
        Self {
            left: r[0],
            top: r[1],
            right: r[2],
            bottom: r[3],
        }
    }
}

// dwmapi.h packs DWM_THUMBNAIL_PROPERTIES to 1-byte alignment, including
// its two 32-bit BOOL fields immediately after the 8-bit opacity field.
#[repr(C, packed(1))]
#[derive(Default)]
struct Properties {
    flags: u32,
    destination: Rect,
    source: Rect,
    opacity: u8,
    visible: i32,
    client_only: i32,
}
const _: () = assert!(size_of::<Properties>() == 45 && align_of::<Properties>() == 1);
const DESTINATION: u32 = 1;
const OPACITY: u32 = 4;
const VISIBLE: u32 = 8;
const CLIENT_ONLY: u32 = 16;

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmRegisterThumbnail(dst: Hwnd, src: Hwnd, id: *mut isize) -> i32;
    fn DwmUpdateThumbnailProperties(id: isize, props: *const Properties) -> i32;
    fn DwmUnregisterThumbnail(id: isize) -> i32;
}
#[link(name = "user32")]
unsafe extern "system" {
    fn GetClientRect(window: Hwnd, rect: *mut Rect) -> i32;
    fn GetAncestor(window: Hwnd, flags: u32) -> Hwnd;
    fn GetWindowThreadProcessId(window: Hwnd, pid: *mut u32) -> u32;
    fn IsWindowVisible(window: Hwnd) -> i32;
    fn IsIconic(window: Hwnd) -> i32;
}
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "Preview requires a visible selected window and its own visible destination.",
    )
}
fn hresult(op: &str, status: i32) -> io::Error {
    io::Error::other(format!("{op} failed (HRESULT 0x{:08X}).", status as u32))
}
fn own_destination(raw: usize) -> bool {
    if raw == 0 {
        return false;
    }
    let h = raw as Hwnd;
    let mut pid = 0;
    unsafe {
        GetAncestor(h, 2) == h
            && GetWindowThreadProcessId(h, &mut pid) != 0
            && pid == std::process::id()
            && IsWindowVisible(h) != 0
            && IsIconic(h) == 0
    }
}
fn client(hwnd: usize) -> io::Result<Rect> {
    let mut rect = Rect::default();
    if unsafe { GetClientRect(hwnd as Hwnd, &mut rect) } == 0 || rect.right <= 0 || rect.bottom <= 0
    {
        return Err(invalid());
    }
    Ok(rect)
}
fn fitted(box_px: [i32; 4], destination: Rect, source: Rect) -> Option<[i32; 4]> {
    let [l, t, r, b] = box_px;
    if l < 0
        || t < 0
        || r > destination.right
        || b > destination.bottom
        || r <= l
        || b <= t
        || source.right <= 0
        || source.bottom <= 0
    {
        return None;
    }
    let (w, h) = ((r - l) as i64, (b - t) as i64);
    let (sw, sh) = (i64::from(source.right), i64::from(source.bottom));
    let (fw, fh) = if w * sh <= h * sw {
        (w, (w * sh / sw).max(1))
    } else {
        ((h * sw / sh).max(1), h)
    };
    let (x, y) = (l + ((w - fw) / 2) as i32, t + ((h - fh) / 2) as i32);
    Some([x, y, x + fw as i32, y + fh as i32])
}

pub struct DwmPreview {
    handle: isize,
    destination: usize,
    source: WindowTarget,
    last: Option<[i32; 4]>,
    _ui_thread: PhantomData<Rc<()>>,
}
impl DwmPreview {
    /// Starts hidden. Registers only the supplied source and the application's
    /// own destination window; no automatic source selection or desktop fallback.
    pub fn new(destination_hwnd: usize, source: &WindowTarget) -> io::Result<Self> {
        if destination_hwnd == source.hwnd
            || !own_destination(destination_hwnd)
            || !source.is_valid()
        {
            return Err(invalid());
        }
        let mut handle = 0isize;
        let hr = unsafe {
            DwmRegisterThumbnail(destination_hwnd as Hwnd, source.hwnd as Hwnd, &mut handle)
        };
        if hr < 0 || handle == 0 {
            return Err(hresult("DwmRegisterThumbnail", hr));
        }
        let mut p = Self {
            handle,
            destination: destination_hwnd,
            source: source.clone(),
            last: None,
            _ui_thread: PhantomData,
        };
        // Explicitly set even though DWM registers thumbnails hidden by default.
        p.update(Properties {
            flags: VISIBLE | CLIENT_ONLY,
            client_only: 1,
            ..Properties::default()
        })?;
        Ok(p)
    }
    /// Fits source aspect inside a physical-pixel rectangle in destination
    /// client coordinates. Returned rectangle is the actual letterboxed image.
    /// An invalid/hidden source or invalid layout unregisters rather than
    /// retaining a stale image on screen; create a new helper when eligible.
    pub fn show_in(&mut self, bounds: [i32; 4]) -> io::Result<[i32; 4]> {
        let result = (|| {
            if self.handle == 0 || !own_destination(self.destination) || !self.source.is_valid() {
                return Err(invalid());
            }
            let rect = fitted(bounds, client(self.destination)?, client(self.source.hwnd)?)
                .ok_or_else(invalid)?;
            if self.last != Some(rect) {
                self.update(Properties {
                    flags: DESTINATION | OPACITY | VISIBLE | CLIENT_ONLY,
                    destination: rect.into(),
                    opacity: 255,
                    visible: 1,
                    client_only: 1,
                    ..Properties::default()
                })?;
                self.last = Some(rect);
            }
            Ok(rect)
        })();
        if result.is_err() {
            self.release();
        }
        result
    }
    /// Immediately remove the displayed picture but retain this registration.
    pub fn hide(&mut self) -> io::Result<()> {
        if self.last.is_some() {
            self.update(Properties {
                flags: VISIBLE,
                ..Properties::default()
            })?;
            self.last = None;
        }
        Ok(())
    }
    fn update(&mut self, props: Properties) -> io::Result<()> {
        let hr = unsafe { DwmUpdateThumbnailProperties(self.handle, &props) };
        if hr < 0 {
            self.release();
            Err(hresult("DwmUpdateThumbnailProperties", hr))
        } else {
            Ok(())
        }
    }
    fn release(&mut self) {
        if self.handle != 0 {
            let id = std::mem::take(&mut self.handle);
            let _ = unsafe { DwmUnregisterThumbnail(id) };
        }
        self.last = None;
    }
}
impl Drop for DwmPreview {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn r(w: i32, h: i32) -> Rect {
        [0, 0, w, h].into()
    }
    #[test]
    fn landscape_and_portrait_preserve_aspect_and_fit_the_slot() {
        assert_eq!(
            fitted([10, 10, 210, 210], r(320, 240), r(1920, 1080)),
            Some([10, 54, 210, 166])
        );
        assert_eq!(
            fitted([0, 0, 200, 100], r(200, 100), r(100, 200)),
            Some([75, 0, 125, 100])
        );
    }
    #[test]
    fn never_paints_outside_or_into_degenerate_regions() {
        for bounds in [
            [-1, 0, 2, 2],
            [0, 0, 201, 2],
            [0, 2, 2, 2],
            [2, 0, 1, 2],
            [0, 0, 2, i32::MAX],
        ] {
            assert!(fitted(bounds, r(200, 100), r(100, 200)).is_none());
        }
    }
    #[test]
    fn rejects_missing_handles_before_registration() {
        let target = WindowTarget {
            hwnd: 0,
            pid: 0,
            title: String::new(),
        };
        assert!(DwmPreview::new(0, &target).is_err());
    }
}
