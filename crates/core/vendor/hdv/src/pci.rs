//! A safe, device-agnostic HDV **PCI device**: build the `HDV_PCI_DEVICE_INTERFACE`
//! vtable, marshal HDV's `extern "system"` callbacks (delivered on HDV's own
//! threads) into a safe [`PciOps`] trait, and own the create→teardown lifetime.
//!
//! # Lifetime / ownership
//! The device's behaviour lives in a heap [`Context`] whose raw pointer is handed
//! to HDV as the `deviceContext`. HDV owns it for the device's lifetime and hands
//! it back to the `Teardown` callback, which reclaims the box. The vtable lives
//! inside that same `Context`, so it stays valid exactly as long as HDV may call
//! it. Dropping the [`PciDevice`] drops its [`DeviceHost`], which calls
//! `HdvTeardownDeviceHost` → our `Teardown` trampoline → frees the `Context`.

use crate::{DeviceHost, Error, Result};
use hdv_sys as sys;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, RwLock};

// `E_FAIL` (and the other COM codes) live in `hdv-sys` so panics never unwind
// across the FFI boundary into HDV — they cross as an HRESULT instead.
use sys::E_FAIL;

const E_INVALIDARG: i32 = 0x80070057u32 as i32;
const E_ACCESSDENIED: i32 = 0x80070005u32 as i32;
const PAGE_SIZE: u64 = 4096;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn ReadProcessMemory(
        process: *mut c_void,
        address: *const c_void,
        buffer: *mut c_void,
        size: usize,
        read: *mut usize,
    ) -> i32;
    fn WriteProcessMemory(
        process: *mut c_void,
        address: *mut c_void,
        buffer: *const c_void,
        size: usize,
        written: *mut usize,
    ) -> i32;
}

/// Device class and instance IDs shared by HDV and the worker configuration.
pub const HVFS_DEVICE_CLASS_ID: sys::GUID = sys::GUID {
    Data1: 0xa7e1_1e40,
    Data2: 0x0001,
    Data3: 0x4a7e,
    Data4: [0x9c, 0x00, 0xa7, 0xe1, 0x00, 0x00, 0x00, 0x01],
};
pub const HVFS_DEVICE_INSTANCE_ID: sys::GUID = sys::GUID {
    Data1: 0xa7e1_1e40,
    Data2: 0x0001,
    Data3: 0x4a7e,
    Data4: [0x9c, 0x00, 0xa7, 0xe1, 0x00, 0x00, 0x00, 0x02],
};

/// Device-**host** identity for the proxy path — the `ctx` argument of
/// `HdvInitializeDeviceHostForProxy`, which (per disassembly) reads it as a 16-byte
/// GUID and is **not** nullable. Distinct from the per-device class/instance ids.
pub const HVFS_DEVICE_HOST_ID: sys::GUID = sys::GUID {
    Data1: 0xa7e1_1e40,
    Data2: 0x0001,
    Data3: 0x4a7e,
    Data4: [0x9c, 0x00, 0xa7, 0xe1, 0x00, 0x00, 0x00, 0x03],
};

/// Format a GUID in canonical lowercase `8-4-4-4-12` form (no braces) — the form
/// the HCS schema uses for `FlexibleIov` device keys and `EmulatorId`.
pub fn guid_to_string(g: &sys::GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.Data1,
        g.Data2,
        g.Data3,
        g.Data4[0],
        g.Data4[1],
        g.Data4[2],
        g.Data4[3],
        g.Data4[4],
        g.Data4[5],
        g.Data4[6],
        g.Data4[7],
    )
}

/// Parse a canonical `8-4-4-4-12` GUID string (case-insensitive; optional surrounding
/// braces) into a [`sys::GUID`]; `None` on any malformed input. The inverse of
/// [`guid_to_string`] — used to accept a caller-supplied `DeviceInstanceId` over the
/// C ABI and re-emit it in canonical form for the HCS document.
pub fn guid_from_string(s: &str) -> Option<sys::GUID> {
    let s = s.trim();
    let s = s
        .strip_prefix('{')
        .and_then(|x| x.strip_suffix('}'))
        .unwrap_or(s);
    let p: Vec<&str> = s.split('-').collect();
    if p.len() != 5
        || [8, 4, 4, 4, 12] != [p[0].len(), p[1].len(), p[2].len(), p[3].len(), p[4].len()]
    {
        return None;
    }
    let mut data4 = [0u8; 8];
    let tail = format!("{}{}", p[3], p[4]); // the 8 trailing bytes, as 16 hex digits
    for (i, b) in data4.iter_mut().enumerate() {
        *b = u8::from_str_radix(&tail[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(sys::GUID {
        Data1: u32::from_str_radix(p[0], 16).ok()?,
        Data2: u16::from_str_radix(p[1], 16).ok()?,
        Data3: u16::from_str_radix(p[2], 16).ok()?,
        Data4: data4,
    })
}

/// The PCI identity + probed BAR sizes a device reports to HDV's `GetDetails`.
/// `probed_bars[i]` is the value BAR *i* returns to a sizing probe (all-ones
/// write): `0` for an absent BAR, or e.g. `0xFFFF_F000` for a 4 KiB 32-bit
/// non-prefetchable memory BAR.
#[derive(Clone, Copy, Debug)]
pub struct PciDetails {
    pub vendor_id: u16,
    pub device_id: u16,
    pub revision_id: u8,
    pub prog_if: u8,
    pub sub_class: u8,
    pub base_class: u8,
    pub sub_vendor_id: u16,
    pub sub_system_id: u16,
    pub probed_bars: [u32; sys::HDV_PCI_BAR_COUNT as usize],
}

/// The device behaviour HDV drives. Every method runs on an HDV worker thread; a
/// panic in any of them is caught at the FFI boundary and turned into an error to
/// HDV, never an abort.
pub trait PciOps: Send + Sync {
    /// PnP identity + probed BAR sizes (the `GetDetails` callback).
    fn details(&self) -> PciDetails;
    /// Read one dword of PCI config space at the given byte `offset`.
    fn read_config(&self, offset: u32) -> u32;
    /// Write one dword of PCI config space at the given byte `offset`.
    fn write_config(&self, offset: u32, value: u32);
    /// Validate a BAR access before constructing or indexing a callback buffer.
    fn bar_access_valid(&self, _bar: u8, _offset: u64, _len: usize) -> bool {
        true
    }
    /// BAR MMIO read; default returns zeroes (enough for enumeration).
    fn read_bar(&self, bar: u8, offset: u64, data: &mut [u8]) {
        let _ = (bar, offset);
        data.fill(0);
    }
    /// BAR MMIO write; default ignores.
    fn write_bar(&self, bar: u8, offset: u64, data: &[u8]) {
        let _ = (bar, offset, data);
    }
    /// BAR MMIO write with access to guest RAM for the duration of the callback.
    fn write_bar_with_memory(&self, bar: u8, offset: u64, data: &[u8], _memory: GuestMemory<'_>) {
        self.write_bar(bar, offset, data);
    }
    /// Device-specific configuration strings (`SetConfiguration`); default ignores.
    fn set_configuration(&self, values: &[Vec<u16>]) {
        let _ = values;
    }
    /// Bring the device online (`Start`); default succeeds.
    fn start(&self) -> bool {
        true
    }
    /// Take the device offline (`Stop`); default no-op.
    fn stop(&self) {}
}

/// Heap-resident device state owned by HDV for the device's lifetime. Holds the
/// behaviour plus the vtable HDV calls through (kept here so it outlives every
/// callback and is freed together in `Teardown`).
struct Context {
    ops: Box<dyn PciOps>,
    io: DeviceIo,
    vtable: sys::HDV_PCI_DEVICE_INTERFACE,
}

/// Access to guest RAM scoped to a device callback.
pub struct GuestMemory<'a>(&'a DeviceIo);

impl std::ops::Deref for GuestMemory<'_> {
    type Target = DeviceIo;
    fn deref(&self) -> &DeviceIo {
        self.0
    }
}

/// Guest I/O for device workers. The handle is invalidated before HDV
/// completes teardown. A device must retire its work in its Stop callback.
#[derive(Clone)]
pub struct DeviceIo(Arc<RwLock<usize>>);

impl DeviceIo {
    /// Map page-aligned guest RAM for a backend that needs a live alias.
    pub fn map_writable(&self, gpa: u64, len: u32) -> Result<usize> {
        if len == 0
            || gpa % PAGE_SIZE != 0
            || u64::from(len) % PAGE_SIZE != 0
            || gpa.checked_add(u64::from(len)).is_none()
        {
            return Err(Error(E_INVALIDARG));
        }
        let handle = self.0.read().unwrap_or_else(|p| p.into_inner());
        if *handle == 0 {
            return Err(Error(E_FAIL));
        }
        let mut mapping = std::ptr::null_mut();
        let hr =
            unsafe { sys::HdvCreateGuestMemoryAperture(*handle as _, gpa, len, 0, &mut mapping) };
        if hr != sys::S_OK || mapping.is_null() {
            return Err(Error(if hr == sys::S_OK { E_FAIL } else { hr }));
        }
        Ok(mapping as usize)
    }

    /// # Safety
    /// The address must be an active aperture from this device with no outstanding users.
    pub unsafe fn unmap(&self, address: usize) -> i32 {
        let handle = self.0.read().unwrap_or_else(|p| p.into_inner());
        if *handle == 0 {
            return E_FAIL;
        }
        unsafe { sys::HdvDestroyGuestMemoryAperture(*handle as _, address as _) }
    }

    /// Deliver a message using the guest's programmed MSI address and data.
    pub fn deliver_msi(&self, address: u64, data: u32) -> i32 {
        let handle = self.0.read().unwrap_or_else(|p| p.into_inner());
        let device = *handle as sys::HDV_DEVICE;
        if device.is_null() {
            return E_FAIL;
        }
        unsafe { sys::HdvDeliverGuestInterrupt(device, address, data) }
    }

    /// Write a response to guest RAM. External HDV hosts can use a writable
    /// aperture when direct guest memory access is denied.
    pub fn write(&self, gpa: u64, buffer: &[u8]) -> i32 {
        if buffer.is_empty() {
            return sys::S_OK;
        }
        let Ok(len) = u32::try_from(buffer.len()) else {
            return E_INVALIDARG;
        };
        let Some(end) = gpa.checked_add(u64::from(len)) else {
            return E_INVALIDARG;
        };
        let handle = self.0.read().unwrap_or_else(|p| p.into_inner());
        let device = *handle as sys::HDV_DEVICE;
        if device.is_null() {
            return E_FAIL;
        }
        let code = unsafe { sys::HdvWriteGuestMemory(device, gpa, len, buffer.as_ptr()) };
        if code != E_ACCESSDENIED {
            return code;
        }

        let Ok(span) = ApertureSpan::new(gpa, end) else {
            return E_INVALIDARG;
        };
        span.copy(device, 0, |address| {
            // Copy without dereferencing guest RAM that may be inaccessible.
            let mut written = 0;
            let copied = unsafe {
                WriteProcessMemory(
                    GetCurrentProcess(),
                    address.cast(),
                    buffer.as_ptr().cast(),
                    buffer.len(),
                    &mut written,
                )
            };
            copy_result(copied, written, buffer.len())
        })
    }

    pub fn read(&self, gpa: u64, buffer: &mut [u8]) -> i32 {
        let Ok(len) = u32::try_from(buffer.len()) else {
            return E_INVALIDARG;
        };
        let handle = self.0.read().unwrap_or_else(|p| p.into_inner());
        let device = *handle as sys::HDV_DEVICE;
        if device.is_null() {
            return E_FAIL;
        }
        // The callback keeps the HDV device alive, and the slice is writable for len bytes.
        unsafe { sys::HdvReadGuestMemory(device, gpa, len, buffer.as_mut_ptr()) }
    }

    /// Copy through a temporary read-only HDV aperture on a proxy device.
    pub fn read_aperture(&self, gpa: u64, buffer: &mut [u8]) -> i32 {
        if buffer.is_empty() {
            return sys::S_OK;
        }
        let Some(end) = gpa.checked_add(buffer.len() as u64) else {
            return E_INVALIDARG;
        };
        // Check the aligned span before acquiring the device handle.
        let Ok(span) = ApertureSpan::new(gpa, end) else {
            return E_INVALIDARG;
        };
        let handle = self.0.read().unwrap_or_else(|p| p.into_inner());
        let device = *handle as sys::HDV_DEVICE;
        if device.is_null() {
            return E_FAIL;
        }

        span.copy(device, 1, |address| {
            // Copy without borrowing guest memory or faulting on unreadable pages.
            let mut read = 0;
            let copied = unsafe {
                ReadProcessMemory(
                    GetCurrentProcess(),
                    address.cast(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    &mut read,
                )
            };
            copy_result(copied, read, buffer.len())
        })
    }
}

struct ApertureSpan {
    base: u64,
    len: u32,
    offset: usize,
}

impl ApertureSpan {
    fn new(gpa: u64, end: u64) -> Result<Self> {
        let base = gpa & !(PAGE_SIZE - 1);
        let aligned_end = end.checked_next_multiple_of(PAGE_SIZE).ok_or(Error(E_INVALIDARG))?;
        let len = u32::try_from(aligned_end - base).map_err(|_| Error(E_INVALIDARG))?;
        Ok(Self { base, len, offset: (gpa - base) as usize })
    }

    fn copy(
        self,
        device: sys::HDV_DEVICE,
        write_protected: sys::BOOL,
        copy: impl FnOnce(*mut u8) -> i32,
    ) -> i32 {
        let mut mapping = std::ptr::null_mut();
        let code = unsafe {
            sys::HdvCreateGuestMemoryAperture(device, self.base, self.len, write_protected, &mut mapping)
        };
        if code != sys::S_OK {
            return code;
        }
        if mapping.is_null() {
            return E_FAIL;
        }

        let copy_hr = copy(mapping.cast::<u8>().wrapping_add(self.offset));
        let destroy_hr = unsafe { sys::HdvDestroyGuestMemoryAperture(device, mapping) };
        if destroy_hr != sys::S_OK {
            return destroy_hr;
        }
        copy_hr
    }
}

fn copy_result(copied: i32, transferred: usize, expected: usize) -> i32 {
    if copied == 0 {
        process_memory_error()
    } else if transferred != expected {
        E_FAIL
    } else {
        sys::S_OK
    }
}

fn process_memory_error() -> i32 {
    let error = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    if error > 0 {
        (0x80070000 | (error as u32 & 0xffff)) as i32
    } else {
        E_FAIL
    }
}

impl Context {
    fn new(ops: Box<dyn PciOps>) -> Box<Self> {
        Box::new(Self {
            ops,
            io: DeviceIo(Arc::new(RwLock::new(0))),
            vtable: sys::HDV_PCI_DEVICE_INTERFACE {
                Version: sys::HDV_PCI_INTERFACE_VERSION::Version1,
                Initialize: Some(tramp_initialize),
                Teardown: Some(tramp_teardown),
                SetConfiguration: Some(tramp_set_configuration),
                GetDetails: Some(tramp_get_details),
                Start: Some(tramp_start),
                Stop: Some(tramp_stop),
                ReadConfigSpace: Some(tramp_read_config),
                WriteConfigSpace: Some(tramp_write_config),
                ReadInterceptedMemory: Some(tramp_read_mem),
                WriteInterceptedMemory: Some(tramp_write_mem),
            },
        })
    }
}

/// Recover a shared reference to the device behaviour from the `deviceContext`.
///
/// # Safety
/// `ctx` must be the live `*mut Context` pointer we passed to
/// `HdvCreateDeviceInstance` (HDV keeps it valid until `Teardown`).
unsafe fn ops_of<'a>(ctx: sys::PVOID) -> &'a dyn PciOps {
    let c = unsafe { &*(ctx as *const Context) };
    &*c.ops
}

/// Run an HRESULT-returning callback body, converting a panic into `E_FAIL` so it
/// never crosses the FFI boundary.
fn guard_hr(f: impl FnOnce() -> sys::HRESULT) -> sys::HRESULT {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(E_FAIL)
}

unsafe extern "system" fn tramp_initialize(_ctx: sys::PVOID) -> sys::HRESULT {
    sys::S_OK
}

unsafe extern "system" fn tramp_teardown(ctx: sys::PVOID) {
    // Reclaim the Context (and the vtable inside it). After this returns HDV must
    // not call any callback again. Swallow panics — Teardown cannot fail.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !ctx.is_null() {
            let context = unsafe { Box::from_raw(ctx as *mut Context) };
            *context.io.0.write().unwrap_or_else(|p| p.into_inner()) = 0;
            drop(context);
        }
    }));
}

unsafe extern "system" fn tramp_set_configuration(
    ctx: sys::PVOID,
    count: u32,
    values: *const sys::LPCWSTR,
) -> sys::HRESULT {
    guard_hr(|| {
        let ops = unsafe { ops_of(ctx) };
        let mut owned: Vec<Vec<u16>> = Vec::new();
        if !values.is_null() {
            for i in 0..count as usize {
                let p = unsafe { *values.add(i) };
                owned.push(unsafe { wide_to_vec(p) });
            }
        }
        ops.set_configuration(&owned);
        sys::S_OK
    })
}

unsafe extern "system" fn tramp_get_details(
    ctx: sys::PVOID,
    pnp_id: *mut sys::HDV_PCI_PNP_ID,
    probed_bars_count: u32,
    probed_bars: *mut u32,
) -> sys::HRESULT {
    guard_hr(|| {
        let d = unsafe { ops_of(ctx) }.details();
        if !pnp_id.is_null() {
            unsafe {
                *pnp_id = sys::HDV_PCI_PNP_ID {
                    VendorID: d.vendor_id,
                    DeviceID: d.device_id,
                    RevisionID: d.revision_id,
                    ProgIf: d.prog_if,
                    SubClass: d.sub_class,
                    BaseClass: d.base_class,
                    SubVendorID: d.sub_vendor_id,
                    SubSystemID: d.sub_system_id,
                };
            }
        }
        if !probed_bars.is_null() {
            let n = (probed_bars_count as usize).min(d.probed_bars.len());
            for (i, v) in d.probed_bars.iter().take(n).enumerate() {
                unsafe { *probed_bars.add(i) = *v };
            }
        }
        sys::S_OK
    })
}

unsafe extern "system" fn tramp_start(ctx: sys::PVOID) -> sys::HRESULT {
    guard_hr(|| {
        if unsafe { ops_of(ctx) }.start() {
            sys::S_OK
        } else {
            E_FAIL
        }
    })
}

unsafe extern "system" fn tramp_stop(ctx: sys::PVOID) {
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe { ops_of(ctx) }.stop()));
}

unsafe extern "system" fn tramp_read_config(
    ctx: sys::PVOID,
    offset: u32,
    value: *mut u32,
) -> sys::HRESULT {
    guard_hr(|| {
        if offset & 3 != 0 || offset > 4092 || value.is_null() {
            return 0x80070057u32 as i32;
        }
        let v = unsafe { ops_of(ctx) }.read_config(offset);
        if !value.is_null() {
            unsafe { *value = v };
        }
        sys::S_OK
    })
}

unsafe extern "system" fn tramp_write_config(
    ctx: sys::PVOID,
    offset: u32,
    value: u32,
) -> sys::HRESULT {
    guard_hr(|| {
        if offset & 3 != 0 || offset > 4092 {
            return 0x80070057u32 as i32;
        }
        unsafe { ops_of(ctx) }.write_config(offset, value);
        sys::S_OK
    })
}

unsafe extern "system" fn tramp_read_mem(
    ctx: sys::PVOID,
    bar: sys::HDV_PCI_BAR_SELECTOR,
    offset: u64,
    length: u64,
    value: *mut u8,
) -> sys::HRESULT {
    guard_hr(|| {
        if bar as u32 >= sys::HDV_PCI_BAR_COUNT
            || length > isize::MAX as u64
            || value.is_null()
            || !unsafe { ops_of(ctx) }.bar_access_valid(bar as u8, offset, length as usize)
        {
            return 0x80070057u32 as i32;
        }
        if !value.is_null() && length > 0 {
            let buf = unsafe { std::slice::from_raw_parts_mut(value, length as usize) };
            unsafe { ops_of(ctx) }.read_bar(bar as u8, offset, buf);
        }
        sys::S_OK
    })
}

unsafe extern "system" fn tramp_write_mem(
    ctx: sys::PVOID,
    bar: sys::HDV_PCI_BAR_SELECTOR,
    offset: u64,
    length: u64,
    value: *const u8,
) -> sys::HRESULT {
    guard_hr(|| {
        if bar as u32 >= sys::HDV_PCI_BAR_COUNT
            || length > isize::MAX as u64
            || value.is_null()
            || !unsafe { ops_of(ctx) }.bar_access_valid(bar as u8, offset, length as usize)
        {
            return 0x80070057u32 as i32;
        }
        if !value.is_null() && length > 0 {
            let buf = unsafe { std::slice::from_raw_parts(value, length as usize) };
            let context = unsafe { &*ctx.cast::<Context>() };
            context
                .ops
                .write_bar_with_memory(bar as u8, offset, buf, GuestMemory(&context.io));
        }
        sys::S_OK
    })
}

/// Copy a NUL-terminated wide string into an owned `Vec<u16>` (without the NUL).
///
/// # Safety
/// `p` must be null or a valid pointer to a NUL-terminated UTF-16 string.
unsafe fn wide_to_vec(p: sys::LPCWSTR) -> Vec<u16> {
    if p.is_null() {
        return Vec::new();
    }
    let mut len = 0usize;
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    unsafe { std::slice::from_raw_parts(p, len) }.to_vec()
}

/// Keeps the HDV host alive while its PCI callback context is registered.
pub struct PciDevice {
    // The behaviour `Context` is owned by HDV and reclaimed in the `Teardown`
    // trampoline, so it is not held here. Per-device removal (without dropping the
    // host) is driven host-side by removing the device's FlexibleIov slot.
    _host: Arc<DeviceHost>,
    io: DeviceIo,
}

impl PciDevice {
    /// HDV owns the context after success and releases it through Teardown.
    pub fn create_shared(
        host: Arc<DeviceHost>,
        ops: Box<dyn PciOps>,
        class_id: &sys::GUID,
        instance_id: &sys::GUID,
    ) -> Result<Self> {
        let ctx = Box::into_raw(Context::new(ops));
        let mut device: sys::HDV_DEVICE = std::ptr::null_mut();
        // SAFETY: `host.raw()` is a live device host; `ctx` points at a live
        // Context whose `vtable` we pass as the interface; both stay valid for the
        // device lifetime (Context is reclaimed only in Teardown). On failure we
        // reclaim the Context ourselves below.
        let code = unsafe {
            sys::HdvCreateDeviceInstance(
                host.raw(),
                sys::HDV_DEVICE_TYPE::Pci,
                class_id,
                instance_id,
                &(*ctx).vtable as *const sys::HDV_PCI_DEVICE_INTERFACE as *const c_void,
                ctx as sys::PVOID,
                &mut device,
            )
        };
        if code < 0 {
            // HDV never took ownership — reclaim the Context.
            drop(unsafe { Box::from_raw(ctx) });
            return Err(Error(code));
        }
        // The caller attaches the device to the VM only after this returns.
        let io = unsafe { &*ctx }.io.clone();
        *io.0.write().unwrap_or_else(|p| p.into_inner()) = device as usize;
        Ok(Self { _host: host, io })
    }

    pub fn io(&self) -> DeviceIo {
        self.io.clone()
    }
}
