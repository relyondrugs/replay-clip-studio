//! Register a Windows shortcut on its own Win32 message queue.
use crate::hotkey::{Binding, Hotkey};
use std::{
    ffi::c_void,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};
#[repr(C)]
#[derive(Default)]
struct Msg {
    hwnd: *mut c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    x: i32,
    y: i32,
    private: u32,
}
#[link(name = "user32")]
unsafe extern "system" {
    fn PeekMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32, remove: u32) -> i32;
    fn GetMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32) -> i32;
    fn PostThreadMessageW(id: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
}
const WM_QUIT: u32 = 0x0012;
pub struct Shortcut {
    id: u32,
    hit: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Shortcut {
    pub fn start(binding: Binding) -> io::Result<Self> {
        let hit = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&hit);
        Self::launch(binding, hit, move || flag.store(true, Ordering::Release))
    }
    /// Register a direct callback on the Windows message-queue thread. No GUI
    /// redraw or `take()` is needed. Keep the callback brief: hand off work to a
    /// worker rather than doing the export here. A panic disables the shortcut.
    pub fn start_with_handler(
        binding: Binding,
        handler: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        Self::launch(binding, Arc::new(AtomicBool::new(false)), handler)
    }
    fn launch(
        binding: Binding,
        hit: Arc<AtomicBool>,
        handler: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        binding.validate()?;
        let active = Arc::new(AtomicBool::new(true));
        let running = Arc::clone(&active);
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("clip-hotkey".into())
            .spawn(move || {
                let mut m = Msg::default();
                unsafe {
                    PeekMessageW(&mut m, null_mut(), 0, 0, 0);
                }
                let h = match unsafe { Hotkey::register(null_mut(), 1, binding) } {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                if tx.send(Ok(unsafe { GetCurrentThreadId() })).is_err() {
                    return;
                }
                while running.load(Ordering::Acquire)
                    && unsafe { GetMessageW(&mut m, null_mut(), 0, 0) } > 0
                {
                    if running.load(Ordering::Acquire)
                        && h.matches(m.message, m.wparam, m.lparam)
                        && catch_unwind(AssertUnwindSafe(&handler)).is_err()
                    {
                        break;
                    }
                }
                // Release on the registration thread before marking this shortcut inactive.
                drop(h);
                running.store(false, Ordering::Release);
            })?;
        let id = rx
            .recv()
            .map_err(|_| io::Error::other("Windows shortcut worker stopped."))??;
        Ok(Self {
            id,
            hit,
            active,
            worker: Some(worker),
        })
    }
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }
    /// Legacy coalesced delivery. Always false for a direct callback registration.
    pub fn take(&self) -> bool {
        self.hit.swap(false, Ordering::AcqRel)
    }
}
impl Drop for Shortcut {
    fn drop(&mut self) {
        let Some(t) = self.worker.take() else {
            return;
        };
        if self.active.swap(false, Ordering::AcqRel) {
            // Wake an idle queue; if it is full the loop observes active=false
            // before invoking any additional callbacks.
            unsafe {
                PostThreadMessageW(self.id, WM_QUIT, 0, 0);
            }
        }
        // A callback is permitted to drop its own handle; joining self would deadlock.
        if t.thread().id() != thread::current().id() {
            let _ = t.join();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkey::{CTRL, SHIFT, WM_HOTKEY};
    #[test]
    #[ignore = "temporarily registers a real F24 test shortcut"]
    fn own_queue_and_release() {
        let b = Binding {
            modifiers: CTRL | SHIFT,
            vk: 0x87,
        };
        let h = Shortcut::start(b).unwrap();
        assert_eq!(Shortcut::start(b).err().unwrap().raw_os_error(), Some(1409));
        assert_ne!(
            unsafe {
                PostThreadMessageW(h.id, WM_HOTKEY, 1, ((b.vk << 16) | b.modifiers) as isize)
            },
            0
        );
        let t = std::time::Instant::now();
        while !h.take() {
            assert!(t.elapsed().as_secs() < 2);
            thread::sleep(std::time::Duration::from_millis(5));
        }
        drop(h);
        drop(Shortcut::start(b).unwrap());
    }

    #[test]
    #[ignore = "temporarily registers a private F24 test binding; no keystrokes generated"]
    fn direct_callback_without_ui_and_panic_release() {
        use std::time::Duration;
        let b = Binding {
            modifiers: crate::hotkey::ALT | CTRL | SHIFT,
            vk: 0x87,
        };
        let own = thread::current().id();
        let (events, rx) = mpsc::channel();
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let h = Shortcut::start_with_handler(b, move || {
            let n = attempts.fetch_add(1, Ordering::Relaxed);
            events.send((n, thread::current().id())).unwrap();
            if n == 1 {
                panic!("intentional synthetic callback failure");
            }
        })
        .unwrap();
        let post = |id: usize, binding: Binding| {
            assert_ne!(
                unsafe {
                    PostThreadMessageW(
                        h.id,
                        WM_HOTKEY,
                        id,
                        ((binding.vk << 16) | binding.modifiers) as isize,
                    )
                },
                0
            );
        };
        post(2, b); // unrelated ID; queue ordering means it must be ignored
        post(
            1,
            Binding {
                modifiers: CTRL,
                vk: 0x87,
            },
        ); // unrelated binding
        post(1, b);
        let (count, worker) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(count, 0);
        assert_ne!(worker, own);
        assert!(!h.take());
        post(1, b);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            (1, worker)
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while h.is_active() {
            assert!(std::time::Instant::now() < deadline);
            thread::yield_now();
        }
        drop(h);
        let fresh = Shortcut::start_with_handler(b, || {}).unwrap();
        drop(fresh);
    }
}
