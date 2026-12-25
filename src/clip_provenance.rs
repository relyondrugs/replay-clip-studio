//! Capture-time provenance for independently recorded audio stems.
//!
//! The muxer, not the importer, supplies stem indices after it verifies the finished
//! file. No paths, endpoint IDs or user labels are serialized. Use a dedicated local
//! app-data store owned by the current Windows user, never a manifest beside a download.
//! Content-identical copies intentionally resolve to the same entry. A new/different
//! file, a damaged manifest or a manifest copied from a different account fails closed.
//! This is not a sandbox against malicious programs already running as the same user.
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum StemRole {
    Game = 1,
    Chat = 2,
    Mic = 3,
    Media = 4,
    Aux = 5,
    Other = 6,
}
impl StemRole {
    pub fn label(self) -> &'static str {
        match self {
            Self::Game => "Game",
            Self::Chat => "Chat",
            Self::Mic => "Mic",
            Self::Media => "Media",
            Self::Aux => "Aux",
            Self::Other => "Other",
        }
    }
    fn decode(n: u8) -> io::Result<Self> {
        Ok(match n {
            1 => Self::Game,
            2 => Self::Chat,
            3 => Self::Mic,
            4 => Self::Media,
            5 => Self::Aux,
            6 => Self::Other,
            _ => return Err(bad("unknown stem role")),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stem {
    pub index: u32,
    pub role: StemRole,
}

#[derive(Debug)]
pub struct VerifiedClip {
    path: PathBuf,
    _handle: File,
    stems: Vec<Stem>,
}
impl VerifiedClip {
    pub fn source(&self) -> &Path {
        &self.path
    }
    pub fn stems(&self) -> &[Stem] {
        &self.stems
    }
}

const MAGIC: &[u8; 8] = b"RCSSTEMS";
const MAX_STEMS: usize = 64;
const HEADER: usize = 52;
fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
#[derive(Debug, PartialEq, Eq)]
struct Identity {
    len: u64,
    digest: [u8; 32],
}

fn valid(stems: &[Stem]) -> io::Result<()> {
    if stems.len() > MAX_STEMS
        || stems.iter().any(|s| s.index >= 128)
        || stems.windows(2).any(|w| w[0].index >= w[1].index)
    {
        return Err(bad("invalid, duplicated, or noncanonical stem indices"));
    }
    Ok(())
}
fn pack(id: &Identity, stems: &[Stem]) -> io::Result<Vec<u8>> {
    let mut sorted = stems.to_vec();
    sorted.sort_by_key(|s| s.index);
    valid(&sorted)?;
    if id.len == 0 {
        return Err(bad("empty clip"));
    }
    let mut v = Vec::with_capacity(HEADER + sorted.len() * 5);
    v.extend_from_slice(MAGIC);
    v.extend([1, 0]); // version, reserved flags
    v.extend((sorted.len() as u16).to_le_bytes());
    v.extend(id.len.to_le_bytes());
    v.extend(id.digest);
    for s in sorted {
        v.extend(s.index.to_le_bytes());
        v.push(s.role as u8);
    }
    Ok(v)
}
fn parse(v: &[u8], id: &Identity) -> io::Result<Vec<Stem>> {
    if v.len() < HEADER || &v[..8] != MAGIC || v[8] != 1 || v[9] != 0 {
        return Err(bad("unrecognized stem manifest"));
    }
    let n = u16::from_le_bytes([v[10], v[11]]) as usize;
    if n > MAX_STEMS || v.len() != HEADER + 5 * n {
        return Err(bad("invalid manifest size"));
    }
    if id.len == 0 || v[12..20] != id.len.to_le_bytes() || v[20..52] != id.digest {
        return Err(bad("manifest does not match clip contents"));
    }
    let mut vout = Vec::with_capacity(n);
    for rec in v[HEADER..].chunks_exact(5) {
        vout.push(Stem {
            index: u32::from_le_bytes(rec[..4].try_into().unwrap()),
            role: StemRole::decode(rec[4])?,
        });
    }
    valid(&vout)?;
    Ok(vout)
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::{
        ffi::c_void,
        fs::{self, OpenOptions},
        io::{Read, Write},
        os::windows::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
        ptr::{null, null_mut},
        sync::atomic::{AtomicU64, Ordering},
    };
    type Handle = *mut c_void;
    #[repr(C)]
    struct Blob {
        size: u32,
        data: *mut u8,
    }
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptOpenAlgorithmProvider(
            h: *mut Handle,
            alg: *const u16,
            imp: *const u16,
            flags: u32,
        ) -> i32;
        fn BCryptCloseAlgorithmProvider(h: Handle, flags: u32) -> i32;
        fn BCryptCreateHash(
            alg: Handle,
            h: *mut Handle,
            obj: *mut u8,
            objlen: u32,
            secret: *const u8,
            secretlen: u32,
            flags: u32,
        ) -> i32;
        fn BCryptHashData(h: Handle, data: *const u8, n: u32, flags: u32) -> i32;
        fn BCryptFinishHash(h: Handle, out: *mut u8, n: u32, flags: u32) -> i32;
        fn BCryptDestroyHash(h: Handle) -> i32;
    }
    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            input: *const Blob,
            desc: *const u16,
            extra: *const Blob,
            reserved: Handle,
            prompt: Handle,
            flags: u32,
            out: *mut Blob,
        ) -> i32;
        fn CryptUnprotectData(
            input: *const Blob,
            desc: *mut *mut u16,
            extra: *const Blob,
            reserved: Handle,
            prompt: Handle,
            flags: u32,
            out: *mut Blob,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(h: Handle) -> Handle;
        fn MoveFileW(src: *const u16, dst: *const u16) -> i32;
    }
    fn nt(status: i32) -> io::Result<()> {
        if status < 0 {
            Err(io::Error::other(format!(
                "Windows SHA-256 provider status 0x{:08x}",
                status as u32
            )))
        } else {
            Ok(())
        }
    }
    struct Alg(Handle);
    impl Drop for Alg {
        fn drop(&mut self) {
            unsafe {
                BCryptCloseAlgorithmProvider(self.0, 0);
            }
        }
    }
    struct Hash(Handle);
    impl Drop for Hash {
        fn drop(&mut self) {
            unsafe {
                BCryptDestroyHash(self.0);
            }
        }
    }
    fn hash(file: &mut File) -> io::Result<Identity> {
        let initial = file.metadata()?.len();
        if initial == 0 {
            return Err(bad("empty clip"));
        }
        let mut alg = null_mut();
        let alg_id: Vec<u16> = "SHA256".encode_utf16().chain([0]).collect();
        nt(unsafe { BCryptOpenAlgorithmProvider(&mut alg, alg_id.as_ptr(), null(), 0) })?;
        let alg = Alg(alg);
        let mut h = null_mut();
        // CNG allocates and releases its own hash object on supported Windows versions.
        nt(unsafe { BCryptCreateHash(alg.0, &mut h, null_mut(), 0, null(), 0, 0) })?;
        let h = Hash(h);
        let mut buf = vec![0u8; 128 * 1024];
        let mut len = 0u64;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            nt(unsafe { BCryptHashData(h.0, buf.as_ptr(), n as u32, 0) })?;
            len += n as u64;
        }
        if initial != len {
            return Err(bad("clip changed while fingerprinting"));
        }
        let mut digest = [0; 32];
        nt(unsafe { BCryptFinishHash(h.0, digest.as_mut_ptr(), 32, 0) })?;
        Ok(Identity { len, digest })
    }

    // CurrentUser scope (NOT CRYPTPROTECT_LOCAL_MACHINE); disallow UI. Entropy here is
    // a public application domain separator, not a secret. DPAPI owns the real keys.
    fn protect(bytes: &[u8], seal: bool) -> io::Result<Vec<u8>> {
        const ENTROPY: &[u8] = b"Replay Clip Studio / capture stem map v1";
        let blob = |x: &[u8]| Blob {
            size: x.len() as u32,
            data: x.as_ptr().cast_mut(),
        };
        let input = blob(bytes);
        let extra = blob(ENTROPY);
        let mut out = Blob {
            size: 0,
            data: null_mut(),
        };
        let ok = unsafe {
            if seal {
                CryptProtectData(&input, null(), &extra, null_mut(), null_mut(), 1, &mut out)
            } else {
                CryptUnprotectData(
                    &input,
                    null_mut(),
                    &extra,
                    null_mut(),
                    null_mut(),
                    1,
                    &mut out,
                )
            }
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        struct Local(Handle);
        impl Drop for Local {
            fn drop(&mut self) {
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
        let _owned = Local(out.data.cast());
        if out.data.is_null() || out.size == 0 || out.size > 4096 {
            return Err(bad("invalid protected manifest length"));
        }
        Ok(unsafe { std::slice::from_raw_parts(out.data, out.size as usize) }.to_vec())
    }

    fn ordinary_file(path: &Path) -> io::Result<File> {
        // Open the reparse point itself, not a target chosen by the input; deny writers
        // and deleters for the lifetime of this handle, allow FFmpeg/FFprobe readers.
        let f = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(0x0020_0000)
            .open(path)?;
        let m = f.metadata()?;
        if !m.is_file() || m.file_attributes() & 0x400 != 0 {
            return Err(bad("not a regular local file"));
        }
        Ok(f)
    }

    fn fingerprint(clip: &Path) -> io::Result<(File, PathBuf, Identity)> {
        // Check the selected leaf BEFORE canonicalization resolves any symlink.
        if fs::symlink_metadata(clip)?.file_attributes() & 0x400 != 0 {
            return Err(bad("reparse clip is not eligible"));
        }
        let mut f = ordinary_file(clip)?;
        let path = clip.canonicalize()?;
        let id = hash(&mut f)?;
        Ok((f, path, id))
    }
    fn entry(store: &Path, id: &Identity) -> io::Result<PathBuf> {
        let meta = fs::symlink_metadata(store)?;
        if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
            return Err(bad("expected a dedicated ordinary local store directory"));
        }
        let hex: String = id.digest.iter().map(|b| format!("{b:02x}")).collect();
        Ok(store.canonicalize()?.join(format!("v1-{hex}.rcsp")))
    }

    static SERIAL: AtomicU64 = AtomicU64::new(0);
    struct Stage(PathBuf);
    impl Drop for Stage {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
        let root = path.parent().ok_or_else(|| bad("missing store"))?;
        let mut stage = None;
        for _ in 0..64 {
            let temp = root.join(format!(
                ".stem-{}-{}.pending",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .share_mode(0)
                .open(&temp)
            {
                Ok(f) => {
                    stage = Some((f, Stage(temp)));
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        let (mut f, temp) = stage.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "no temporary filename available",
            )
        })?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let src = wide(&temp.0);
        let dst = wide(path);
        // Atomic publication on the same volume; cannot replace an existing manifest.
        if unsafe { MoveFileW(src.as_ptr(), dst.as_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    pub(super) fn write_new(store: &Path, clip: &Path, stems: &[Stem]) -> io::Result<PathBuf> {
        let (_guard, _path, id) = fingerprint(clip)?;
        let sealed = protect(&pack(&id, stems)?, true)?;
        fs::create_dir_all(store)?;
        let dest = entry(store, &id)?;
        publish(&dest, &sealed)?;
        Ok(dest)
    }
    pub(super) fn open_verified(store: &Path, clip: &Path) -> io::Result<VerifiedClip> {
        let (handle, path, id) = fingerprint(clip)?;
        let mut f = ordinary_file(&entry(store, &id)?)?;
        if f.metadata()?.len() > 4096 {
            return Err(bad("oversize protected record"));
        }
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes)?;
        if bytes.is_empty() {
            return Err(bad("empty protected record"));
        }
        let stems = parse(&protect(&bytes, false)?, &id)?;
        Ok(VerifiedClip {
            path,
            _handle: handle,
            stems,
        })
    }
    #[cfg(test)]
    pub(super) fn digest_for_test(file: &Path) -> io::Result<[u8; 32]> {
        Ok(fingerprint(file)?.2.digest)
    }
}

/// Muxer-only, after successful output verification. Never call for guessed tracks,
/// imports or a selected source's default mix. Fails rather than replacing any entry.
pub fn write_new(store: &Path, clip: &Path, stems: &[Stem]) -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        win::write_new(store, clip, stems)
    }
    #[cfg(not(windows))]
    {
        let _ = (store, clip, stems);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows provenance store required",
        ))
    }
}

/// Keep the returned handle alive through export so another writer cannot silently
/// change/replace the registered source between verification and the worker's reads.
pub fn open_verified(store: &Path, clip: &Path) -> io::Result<VerifiedClip> {
    #[cfg(windows)]
    {
        win::open_verified(store, clip)
    }
    #[cfg(not(windows))]
    {
        let _ = (store, clip);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows provenance store required",
        ))
    }
}
/// Display/inspection convenience only. Use open_verified again for an actual export.
pub fn read_verified(store: &Path, clip: &Path) -> io::Result<Vec<Stem>> {
    Ok(open_verified(store, clip)?.stems)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> (Identity, Vec<Stem>) {
        (
            Identity {
                len: 123,
                digest: [0x5a; 32],
            },
            vec![
                Stem {
                    index: 1,
                    role: StemRole::Game,
                },
                Stem {
                    index: 4,
                    role: StemRole::Mic,
                },
            ],
        )
    }
    #[test]
    fn strict_versioned_layout_and_roles() {
        let (id, stems) = sample();
        let v = pack(&id, &stems).unwrap();
        assert_eq!(parse(&v, &id).unwrap(), stems);
        for offset in [0, 8, 9, 10, 11, 12, 20, 51, 56] {
            let mut w = v.clone();
            w[offset] ^= 0xff;
            assert!(parse(&w, &id).is_err(), "byte {offset}");
        }
        let mut w = v.clone();
        w[57..61].copy_from_slice(&1u32.to_le_bytes());
        assert!(parse(&w, &id).is_err());
        assert!(parse(&v[..v.len() - 1], &id).is_err());
        let mut w = v.clone();
        w.push(0);
        assert!(parse(&w, &id).is_err());
        assert!(pack(&id, &[stems[0], stems[0]]).is_err());
        assert!(
            pack(
                &id,
                &[Stem {
                    index: 128,
                    role: StemRole::Other
                }]
            )
            .is_err()
        );
    }
    #[cfg(windows)]
    #[test]
    fn windows_store_refuses_tamper_changed_clip_and_overwrite() -> io::Result<()> {
        use std::{
            fs,
            time::{SystemTime, UNIX_EPOCH},
        };
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                // Only the files individually created by this test can be removed.
                if let Ok(entries) = fs::read_dir(self.0.join("store")) {
                    for f in entries.flatten() {
                        if f.file_type().is_ok_and(|k| k.is_file()) {
                            let _ = fs::remove_file(f.path());
                        }
                    }
                }
                let _ = fs::remove_dir(self.0.join("store"));
                for f in ["clip", "copy"] {
                    let _ = fs::remove_file(self.0.join(f));
                }
                let _ = fs::remove_dir(&self.0);
            }
        }
        let d = std::env::temp_dir().join(format!(
            "rcs-provenance-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&d)?;
        let _cleanup = Fixture(d.clone());
        let (src, copy, store) = (d.join("clip"), d.join("copy"), d.join("store"));
        fs::write(&src, b"abc")?;
        let digest = win::digest_for_test(&src)?;
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let (_, stems) = sample();
        let file = write_new(&store, &src, &stems)?;
        let sealed = fs::read(&file)?;
        assert_eq!(read_verified(&store, &src)?, stems);
        assert!(
            write_new(
                &store,
                &src,
                &[Stem {
                    index: 5,
                    role: StemRole::Other
                }]
            )
            .is_err()
        );
        assert_eq!(fs::read(&file)?, sealed);
        fs::copy(&src, &copy)?;
        assert_eq!(read_verified(&store, &copy)?, stems);
        let pin = open_verified(&store, &src)?;
        assert!(fs::OpenOptions::new().write(true).open(&src).is_err());
        assert_eq!(pin.stems(), stems.as_slice());
        drop(pin);
        fs::write(&src, b"abd")?;
        assert!(read_verified(&store, &src).is_err());
        fs::write(&src, b"abc")?;
        let mut corrupted = sealed;
        let last = corrupted.len() - 1;
        corrupted[last] ^= 1;
        fs::write(file, corrupted)?;
        assert!(read_verified(&store, &src).is_err());
        assert_eq!(fs::read(src)?, b"abc");
        Ok(())
    }
}
