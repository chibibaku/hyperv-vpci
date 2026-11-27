use serde::Deserialize;
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

/// A validated PCIe definition. Numeric TOML fields accept decimal or hexadecimal integers.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    pub backend: Option<String>,
    pub pci: Identity,
    #[serde(default)]
    pub bars: Vec<Bar>,
    #[serde(default)]
    pub config: Vec<ConfigRegister>,
    pub mailbox: Option<Mailbox>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub vendor_id: u16,
    pub device_id: u16,
    pub subsystem_vendor_id: u16,
    pub subsystem_id: u16,
    pub revision: u8,
    pub base_class: u8,
    pub subclass: u8,
    pub programming_interface: u8,
    pub pcie_offset: u8,
    pub msi_offset: Option<u8>,
    #[serde(default)]
    pub command_mask: u16,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bar {
    pub index: u8,
    pub size: u64,
    pub bits: u8,
    #[serde(default)]
    pub prefetchable: bool,
    #[serde(default)]
    pub initial_address: u64,
    #[serde(default)]
    pub registers: Vec<BarRegister>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigRegister {
    pub offset: u32,
    pub reset: u32,
    #[serde(default)]
    pub write_mask: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BarRegister {
    pub offset: u64,
    pub reset: u32,
    #[serde(default)]
    pub write_mask: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mailbox {
    pub bar: u8,
    pub submit: u64,
    pub status: u64,
    pub transmit: u64,
    pub echo: u64,
    pub capacity: u64,
}

impl Profile {
    pub fn from_toml(input: &str) -> Result<Self, String> {
        let profile: Self = toml::from_str(input).map_err(|error| error.to_string())?;
        profile.validate()?;
        Ok(profile)
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() || self.backend.as_ref().is_some_and(|name| !valid_id(name))
        {
            return Err("Invalid profile name or backend ID".into());
        }
        if matches!(self.pci.vendor_id, 0 | u16::MAX) || self.pci.command_mask & !6 != 0 {
            return Err("Invalid PCI vendor ID or command mask".into());
        }
        let pcie = capability(self.pci.pcie_offset, 0x3c)?;
        let msi = self
            .pci
            .msi_offset
            .map(|offset| capability(offset, 0x10))
            .transpose()?;
        if msi.as_ref().is_some_and(|msi| msi.start < pcie.end) {
            return Err("MSI capability must follow the PCIe capability".into());
        }
        let mut offsets = std::collections::BTreeSet::new();
        for reg in &self.config {
            if !(0x40..=0xffc).contains(&reg.offset)
                || reg.offset % 4 != 0
                || pcie.contains(&reg.offset)
                || msi.as_ref().is_some_and(|area| area.contains(&reg.offset))
                || !offsets.insert(reg.offset)
            {
                return Err(format!(
                    "Invalid or overlapping config offset 0x{:x}",
                    reg.offset
                ));
            }
        }

        let mut slots = [false; 6];
        for bar in &self.bars {
            let i = usize::from(bar.index);
            let width = if bar.bits == 64 { 2 } else { 1 };
            if !matches!(bar.bits, 32 | 64)
                || i + width > slots.len()
                || slots[i..i + width].iter().any(|used| *used)
                || !(16..=1 << 63).contains(&bar.size)
                || !bar.size.is_power_of_two()
                || (bar.bits == 32 && bar.size >= 1 << 32)
                || bar.initial_address % bar.size != 0
                || (bar.bits == 32 && bar.initial_address >= 1 << 32)
                || (self.backend.is_none() && bar.size > 64 * 1024 * 1024)
                || (self.backend.is_some() && !bar.registers.is_empty())
            {
                return Err(format!("Invalid or overlapping BAR{}", bar.index));
            }
            slots[i..i + width].fill(true);
            let mut offsets = std::collections::BTreeSet::new();
            for reg in &bar.registers {
                if reg.offset % 4 != 0
                    || !in_bar(bar.size, reg.offset, 4)
                    || !offsets.insert(reg.offset)
                {
                    return Err(format!(
                        "Invalid or overlapping BAR{} register at 0x{:x}",
                        bar.index, reg.offset
                    ));
                }
            }
        }
        if let Some(mailbox) = &self.mailbox {
            let bar = self
                .bars
                .iter()
                .find(|bar| bar.index == mailbox.bar)
                .ok_or("Mailbox references an absent BAR")?;
            if self.backend.is_some() || !(1..=1024 * 1024).contains(&mailbox.capacity) {
                return Err("Invalid mailbox capacity or backend combination".into());
            }
            let mut spans = vec![
                (mailbox.submit, 4),
                (mailbox.status, 4),
                (mailbox.transmit, mailbox.capacity),
                (mailbox.echo, mailbox.capacity),
            ];
            if mailbox.submit % 4 != 0 || mailbox.status % 4 != 0 {
                return Err("Mailbox submit/status offsets must be DWORD-aligned".into());
            }
            spans.extend(bar.registers.iter().map(|reg| (reg.offset, 4)));
            spans.sort_unstable();
            if spans.iter().any(|&(at, len)| !in_bar(bar.size, at, len))
                || spans
                    .windows(2)
                    .any(|pair| pair[0].0 + pair[0].1 > pair[1].0)
            {
                return Err("Mailbox ranges must fit in the BAR without overlapping".into());
            }
        }
        Ok(())
    }
}

fn capability(offset: u8, size: u32) -> Result<std::ops::Range<u32>, String> {
    let start = u32::from(offset);
    if start < 0x40 || start % 4 != 0 || start + size > 0x100 {
        return Err(format!("Invalid capability offset 0x{offset:02x}"));
    }
    Ok(start..start + size)
}

pub(crate) fn in_bar(size: u64, offset: u64, len: u64) -> bool {
    len != 0 && offset.checked_add(len).is_some_and(|end| end <= size)
}

fn valid_id(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[derive(Debug)]
pub struct ProfileEntry {
    pub id: String,
    pub profile: Result<Profile, String>,
}

/// Each immediate child directory of profiles/ contains a device.toml.
pub struct ProfileDirectory(PathBuf);

impl ProfileDirectory {
    pub fn beside_executable() -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|error| format!("Locate executable: {error}"))?;
        Ok(Self::new(exe.with_file_name("profiles")))
    }

    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn load(&self, id: &str) -> Result<Profile, String> {
        if !valid_id(id) {
            return Err(format!("Invalid profile folder name {id:?}"));
        }
        let path = self.0.join(id).join("device.toml");
        let result = fs::read_to_string(&path)
            .map_err(|error| error.to_string())
            .and_then(|input| Profile::from_toml(&input));
        result.map_err(|error| format!("{}: {error}", path.display()))
    }

    pub fn list(&self) -> Result<Vec<ProfileEntry>, String> {
        let entries =
            fs::read_dir(&self.0).map_err(|error| format!("{}: {error}", self.0.display()))?;
        let mut profiles = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            let kind = entry.file_type().map_err(|error| error.to_string())?;
            let Ok(id) = entry.file_name().into_string() else {
                continue;
            };
            if !kind.is_dir() || !valid_id(&id) {
                continue;
            }
            match fs::symlink_metadata(entry.path().join("device.toml")) {
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                _ => profiles.push(ProfileEntry {
                    profile: self.load(&id),
                    id,
                }),
            }
        }
        profiles.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(profiles)
    }
}
