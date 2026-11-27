//! Attach an in-process HDV device to a local VMMS-managed VM.
mod device;
mod events;
mod lifecycle;
mod profile;
mod vm;
mod worker;

pub use device::{Backend, Endpoint, Interrupt};
pub use events::{Event, LogEntry, Publisher};
pub use hdv::pci::{DeviceIo, GuestMemory};
pub use profile::{
    Bar, BarRegister, ConfigRegister, Identity, Mailbox, Profile, ProfileDirectory, ProfileEntry,
};
pub use vm::{Vm, list_vms};
pub use worker::Apartment as ComApartment;

/// Set the process COM defaults needed by the HDV proxy. Call once on startup,
/// before a GUI toolkit or another library makes the first COM RPC call.
/// Keep the returned STA apartment guard alive on the calling thread.
pub use worker::initialize_com_security;

use device::{Device, Probe};
use hcs_sys as hcs;
use hdv::{
    DeviceHost,
    pci::{
        HVFS_DEVICE_CLASS_ID, HVFS_DEVICE_HOST_ID, HVFS_DEVICE_INSTANCE_ID, PciDevice,
        guid_to_string,
    },
    proxy::DeviceHostSupport,
};
use std::{
    ptr::null_mut,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Attaching,
    Attached,
    Detaching,
    Detached,
    Failed(String),
}

impl Status {
    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Detached | Self::Failed(_))
    }
}

struct Control {
    status: Mutex<Status>,
    detach: AtomicBool,
}

impl Control {
    fn set(&self, status: Status) {
        *self.status.lock().unwrap() = status;
    }

    fn attached(&self) {
        let mut status = self.status.lock().unwrap();
        if *status == Status::Attaching {
            *status = Status::Attached;
        }
    }
}

pub struct Session {
    control: Arc<Control>,
    events: events::Events,
    device: Arc<Device>,
}

enum Target {
    Name(String),
    Vm(Vm),
}

impl Session {
    /// Resolve a display name through VMMS on a background thread.
    pub fn attach_by_name(
        name: String,
        profile: Profile,
        backend: Option<Box<dyn Backend>>,
        capture_access: bool,
    ) -> Result<Self, String> {
        Self::start(Target::Name(name), profile, backend, capture_access)
    }

    /// Use the VM's ID even when display names are duplicated.
    pub fn attach(
        vm: Vm,
        profile: Profile,
        backend: Option<Box<dyn Backend>>,
        capture_access: bool,
    ) -> Result<Self, String> {
        Self::start(Target::Vm(vm), profile, backend, capture_access)
    }

    fn start(
        target: Target,
        profile: Profile,
        backend: Option<Box<dyn Backend>>,
        capture_access: bool,
    ) -> Result<Self, String> {
        profile.validate()?;
        if profile.backend.as_deref() != backend.as_ref().map(|backend| backend.id()) {
            return Err("The supplied backend does not match this profile".into());
        }
        let (publisher, events) = events::channel(capture_access);
        let device = Arc::new(Device::new(profile, publisher.clone())?);
        let worker_device = device.clone();
        let control = Arc::new(Control {
            status: Mutex::new(Status::Attaching),
            detach: AtomicBool::new(false),
        });
        let worker_control = control.clone();
        thread::Builder::new()
            .name("vpci-host".into())
            .spawn(move || {
                let result = run(target, worker_device, backend, &worker_control, &publisher);
                worker_control.set(match result {
                    Ok(()) => Status::Detached,
                    Err(error) => Status::Failed(error),
                });
            })
            .map_err(|error| format!("Start device host: {error}"))?;
        Ok(Self {
            control,
            events,
            device,
        })
    }

    pub fn status(&self) -> Status {
        self.control.status.lock().unwrap().clone()
    }

    pub fn next_event(&self) -> Option<LogEntry> {
        self.events.next()
    }

    /// Read host-visible memory from a TOML-defined buffered BAR.
    pub fn read_bar(&self, bar: u8, offset: u64, data: &mut [u8]) -> Result<(), String> {
        self.device.read_buffer(bar, offset, data)
    }

    /// Publish bytes directly in a buffered BAR, including guest read-only registers.
    pub fn write_bar(&self, bar: u8, offset: u64, data: &[u8]) -> Result<(), String> {
        self.device.write_buffer(bar, offset, data)
    }

    pub fn request_detach(&self) {
        let mut status = self.control.status.lock().unwrap();
        if matches!(*status, Status::Attaching | Status::Attached) {
            *status = Status::Detaching;
        }
        self.control.detach.store(true, Ordering::Release);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.request_detach();
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn check(stage: &str, hr: i32) -> Result<(), String> {
    if hr < 0 {
        Err(format!("{stage}: 0x{:08x}", hr as u32))
    } else {
        Ok(())
    }
}

struct System(hcs::HCS_SYSTEM);

impl Drop for System {
    fn drop(&mut self) {
        unsafe { hcs::HcsCloseComputeSystem(self.0) };
    }
}

struct BackendLifetime<'a>(&'a dyn Endpoint);

impl Drop for BackendLifetime<'_> {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

fn run(
    target: Target,
    endpoint: Arc<Device>,
    backend: Option<Box<dyn Backend>>,
    control: &Control,
    log: &Publisher,
) -> Result<(), String> {
    vm::check_worker_build()?;
    let target = match target {
        Target::Name(name) => vm::resolve_name(&name)?,
        Target::Vm(selected) => vm::list_vms()?
            .into_iter()
            .find(|vm| vm.id.eq_ignore_ascii_case(&selected.id))
            .ok_or_else(|| format!("VM {:?} is no longer in VMMS", selected.name))?,
    };
    let runtime_id = vm::runtime_id(&target)?;
    if control.detach.load(Ordering::Acquire) {
        return Ok(());
    }
    log.diagnostic(format_args!(
        "VM={:?} VMId={} RuntimeId={runtime_id}",
        target.name, target.id
    ));

    let _lease = lifecycle::VmLease::new(&runtime_id)?;
    let _apartment = worker::Apartment::new()?;
    // The callback context must outlive the compute system handle.
    let monitor = lifecycle::Monitor::default();
    let mut handle = null_mut();
    let vm_id = hdv::pci::guid_from_string(&target.id).ok_or("Invalid VMMS VM ID")?;
    check("HcsOpenComputeSystem", unsafe {
        hcs::HcsOpenComputeSystem(
            wide(&guid_to_string(&vm_id)).as_ptr(),
            hcs::GENERIC_ALL,
            &mut handle,
        )
    })?;
    let system = System(handle);
    unsafe { monitor.register(system.0)? };
    let support = unsafe { DeviceHostSupport::new(system.0) };
    let host = unsafe { DeviceHost::from_proxy(&HVFS_DEVICE_HOST_ID, support.as_iunknown()) }
        .map_err(|error| {
            if support.was_registered() && support.register_hr() < 0 {
                format!("HdvProxyDeviceHost: 0x{:08x}", support.register_hr() as u32)
            } else {
                format!("HdvInitializeDeviceHostForProxy: {error}")
            }
        })?;
    log.diagnostic(format_args!(
        "RegisterDeviceHost called={} hr=0x{:08x}",
        support.was_registered(),
        support.register_hr() as u32
    ));
    let device = PciDevice::create_shared(
        Arc::new(host),
        Box::new(Probe(endpoint.clone())),
        &HVFS_DEVICE_CLASS_ID,
        &HVFS_DEVICE_INSTANCE_ID,
    )
    .map_err(|error| format!("HdvCreateDeviceInstance: {error}"))?;
    if let Some(backend) = backend {
        let handler = backend.open(
            &endpoint.profile,
            device.io(),
            endpoint.interrupt.clone(),
            log.clone(),
        )?;
        let _ = endpoint.endpoint.set(handler);
    }
    let backend_lifetime = endpoint
        .endpoint
        .get()
        .map(|handler| BackendLifetime(handler.as_ref()));
    let xml = format!(
        r#"<VDEVVersion type="integer">256</VDEVVersion>
<EmulatorId type="string">{{{}}}</EmulatorId>
<InstanceGuid type="string">{{{}}}</InstanceGuid>
<HostingModel type="string">ExternalRestricted</HostingModel>"#,
        guid_to_string(&HVFS_DEVICE_CLASS_ID),
        guid_to_string(&HVFS_DEVICE_INSTANCE_ID)
    );

    if control.detach.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut attached = worker::add(&runtime_id, &HVFS_DEVICE_INSTANCE_ID, &xml)?;
    control.attached();
    let pci = &endpoint.profile.pci;
    log.diagnostic(format_args!(
        "DEVICE_HOST_READY PCI={:04x}:{:04x}",
        pci.vendor_id, pci.device_id
    ));

    let reason = monitor.wait(&control.detach);
    control.set(Status::Detaching);
    loop {
        if monitor.vm_exited() {
            attached.vm_stopped();
            log.diagnostic(format_args!("VM stopped"));
            break;
        }
        match attached.detach() {
            Ok(()) => {
                log.diagnostic(format_args!("DEVICE_DETACHED"));
                break;
            }
            Err(error) => {
                log.diagnostic(format_args!(
                    "Detach failed: {error}. Retrying in 1 second."
                ));
                thread::sleep(Duration::from_secs(1));
            }
        }
    }
    drop(attached);
    drop(backend_lifetime);
    drop(device);
    if matches!(reason, lifecycle::Stop::ServiceDisconnected) {
        Err("HCS service disconnected".into())
    } else {
        Ok(())
    }
}
