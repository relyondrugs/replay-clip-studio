//! Before LoadLibrary, pin the approved artifact under a trusted absolute path.
//! Keep the guard alive until LoadLibrary has completed. This is not an installer
//! trust decision: publish only from a signed, ACL-protected package.
use std::{ffi::c_void, fs::{File, OpenOptions}, io::Read, os::windows::fs::{MetadataExt, OpenOptionsExt}, path::Path};

const PINNED_BYTES: usize = 6916608;
const SHA256: [u8;32] = [0xba,0xa8,0xc3,0x6e,0x47,0x50,0x70,0x51,0x47,0xba,0xb0,0x6e,0x64,0x7d,0x11,0x3d,0x81,0x39,0x4b,0x27,0x18,0x5a,0xf2,0x2a,0xa9,0xb2,0x6a,0x8f,0x62,0x2e,0xd4,0x72];
const FILE_SHARE_READ:u32=1;
const FILE_SHARE_WRITE:u32=2;
const READ_ATTRIBUTES:u32=0x80;
const REPARSE_POINT:u32=0x400;
const OPEN_REPARSE_POINT:u32=0x0020_0000;
const BACKUP_SEMANTICS:u32=0x0200_0000;
#[link(name="bcrypt")]
unsafe extern "system" {
    fn BCryptHash(alg:*mut c_void, secret:*const u8, secret_len:u32, input:*const u8, input_len:u32, out:*mut u8, out_len:u32)->i32;
}
fn digest(input:&[u8])->Result<[u8;32],String>{
    let len=u32::try_from(input.len()).map_err(|_|"Shim exceeds CNG limit")?;
    let mut out=[0u8;32];
    // BCRYPT_SHA256_ALG_HANDLE is the Windows 10+ SDK built-in pseudo-handle.
    // No private key or secret is used. Pointer/byte ranges remain valid for this call.
    let status=unsafe {BCryptHash(65usize as *mut c_void,std::ptr::null(),0,input.as_ptr(),len,out.as_mut_ptr(),32)};
    if status<0 {Err(format!("Windows SHA-256 verification failed: {status:#x}"))} else {Ok(out)}
}
pub(crate) struct PinnedShim {
    _file:File,
    _parents:Vec<File>,
}
#[cfg(feature="embedded")]
pub(crate) fn file_name()->String{
    format!("recorder-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}.dll",SHA256[0],SHA256[1],SHA256[2],SHA256[3],SHA256[4],SHA256[5])
}
pub(crate) fn pin_checked_shim(path:&Path)->Result<PinnedShim,String>{
    pin(path, PINNED_BYTES, &SHA256)
}
pub(crate) fn pin_parent_chain(path:&Path)->Result<Vec<File>,String>{
    if !path.is_absolute() || path.parent().is_none(){return Err("Expected an absolute file path".into())}
    let parents:Vec<_>=path.parent().unwrap().ancestors().collect();
    let mut held=Vec::with_capacity(parents.len());
    // Hold ancestors root-first with FILE_SHARE_WRITE but no FILE_SHARE_DELETE.
    // Other programs may still create/modify files. Only renaming/replacing an
    // ancestor of this exact path is excluded during the short verification/load.
    for p in parents.into_iter().rev(){
        let f=OpenOptions::new().access_mode(READ_ATTRIBUTES).share_mode(FILE_SHARE_READ|FILE_SHARE_WRITE)
            .custom_flags(BACKUP_SEMANTICS|OPEN_REPARSE_POINT).open(p)
            .map_err(|e|format!("Cannot stabilize approved directory: {e}"))?;
        let md=f.metadata().map_err(|e|e.to_string())?;
        if !md.is_dir() || md.file_attributes()&REPARSE_POINT!=0 {return Err("Unexpected redirected directory".into())}
        held.push(f);
    }
    Ok(held)
}
fn pin(path:&Path, length:usize, expected:&[u8;32])->Result<PinnedShim,String>{
    if !path.is_absolute() || path.parent().is_none() || length==0 || length>16*1024*1024 {
        return Err("Invalid approved shim path or size".into());
    }
    let held=pin_parent_chain(path)?;
    let mut f=OpenOptions::new().read(true).share_mode(FILE_SHARE_READ)
        .custom_flags(OPEN_REPARSE_POINT).open(path).map_err(|e|format!("Cannot pin recorder DLL: {e}"))?;
    let md=f.metadata().map_err(|e|e.to_string())?;
    if !md.is_file() || md.file_attributes()&REPARSE_POINT!=0 || md.len()!=length as u64 {
        return Err("Recorder DLL is not the approved plain file/size".into());
    }
    let mut bytes=vec![0;length];
    f.read_exact(&mut bytes).map_err(|e|format!("Cannot read pinned recorder DLL: {e}"))?;
    if digest(&bytes)?!=*expected {return Err("Recorder DLL SHA-256 does not match this Rust build".into())}
    Ok(PinnedShim{_file:f,_parents:held})
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs,io::Write};
    #[test] fn builtin_digest_matches_sha256_abc() {
        assert_eq!(digest(b"abc").unwrap(),[0xba,0x78,0x16,0xbf,0x8f,0x01,0xcf,0xea,0x41,0x41,0x40,0xde,0x5d,0xae,0x22,0x23,0xb0,0x03,0x61,0xa3,0x96,0x17,0x7a,0x9c,0xb4,0x10,0xff,0x61,0xf2,0x00,0x15,0xad]);
    }
    #[test] fn pinned_shim_is_read_verified_without_loading_it() {
        let root=crate::project_root().unwrap();
        let dll=root.join("native/abi-v2/replay_compositor_v2.dll").canonicalize().unwrap();
        drop(pin_checked_shim(&dll).unwrap());
    }
    #[test] fn wrong_digest_or_size_refused_and_write_lock_drops() {
        let sandbox=crate::project_root().unwrap().join(".work/tests").join(format!("pin-fixture-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir_all(&sandbox).unwrap();
        let p=sandbox.join("fixture.bin");
        let mut writer=File::create_new(&p).unwrap(); writer.write_all(b"sample").unwrap(); drop(writer);
        let sum=digest(b"sample").unwrap();
        assert!(pin(&p,7,&sum).is_err());
        assert!(pin(&p,6,&[0;32]).is_err());
        let guard=pin(&p,6,&sum).unwrap();
        assert!(OpenOptions::new().write(true).open(&p).is_err());
        assert!(File::open(&p).is_ok());
        drop(guard);
        drop(OpenOptions::new().write(true).open(&p).unwrap());
        fs::remove_file(&p).unwrap();fs::remove_dir(&sandbox).unwrap();
    }
}
