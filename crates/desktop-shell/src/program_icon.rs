//! The picture a program or icon file already has on this PC.
use super::wide;
use std::path::Path;
use windows::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

const N: usize = 48;

/// 48 by 48 pixels, red green blue alpha, not multiplied.
pub fn program_icon(file: &Path, index: i32) -> Option<Vec<u8>> {
    let mut name = [0u16; 260];
    let w = wide(file);
    name.get_mut(..w.len())?.copy_from_slice(&w);
    let mut icons = [HICON::default()];
    // SAFETY: the name ends with a zero, and the icon and its two pictures are freed here.
    unsafe {
        let got = PrivateExtractIconsW(&name, index, N as i32, N as i32, Some(&mut icons), None, 0);
        if got == 0 || got == u32::MAX || icons[0].is_invalid() {
            return None;
        }
        let mut info = ICONINFO::default();
        let ok = GetIconInfo(icons[0], &mut info).is_ok();
        let _ = DestroyIcon(icons[0]);
        if !ok {
            return None;
        }
        let color = (!info.hbmColor.is_invalid()).then(|| pixels(info.hbmColor)).flatten();
        let mask = pixels(info.hbmMask);
        for b in [info.hbmColor, info.hbmMask] {
            if !b.is_invalid() {
                let _ = DeleteObject(b.into());
            }
        }
        let mut px = color?;
        // Old icons keep what is see-through in a second picture.
        let plain = px.chunks_exact(4).all(|p| p[3] == 0);
        for (i, p) in px.chunks_exact_mut(4).enumerate() {
            p.swap(0, 2);
            if plain {
                p[3] = if mask.as_ref().is_some_and(|m| m[i * 4] != 0) { 0 } else { 255 };
            }
        }
        px.chunks_exact(4).any(|p| p[3] != 0).then_some(px)
    }
}
unsafe fn pixels(b: HBITMAP) -> Option<Vec<u8>> {
    let mut px = vec![0u8; N * N * 4];
    let mut about = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: N as i32,
            biHeight: -(N as i32),
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: the buffer holds exactly the asked picture.
    unsafe {
        let dc = GetDC(None);
        let n = GetDIBits(dc, b, 0, N as u32, Some(px.as_mut_ptr().cast()), &mut about, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        (n == N as i32).then_some(px)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_own_program_has_an_icon_and_a_text_file_has_none() {
        let sys = std::env::var("SystemRoot").unwrap();
        let px = program_icon(&Path::new(&sys).join("explorer.exe"), 0).unwrap();
        assert_eq!(px.len(), N * N * 4);
        assert!(program_icon(&Path::new(&sys).join("win.ini"), 0).is_none());
        assert!(program_icon(Path::new(r"C:\no such file.exe"), 0).is_none());
    }
}
