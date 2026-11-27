//! Minimal HCS bindings used to resolve and open existing VMMS systems.

#![allow(non_camel_case_types, non_snake_case)]

use core::ffi::c_void;

pub type HRESULT = i32;
pub type PCWSTR = *const u16;
pub type PWSTR = *mut u16;
pub type DWORD = u32;

/// Opaque handle to an async HCS operation (`HCS_OPERATION`).
pub type HCS_OPERATION = *mut c_void;
/// Opaque handle to a compute system (`HCS_SYSTEM`).
pub type HCS_SYSTEM = *mut c_void;

/// Operation-completion callback (`HCS_OPERATION_COMPLETION`).
pub type HCS_OPERATION_COMPLETION =
    Option<unsafe extern "system" fn(operation: HCS_OPERATION, context: *mut c_void)>;

/// `GENERIC_ALL` — requested access for [`HcsOpenComputeSystem`].
pub const GENERIC_ALL: DWORD = 0x1000_0000;

#[link(name = "computecore", kind = "raw-dylib")]
unsafe extern "system" {

    pub fn HcsCreateOperation(
        context: *const c_void,
        callback: HCS_OPERATION_COMPLETION,
    ) -> HCS_OPERATION;

    pub fn HcsCloseOperation(operation: HCS_OPERATION);

    pub fn HcsEnumerateComputeSystems(query: PCWSTR, operation: HCS_OPERATION) -> HRESULT;

    pub fn HcsWaitForOperationResult(
        operation: HCS_OPERATION,
        timeoutMs: DWORD,
        resultDocument: *mut PWSTR,
    ) -> HRESULT;

    pub fn HcsOpenComputeSystem(
        id: PCWSTR,
        requestedAccess: DWORD,
        computeSystem: *mut HCS_SYSTEM,
    ) -> HRESULT;

    pub fn HcsCloseComputeSystem(computeSystem: HCS_SYSTEM);

}

// `LocalFree` — frees the result documents HCS allocates (per the
// `HcsWaitForOperationResult` contract).
#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    pub fn LocalFree(hMem: *mut c_void) -> *mut c_void;
}
