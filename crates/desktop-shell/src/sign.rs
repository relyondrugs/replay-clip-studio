//! The short "Clip saved" sign over whatever is in front. It is a window of this
//! program, never anything inside a game: clicks go through it, it takes no focus, and
//! Windows leaves it out of recordings. It exists only while it shows.
use super::*;
use std::sync::atomic::AtomicU32;
use windows::Win32::{Graphics::Gdi::*, UI::HiDpi::*};

/// The name in the settings file and the name people see.
pub const PLACES: [(&str, &str); 6] = [
    ("top", "Top"),
    ("top-left", "Top left"),
    ("top-right", "Top right"),
    ("bottom", "Bottom"),
    ("bottom-left", "Bottom left"),
    ("bottom-right", "Bottom right"),
];
/// Only for tests, which could not look at it otherwise.
pub static IN_RECORDINGS: AtomicBool = AtomicBool::new(false);
/// A new sign takes the place of the one before.
static NEWEST: AtomicU32 = AtomicU32::new(0);
/// Whose screen the sign goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum On {
    /// A screen, by its Windows handle.
    Screen(usize),
    /// The screen this window is on.
    Window(usize),
    /// The screen of the window in front.
    Front,
}
/// Side of the logo that comes in, in pixels.
pub const LOGO: usize = 64;

/// `logo` is 64 by 64, red green blue alpha. Returns at once.
pub fn show(text: &str, place: &str, on: On, logo: Vec<u8>, glide: bool) {
    let mine = NEWEST.fetch_add(1, Ordering::SeqCst) + 1;
    let (text, place) = (text.to_owned(), place.to_owned());
    let _ = std::thread::Builder::new().name("sign".into()).spawn(move || {
        if let Err(e) = run(&text, &place, on, &logo, glide, mine) {
            eprintln!("The sign was not shown: {e}");
        }
    });
}

/// Red green blue see-through, already multiplied, in the order Windows wants.
struct Picture {
    w: i32,
    h: i32,
    px: Vec<u8>,
}
/// How much of the pixel at `x`, `y` a rounded box covers.
fn cover(x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let dx = ((x - w / 2.0).abs() - (w / 2.0 - r)).max(0.0);
    let dy = ((y - h / 2.0).abs() - (h / 2.0 - r)).max(0.0);
    (r - dx.hypot(dy) + 0.5).clamp(0.0, 1.0)
}
fn draw(text: &str, logo: &[u8], scale: f32) -> Option<Picture> {
    let s = |v: f32| (v * scale).round();
    let (words, tw, th) = letters(text, s(13.0) as i32)?;
    let (h, side) = (s(32.0), s(18.0));
    let w = s(8.0) + side + s(7.0) + tw as f32 + s(11.0);
    let (wi, hi) = (w as i32, h as i32);
    let mut px = vec![0u8; (wi * hi * 4) as usize];
    let mut put = |x: i32, y: i32, c: [f32; 3], a: f32| {
        if a <= 0.0 || x < 0 || y < 0 || x >= wi || y >= hi {
            return;
        }
        let p = &mut px[((y * wi + x) * 4) as usize..][..4];
        for (i, v) in [c[2], c[1], c[0], 255.0].into_iter().enumerate() {
            p[i] = (v * a + f32::from(p[i]) * (1.0 - a)).round() as u8;
        }
    };
    let line = scale.max(1.0);
    for y in 0..hi {
        for x in 0..wi {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            put(x, y, [49.0, 49.0, 52.0], cover(fx, fy, w, h, s(8.0)) * 0.94);
            let (iw, ih) = (w - 2.0 * line, h - 2.0 * line);
            let inside = cover(fx - line, fy - line, iw, ih, s(8.0) - line);
            put(x, y, [10.0, 10.0, 11.0], inside);
        }
    }
    // The logo, every pixel the mean of what it covers.
    let (left, top, k) = (s(8.0) as i32, ((h - side) / 2.0) as i32, LOGO as f32 / side);
    for y in 0..side as i32 {
        for x in 0..side as i32 {
            let span = |v: i32| {
                let a = (v as f32 * k) as usize;
                a..(((v + 1) as f32 * k).ceil() as usize).clamp(a + 1, LOGO)
            };
            let (mut sum, mut n) = ([0f32; 4], 0f32);
            for yy in span(y) {
                for xx in span(x) {
                    let p = &logo[(yy * LOGO + xx) * 4..][..4];
                    let a = f32::from(p[3]) / 255.0;
                    for i in 0..3 {
                        sum[i] += f32::from(p[i]) * a;
                    }
                    (sum[3], n) = (sum[3] + a, n + 1.0);
                }
            }
            if sum[3] > 0.0 {
                let c = [sum[0] / sum[3], sum[1] / sum[3], sum[2] / sum[3]];
                put(left + x, top + y, c, sum[3] / n);
            }
        }
    }
    let (left, top) = (left + side as i32 + s(7.0) as i32, (hi - th) / 2);
    for y in 0..th {
        for x in 0..tw {
            let a = f32::from(words[(y * tw + x) as usize]) / 255.0;
            put(left + x, top + y, [244.0, 244.0, 242.0], a);
        }
    }
    Some(Picture { w: wi, h: hi, px })
}
/// The words as how much each pixel is covered, in the letters of the app.
fn letters(text: &str, size: i32) -> Option<(Vec<u8>, i32, i32)> {
    static FONT: &[u8] = include_bytes!("../../../assets/fonts/Barlow600.ttf");
    let text: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: every object made here is taken out of use and freed before the end.
    unsafe {
        let mut n = 0u32;
        let font = AddFontMemResourceEx(FONT.as_ptr().cast(), FONT.len() as u32, None, &mut n);
        let dc = CreateCompatibleDC(None);
        let name = w!("Barlow SemiBold");
        let f = CreateFontW(
            -size, 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, name,
        );
        let was = SelectObject(dc, f.into());
        let mut z = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &text, &mut z);
        let out = bitmap(dc, z.cx, z.cy).map(|(b, bits)| {
            let old = SelectObject(dc, b.into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00ff_ffff));
            let _ = TextOutW(dc, 0, 0, &text);
            let _ = GdiFlush();
            let px = std::slice::from_raw_parts(bits, (z.cx * z.cy * 4) as usize);
            let a = px.chunks_exact(4).map(|p| p[1]).collect();
            SelectObject(dc, old);
            let _ = DeleteObject(b.into());
            (a, z.cx, z.cy)
        });
        SelectObject(dc, was);
        let _ = DeleteObject(f.into());
        let _ = DeleteDC(dc);
        if !font.is_invalid() {
            let _ = RemoveFontMemResourceEx(font);
        }
        out
    }
}
/// An empty picture, top row first. Its bytes live as long as it does.
unsafe fn bitmap(dc: HDC, w: i32, h: i32) -> Option<(HBITMAP, *mut u8)> {
    if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) {
        return None;
    }
    let about = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let b = unsafe { CreateDIBSection(Some(dc), &about, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    (!bits.is_null()).then_some((b, bits.cast()))
}
/// A screen that is gone, or a closed window, falls back to the window in front.
unsafe fn screen_for(on: On) -> W<(HMONITOR, MONITORINFO)> {
    // SAFETY: Windows checks these handles; the answer goes to a local value.
    unsafe {
        let about = |s: HMONITOR| {
            let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            GetMonitorInfoW(s, &mut m).as_bool().then_some((s, m))
        };
        let of = |h: HWND| about(MonitorFromWindow(h, MONITOR_DEFAULTTONULL));
        let wanted = match on {
            On::Screen(s) => about(HMONITOR(s as _)),
            On::Window(h) => of(HWND(h as _)),
            On::Front => None,
        };
        wanted
            .or_else(|| about(MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY)))
            .ok_or_else(windows::core::Error::from_thread)
    }
}
/// Bigger on a 4K screen, but not on one that only stands upright.
fn size_for(dpi: u32, s: RECT) -> f32 {
    let short = (s.bottom - s.top).min(s.right - s.left) as f32;
    (dpi as f32 / 96.0).max(short / 1080.0).clamp(1.0, 4.0)
}
/// Where the sign's left top corner goes on a screen.
fn spot(place: &str, s: RECT, w: i32, h: i32, edge: i32) -> (i32, i32) {
    let x = if place.ends_with("left") {
        s.left + edge
    } else if place.ends_with("right") {
        s.right - w - edge
    } else {
        (s.left + s.right - w) / 2
    };
    let low = place.starts_with("bottom");
    (x, if low { s.bottom - h - edge } else { s.top + edge })
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}
fn run(text: &str, place: &str, on: On, logo: &[u8], glide: bool, mine: u32) -> W<()> {
    if logo.len() != LOGO * LOGO * 4 {
        return Ok(());
    }
    // SAFETY: the window and all pictures belong to this thread and end with it.
    unsafe {
        // Real pixels, also on a screen with enlarged text.
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let (screen, m) = screen_for(on)?;
        let (mut dpi, mut same) = (96, 96);
        let _ = GetDpiForMonitor(screen, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
        let all = m.rcMonitor;
        let scale = size_for(dpi, all);
        let Some(pic) = draw(text, logo, scale) else {
            return Ok(());
        };
        let (x, y) = spot(place, all, pic.w, pic.h, (20.0 * scale) as i32);
        let inst = GetModuleHandleW(None)?;
        let class = w!("ReplayClipStudioSign");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: inst.into(),
            lpszClassName: class,
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class,
            w!("Clip saved"),
            WS_POPUP,
            x,
            y,
            pic.w,
            pic.h,
            None,
            None,
            Some(inst.into()),
            None,
        )?;
        let shown = (|| {
            if !IN_RECORDINGS.load(Ordering::Relaxed) {
                // Before Windows 10 version 2004 this fails. Then there is no sign, because
                // it would end up in the next clip.
                SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)?;
            }
            let dc = CreateCompatibleDC(None);
            let Some((b, bits)) = bitmap(dc, pic.w, pic.h) else {
                let _ = DeleteDC(dc);
                return Ok(());
            };
            std::ptr::copy_nonoverlapping(pic.px.as_ptr(), bits, pic.px.len());
            let was = SelectObject(dc, b.into());
            let r = play(hwnd, dc, &pic, (x, y), scale, place.starts_with("bottom"), glide, mine);
            SelectObject(dc, was);
            let _ = DeleteObject(b.into());
            let _ = DeleteDC(dc);
            r
        })();
        let _ = DestroyWindow(hwnd);
        shown
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn play(hwnd: HWND, dc: HDC, pic: &Picture, at: (i32, i32), scale: f32, low: bool, glide: bool, mine: u32) -> W<()> {
    const IN: f32 = 0.16;
    const STAY: f32 = 2.0;
    const OUT: f32 = 0.22;
    let start = std::time::Instant::now();
    let (mut before, mut visible) = (-1i32, false);
    loop {
        let t = start.elapsed().as_secs_f32();
        if t >= IN + STAY + OUT || NEWEST.load(Ordering::SeqCst) != mine {
            return Ok(());
        }
        let on = if t < IN { t / IN } else { 1.0 - ((t - IN - STAY) / OUT).max(0.0) };
        let on = on * on * (3.0 - 2.0 * on);
        let alpha = (on * 255.0) as i32;
        // SAFETY: the window, its picture and these values live through the calls.
        unsafe {
            if alpha != before {
                before = alpha;
                let off = if glide && t < IN { ((1.0 - on) * 10.0 * scale) as i32 } else { 0 };
                let to = POINT { x: at.0, y: at.1 + if low { off } else { -off } };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    SourceConstantAlpha: alpha as u8,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                    ..Default::default()
                };
                let size = SIZE { cx: pic.w, cy: pic.h };
                let zero = POINT::default();
                UpdateLayeredWindow(hwnd, None, Some(&to), Some(&size), Some(dc), Some(&zero), COLORREF(0), Some(&blend), ULW_ALPHA)?;
                if !std::mem::replace(&mut visible, true) {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
            }
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        let still = t >= IN && t < IN + STAY;
        std::thread::sleep(Duration::from_millis(if still { 60 } else { 12 }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_sign_stays_on_its_screen() {
        let s = RECT { left: -1920, top: 0, right: 0, bottom: 1080 };
        assert_eq!(spot("top", s, 200, 48, 28), (-1060, 28));
        assert_eq!(spot("bottom-right", s, 200, 48, 28), (-228, 1004));
        assert_eq!(spot("top-left", s, 200, 48, 28), (-1892, 28));
        for (p, _) in PLACES {
            let (x, y) = spot(p, s, 200, 48, 28);
            assert!(x >= s.left && x + 200 <= s.right && y >= s.top && y + 48 <= s.bottom);
        }
    }
    #[test]
    fn an_upright_screen_does_not_make_it_bigger() {
        let r = |w, h| RECT { left: 0, top: 0, right: w, bottom: h };
        assert_eq!(size_for(96, r(1080, 1920)), 1.0);
        assert_eq!(size_for(96, r(1920, 1080)), 1.0);
        assert_eq!(size_for(96, r(3840, 2160)), 2.0);
        assert_eq!(size_for(144, r(1920, 1080)), 1.5);
    }
    #[test]
    fn every_screen_is_found_by_its_handle_and_a_lost_one_falls_back() {
        // SAFETY: only asks Windows about its screens.
        unsafe {
            for at in [(0, 0), (-500, 500), (5000, 500)] {
                let s = MonitorFromPoint(POINT { x: at.0, y: at.1 }, MONITOR_DEFAULTTONEAREST);
                if !s.is_invalid() {
                    assert_eq!(screen_for(On::Screen(s.0 as usize)).unwrap().0, s);
                    assert!(screen_for(On::Screen(12345)).is_ok());
                    assert!(screen_for(On::Window(12345)).is_ok());
                }
            }
        }
    }
    #[test]
    fn it_has_words_round_corners_and_grows_with_the_screen() {
        let logo = [255, 90, 38, 255].repeat(LOGO * LOGO);
        let a = draw("Clip saved", &logo, 1.0).unwrap();
        let b = draw("Clip saved", &logo, 2.0).unwrap();
        assert_eq!((a.h, b.h), (32, 64));
        assert!((b.w - 2 * a.w).abs() <= 8, "{} {}", a.w, b.w);
        assert_eq!(a.px[3], 0, "corners are see-through");
        assert!(a.px.chunks_exact(4).filter(|p| p[0] > 200 && p[2] > 200).count() > 40, "words");
        // Windows wants colors no stronger than how solid the pixel is.
        assert!(a.px.chunks_exact(4).all(|p| p[..3].iter().all(|c| *c <= p[3])));
        if let Some(dir) = std::env::var_os("SIGN_OUT") {
            let mut f = format!("P7\nWIDTH {}\nHEIGHT {}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n", b.w, b.h).into_bytes();
            f.extend(b.px.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]));
            std::fs::write(dir, f).unwrap();
        }
    }
}
