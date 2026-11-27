use crate::{check, wide};
use hcs_sys as hcs;
use hdv::pci::{guid_from_string, guid_to_string};
use serde::Deserialize;
use std::{ffi::c_void, ptr::null_mut};
use wmi::WMIConnection;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Vm {
    #[serde(rename = "Name")]
    pub id: String,
    #[serde(rename = "ElementName")]
    pub name: String,
    pub enabled_state: u16,
}

impl Vm {
    pub fn is_running(&self) -> bool {
        self.enabled_state == 2
    }

    pub fn state_label(&self) -> String {
        match self.enabled_state {
            2 => "Running".into(),
            3 => "Off".into(),
            32768 => "Paused".into(),
            32769 => "Saved".into(),
            state => format!("State {state}"),
        }
    }
}

pub fn list_vms() -> Result<Vec<Vm>, String> {
    let connection = WMIConnection::with_namespace_path(r"ROOT\Virtualization\V2")
        .map_err(|error| format!("Connect to VMMS WMI: {error}"))?;
    let mut vms: Vec<Vm> = connection
        .raw_query("SELECT Name, ElementName, EnabledState FROM Msvm_ComputerSystem WHERE Caption = 'Virtual Machine'")
        .map_err(|error| format!("Enumerate VMMS VMs: {error}"))?;
    vms.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    Ok(vms)
}

pub(crate) fn resolve_name(name: &str) -> Result<Vm, String> {
    let name_key = name.to_lowercase();
    let mut matches = list_vms()?
        .into_iter()
        .filter(|vm| vm.name.to_lowercase() == name_key);
    match (matches.next(), matches.next()) {
        (Some(vm), None) => Ok(vm),
        (None, _) => Err(format!("VM {name:?} was not found in VMMS")),
        _ => Err(format!("VM name {name:?} is ambiguous")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ComputeSystem {
    id: String,
    owner: Option<String>,
    #[serde(rename = "RuntimeId")]
    runtime_id: Option<String>,
}

struct Operation(*mut c_void);
impl Drop for Operation {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { hcs::HcsCloseOperation(self.0) };
        }
    }
}

struct Document(*mut u16);
impl Drop for Document {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { hcs::LocalFree(self.0.cast()) };
        }
    }
}

pub(crate) fn runtime_id(vm: &Vm) -> Result<String, String> {
    if !vm.is_running() {
        return Err(format!(
            "VM {:?} must be Running (currently {})",
            vm.name,
            vm.state_label()
        ));
    }
    let id = guid_from_string(&vm.id).ok_or("Invalid VMMS VM ID")?;
    let op = Operation(unsafe { hcs::HcsCreateOperation(null_mut(), None) });
    if op.0.is_null() {
        return Err("HcsCreateOperation returned null".into());
    }
    check("HcsEnumerateComputeSystems", unsafe {
        hcs::HcsEnumerateComputeSystems(wide("{}").as_ptr(), op.0)
    })?;
    let mut document = Document(null_mut());
    check("HcsWaitForOperationResult", unsafe {
        hcs::HcsWaitForOperationResult(op.0, 30000, &mut document.0)
    })?;
    if document.0.is_null() {
        return Err("HCS returned no enumeration document".into());
    }
    let json = unsafe {
        let len = (0..).take_while(|&i| *document.0.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(document.0, len))
    };
    let systems: Vec<ComputeSystem> =
        serde_json::from_str(&json).map_err(|error| format!("Decode HCS systems: {error}"))?;
    let mut matches = systems.into_iter().filter(|system| {
        system
            .owner
            .as_deref()
            .is_some_and(|owner| owner.eq_ignore_ascii_case("VMMS"))
            && guid_from_string(&system.id) == Some(id)
    });
    match (matches.next(), matches.next()) {
        (Some(system), None) => system
            .runtime_id
            .as_deref()
            .and_then(guid_from_string)
            .map(|id| guid_to_string(&id))
            .ok_or_else(|| format!("VM {:?} has no usable HCS RuntimeId", vm.name)),
        _ => Err(format!("Expected one VMMS HCS system for VM {:?}", vm.name)),
    }
}

#[repr(C)]
struct OsVersion {
    size: u32,
    major: u32,
    minor: u32,
    build: u32,
    platform: u32,
    service_pack: [u16; 128],
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn RtlGetVersion(version: *mut OsVersion) -> i32;
}

pub(crate) fn check_worker_build() -> Result<(), String> {
    let mut version = OsVersion {
        size: std::mem::size_of::<OsVersion>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        service_pack: [0; 128],
    };
    check("RtlGetVersion", unsafe { RtlGetVersion(&mut version) })?;
    if version.build != 26300 {
        return Err(format!(
            "The VM worker ABI is supported on Windows build 26300 (current {})",
            version.build
        ));
    }
    Ok(())
}
