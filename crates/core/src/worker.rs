//! Experimental worker ABI, checked against this host's vmprox/vmwp symbols.
//! No class registration: obtain the existing worker and pass an IStream.
use crate::{check, wide};
use hdv::{GUID, pci::guid_from_string};
use std::{ffi::c_void, ptr::null_mut};

#[link(name = "ole32", kind = "raw-dylib")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, mode: u32) -> i32;
    fn CoUninitialize();
    fn CoInitializeSecurity(
        descriptor: *const c_void,
        service_count: i32,
        services: *const c_void,
        reserved1: *const c_void,
        authentication: u32,
        impersonation: u32,
        auth_list: *const c_void,
        capabilities: u32,
        reserved3: *const c_void,
    ) -> i32;
}
#[link(name = "oleaut32", kind = "raw-dylib")]
unsafe extern "system" {
    fn SysAllocString(value: *const u16) -> *mut u16;
    fn SysFreeString(value: *mut u16);
}
#[link(name = "shlwapi", kind = "raw-dylib")]
unsafe extern "system" {
    fn SHCreateMemStream(data: *const u8, size: u32) -> *mut c_void;
}
#[link(name = "vmwpctrl", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetVmWorkerProcess(id: *const GUID, iid: *const GUID, result: *mut *mut c_void) -> i32;
}

/// Thread-bound COM apartment guard.
pub struct Apartment(std::marker::PhantomData<*mut ()>);

impl Apartment {
    pub(crate) fn new() -> Result<Self, String> {
        Self::enter(0)
    }

    fn enter(model: u32) -> Result<Self, String> {
        check("CoInitializeEx", unsafe {
            CoInitializeEx(null_mut(), model)
        })?;
        Ok(Self(std::marker::PhantomData))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub fn initialize_com_security() -> Result<Apartment, String> {
    const APARTMENT_THREADED: u32 = 2;
    let apartment = Apartment::enter(APARTMENT_THREADED)?;
    const AUTHN_LEVEL_DEFAULT: u32 = 0;
    const IMP_LEVEL_IMPERSONATE: u32 = 3;
    let none = std::ptr::null();
    check("CoInitializeSecurity", unsafe {
        CoInitializeSecurity(
            none,
            -1,
            none,
            none,
            AUTHN_LEVEL_DEFAULT,
            IMP_LEVEL_IMPERSONATE,
            none,
            0,
            none,
        )
    })?;
    Ok(apartment)
}
struct Com(*mut c_void);
impl Com {
    unsafe fn slot(&self, index: usize) -> *mut c_void {
        unsafe { *(*(self.0 as *const *const *mut c_void)).add(index) }
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                unsafe { std::mem::transmute(self.slot(2)) };
            unsafe { release(self.0) };
        }
    }
}

pub struct AttachedDevice {
    worker: Com,
    instance: GUID,
    attached: bool,
}
impl AttachedDevice {
    pub fn vm_stopped(&mut self) {
        self.attached = false;
    }
    pub fn detach(&mut self) -> Result<(), String> {
        if !self.attached {
            return Ok(());
        }
        // Slot 6: RemoveDevice(instance, category). The RPC proxy requires both
        // GUID references even though ComVirtualMachine ignores the category.
        let category = guid_from_string("a8679153-843f-467f-ad7e-f429328f7568").unwrap();
        let remove: unsafe extern "system" fn(*mut c_void, *const GUID, *const GUID) -> i32 =
            unsafe { std::mem::transmute(self.worker.slot(6)) };
        let hr = unsafe { remove(self.worker.0, &self.instance, &category) };
        check("IVmVirtualDeviceAccess::RemoveDevice", hr)?;
        self.attached = false;

        Ok(())
    }
}
impl Drop for AttachedDevice {
    fn drop(&mut self) {
        if self.attached {
            let _ = self.detach();
        }
    }
}

pub fn add(runtime_id: &str, instance: &GUID, xml: &str) -> Result<AttachedDevice, String> {
    let id = guid_from_string(runtime_id).ok_or("Invalid runtime GUID")?;
    let iid = guid_from_string("3e57bd3c-5a5d-4bdc-a0a6-5b4193d4b719").unwrap();
    let category = guid_from_string("a8679153-843f-467f-ad7e-f429328f7568").unwrap();
    let mut raw = null_mut();
    check("GetVmWorkerProcess", unsafe {
        GetVmWorkerProcess(&id, &iid, &mut raw)
    })?;
    if raw.is_null() {
        return Err("Worker unavailable (success with null interface)".into());
    }
    let worker = Com(raw);
    let bytes: Vec<u8> = std::iter::once(0xfeffu16)
        .chain(xml.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    let stream = Com(unsafe {
        SHCreateMemStream(
            bytes.as_ptr(),
            bytes.len().try_into().map_err(|_| "XML too large")?,
        )
    });
    if stream.0.is_null() {
        return Err("SHCreateMemStream failed".into());
    }
    let name = unsafe { SysAllocString(wide("VirtualPCI external probe").as_ptr()) };
    if name.is_null() {
        return Err("SysAllocString failed".into());
    }
    // Slot 5: instance, category, CLSCTX, BSTR, IUnknown(IStream), flags, broker.
    let add: unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        *const GUID,
        u32,
        *const u16,
        *mut c_void,
        u32,
        *mut c_void,
    ) -> i32 = unsafe { std::mem::transmute(worker.slot(5)) };
    let hr = unsafe {
        add(
            worker.0,
            instance,
            &category,
            1,
            name,
            stream.0,
            0x100,
            null_mut(),
        )
    };
    unsafe { SysFreeString(name) };
    check("IVmVirtualDeviceAccess::AddDevice", hr)?;
    Ok(AttachedDevice {
        worker,
        instance: *instance,
        attached: true,
    })
}
