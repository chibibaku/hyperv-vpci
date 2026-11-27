//! HDV external-host lifetime. COM support and PCI callbacks are separate modules.
use hdv_sys as sys;
pub mod pci;
pub mod proxy;
pub use sys::GUID;
#[derive(Debug, Clone, Copy)]
pub struct Error(pub i32);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f,"HDV: HRESULT 0x{:08x}",self.0 as u32) }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T,Error>;
pub struct DeviceHost { handle: sys::HDV_HOST }
// HDV handles may be shared by the PCI callback wrapper. Creation and teardown
// still occur on the caller's COM apartment thread.
unsafe impl Send for DeviceHost {}
unsafe impl Sync for DeviceHost {}
impl DeviceHost {
    /// # Safety
    /// The GUID and support COM object must remain valid during initialization;
    /// the support object's borrowed HCS system must outlive this host.
    pub unsafe fn from_proxy(id: *const GUID, support: sys::PVOID) -> Result<Self> {
        let mut handle = std::ptr::null_mut();
        let hr = unsafe { sys::HdvInitializeDeviceHostForProxy(id.cast_mut().cast(),support,&mut handle) };
        if hr < 0 { return Err(Error(hr)) }
        Ok(Self { handle })
    }
    pub fn raw(&self) -> sys::HDV_HOST { self.handle }
}
impl Drop for DeviceHost {
    fn drop(&mut self) { unsafe { sys::HdvTeardownDeviceHost(self.handle); } }
}
