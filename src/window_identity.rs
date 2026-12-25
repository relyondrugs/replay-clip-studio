//! Metadata-only process pin for an explicitly selected top-level window.
//!
//! No window enumeration, title matching, capture, desktop fallback or process
//! memory access. A process pin does NOT prevent HWND reuse inside the same live
//! process. Bind and retain exactly one WGC GraphicsCaptureItem at selection,
//! subscribe to Closed, validate around binding, and revoke on loss or resize.
//! Never silently re-open a numeric HWND. A new choice requires a new pin.

use crate::window_targets::WindowTarget;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct PinnedWindowIdentity {
    // WindowTarget::is_valid ignores the title; do not retain an application caption.
    selected: WindowTarget,
    process: platform::Process,
    creation: u64,
    revoked: AtomicBool,
}

impl PinnedWindowIdentity {
    /// Pin one choice at selection time, not a value loaded from an old session.
    /// The process handle is non-inheritable and held until this object is dropped.
    pub fn pin(target: &WindowTarget) -> io::Result<Self> {
        if target.hwnd == 0 || target.pid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Missing window or process identity",
            ));
        }
        if !target.exists() {
            return Err(io::Error::other("Selected window is no longer eligible"));
        }
        let process = platform::Process::open(target.pid)?;
        process.check_live(target.pid)?;
        let creation = process.creation_time()?;
        if creation == 0 {
            return Err(io::Error::other("No process creation time"));
        }
        let result = Self {
            selected: WindowTarget {
                hwnd: target.hwnd,
                pid: target.pid,
                title: String::new(),
            },
            process,
            creation,
            revoked: AtomicBool::new(false),
        };
        // Recheck after OpenProcess/GetProcessTimes; those are not atomic with
        // window-owner queries. There is deliberately no alternate window path.
        if !result.still_there() {
            return Err(io::Error::other("Selected window is no longer eligible"));
        }
        Ok(result)
    }

    pub fn hwnd(&self) -> usize {
        self.selected.hwnd
    }
    pub fn pid(&self) -> u32 {
        self.selected.pid
    }

    /// Absolute process birth FILETIME (100 ns since 1601 UTC), not the QPC
    /// media timestamp. Reading it does not identify an individual window.
    pub fn creation_filetime(&self) -> u64 {
        self.creation
    }

    pub fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
    }

    /// Reject on any observed loss. Even if the numeric HWND or PID reappears,
    /// this pin stays revoked. Call revoke also from the WGC item's Closed event.
    pub fn revalidate(&self) -> io::Result<()> {
        if self.revoked.load(Ordering::Acquire) {
            return Err(io::Error::other("Selection revoked"));
        }
        let result = (|| {
            self.process.check_live(self.pid())?;
            if !self.selected.is_valid() {
                return Err(io::Error::other(
                    "Selected window lost or no longer eligible",
                ));
            }
            // Holding the same process kernel object fixes its creation FILETIME.
            self.process.check_live(self.pid())?;
            if self.revoked.load(Ordering::Acquire) {
                return Err(io::Error::other("Selection revoked"));
            }
            Ok(())
        })();
        if result.is_err() {
            self.revoke();
        }
        result
    }

    /// The same window of the same running program. Being minimised or hidden for a
    /// while does not change what was picked, so it never revokes the pick.
    pub fn still_there(&self) -> bool {
        !self.revoked.load(Ordering::Acquire)
            && self.process.check_live(self.pid()).is_ok()
            && self.selected.exists()
    }

    pub fn is_valid(&self) -> bool {
        self.revalidate().is_ok()
    }
}

#[cfg(windows)]
mod platform {
    use std::{
        ffi::c_void,
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    type Handle = *mut c_void;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_TIMEOUT: u32 = 258;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_FAILED: u32 = u32::MAX;

    #[repr(C)]
    #[derive(Default)]
    struct Filetime {
        low: u32,
        high: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn GetProcessId(process: Handle) -> u32;
        fn WaitForSingleObject(obj: Handle, ms: u32) -> u32;
        fn GetProcessTimes(
            process: Handle,
            born: *mut Filetime,
            exit: *mut Filetime,
            kernel: *mut Filetime,
            user: *mut Filetime,
        ) -> i32;
    }

    pub(super) struct Process(OwnedHandle);

    fn filetime_value(file: Filetime) -> u64 {
        ((file.high as u64) << 32) | file.low as u64
    }

    fn read_creation(handle: Handle) -> io::Result<u64> {
        let (mut born, mut exit, mut kernel, mut user) = Default::default();
        if unsafe { GetProcessTimes(handle, &mut born, &mut exit, &mut kernel, &mut user) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(filetime_value(born))
    }

    impl Process {
        pub(super) fn open(pid: u32) -> io::Result<Self> {
            if pid == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Missing process identity",
                ));
            }
            let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) };
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            // OpenProcess returns one real, owned HANDLE, released by OwnedHandle::drop.
            Ok(Self(unsafe { OwnedHandle::from_raw_handle(h) }))
        }
        pub(super) fn creation_time(&self) -> io::Result<u64> {
            read_creation(self.0.as_raw_handle())
        }
        pub(super) fn check_live(&self, pid: u32) -> io::Result<()> {
            let h = self.0.as_raw_handle();
            let actual = unsafe { GetProcessId(h) };
            if actual == 0 {
                return Err(io::Error::last_os_error());
            }
            if actual != pid {
                return Err(io::Error::other("Selected process identity changed"));
            }
            match unsafe { WaitForSingleObject(h, 0) } {
                WAIT_TIMEOUT => Ok(()),
                WAIT_OBJECT_0 => Err(io::Error::other("Selected process exited")),
                WAIT_FAILED => Err(io::Error::last_os_error()),
                _ => Err(io::Error::other("Unknown process wait state")),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> Handle;
            fn GetHandleInformation(handle: Handle, flags: *mut u32) -> i32;
        }

        #[test]
        fn private_own_process_handle_matches_kernel_birth_time_and_is_not_inheritable() {
            // Quiet background test: exclusively this test process, no UI and no pixels.
            let own = std::process::id();
            let process = Process::open(own).unwrap();
            assert!(process.check_live(own).is_ok());
            assert!(process.check_live(own.wrapping_add(1)).is_err());
            let birth = process.creation_time().unwrap();
            assert_ne!(birth, 0);
            assert_eq!(
                birth,
                read_creation(unsafe { GetCurrentProcess() }).unwrap()
            );
            let mut flags = 0;
            assert_ne!(
                unsafe { GetHandleInformation(process.0.as_raw_handle(), &mut flags) },
                0
            );
            assert_eq!(flags & 1, 0);
        }
        #[test]
        fn filetime_conversion_uses_both_unsigned_halves() {
            assert_eq!(
                filetime_value(Filetime {
                    low: 0xffff_fffe,
                    high: 0x8abc_def0
                }),
                0x8abc_def0_ffff_fffe
            );
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::io;
    pub(super) struct Process;
    fn unsupported() -> io::Error {
        io::Error::new(io::ErrorKind::Unsupported, "Windows process metadata only")
    }
    impl Process {
        pub(super) fn open(_: u32) -> io::Result<Self> {
            Err(unsupported())
        }
        pub(super) fn check_live(&self, _: u32) -> io::Result<()> {
            Err(unsupported())
        }
        pub(super) fn creation_time(&self) -> io::Result<u64> {
            Err(unsupported())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zero_source_is_rejected_without_asking_for_another_window() {
        for (hwnd, pid) in [(0, 0), (0, std::process::id()), (1, 0)] {
            let selected = WindowTarget {
                hwnd,
                pid,
                title: "not an identity".into(),
            };
            assert!(matches!(PinnedWindowIdentity::pin(&selected),
                Err(ref e) if e.kind() == io::ErrorKind::InvalidInput));
        }
    }
}
