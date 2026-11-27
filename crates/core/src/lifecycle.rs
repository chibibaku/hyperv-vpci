use crate::check;
use std::{
    ffi::c_void,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

#[repr(C)]
struct Event {
    kind: u32,
    data: *const u16,
    operation: *mut c_void,
}

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetLastError() -> u32;
    fn CreateMutexW(attributes: *const c_void, owned: i32, name: *const u16) -> *mut c_void;
    fn CloseHandle(handle: *mut c_void) -> i32;
}

#[link(name = "computecore", kind = "raw-dylib")]
unsafe extern "system" {
    fn HcsSetComputeSystemCallback(
        system: *mut c_void,
        options: u32,
        context: *mut c_void,
        callback: Option<unsafe extern "system" fn(*const Event, *mut c_void)>,
    ) -> i32;
}

unsafe extern "system" fn event(event: *const Event, context: *mut c_void) {
    if event.is_null() {
        return;
    }
    let monitor = unsafe { &*context.cast::<Monitor>() };
    match unsafe { (*event).kind } {
        1 => monitor.exited.store(true, Ordering::Release),
        0x02000000 => monitor.disconnected.store(true, Ordering::Release),
        _ => {}
    }
}

/// Keep one host per runtime VM across processes and sessions.
pub struct VmLease(*mut c_void);

impl VmLease {
    pub fn new(runtime_id: &str) -> Result<Self, String> {
        let name = crate::wide(&format!(r"Global\VirtualPCI-{runtime_id}"));
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        let error = unsafe { GetLastError() };
        if handle.is_null() {
            return Err(format!("Cannot acquire VM host lease: Win32 {error}"));
        }
        let lease = Self(handle);
        if error == 183 {
            return Err("A VirtualPCI host is already attached to this runtime VM".into());
        }
        Ok(lease)
    }
}

impl Drop for VmLease {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

#[derive(Default)]
pub struct Monitor {
    exited: AtomicBool,
    disconnected: AtomicBool,
}

pub enum Stop {
    VmExited,
    Requested,
    ServiceDisconnected,
}

impl Monitor {
    /// The caller keeps the monitor alive until the HCS handle has closed.
    pub unsafe fn register(&self, system: *mut c_void) -> Result<(), String> {
        check("HcsSetComputeSystemCallback", unsafe {
            HcsSetComputeSystemCallback(
                system,
                0,
                std::ptr::from_ref(self).cast_mut().cast(),
                Some(event),
            )
        })
    }

    pub fn wait(&self, detach: &AtomicBool) -> Stop {
        loop {
            if self.vm_exited() {
                return Stop::VmExited;
            }
            if self.disconnected.load(Ordering::Acquire) {
                return Stop::ServiceDisconnected;
            }
            if detach.load(Ordering::Acquire) {
                return Stop::Requested;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn vm_exited(&self) -> bool {
        self.exited.load(Ordering::Acquire)
    }
}
