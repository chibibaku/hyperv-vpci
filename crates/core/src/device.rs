use crate::{
    Publisher,
    profile::{Mailbox, Profile, in_bar},
};
use hdv::pci::{DeviceIo, GuestMemory, PciDetails, PciOps};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock},
};

const MSI_ENABLE: u32 = 1 << 16;
const MSI_64_BIT: u32 = 1 << 23;

#[derive(Default)]
struct Msi {
    enabled: bool,
    address: u64,
    data: u16,
}

/// MSI configured by the guest for this endpoint.
#[derive(Clone, Default)]
pub struct Interrupt(Arc<Mutex<Msi>>);

impl Interrupt {
    pub fn deliver(&self, io: &DeviceIo) -> i32 {
        let (enabled, address, data) = {
            let msi = self.0.lock().unwrap_or_else(|p| p.into_inner());
            (msi.enabled, msi.address, msi.data)
        };
        if enabled && address != 0 {
            io.deliver_msi(address, data.into())
        } else {
            0x80070057u32 as i32
        }
    }
}

/// Implement this to create a user-defined endpoint for a TOML backend ID.
pub trait Backend: Send + 'static {
    fn id(&self) -> &str;
    fn open(
        self: Box<Self>,
        profile: &Profile,
        io: DeviceIo,
        interrupt: Interrupt,
        events: Publisher,
    ) -> Result<Box<dyn Endpoint>, String>;
}

/// Called on HDV worker threads. MMIO is already bounded to the selected BAR.
pub trait Endpoint: Send + Sync {
    fn access_valid(&self, _bar: u8, _offset: u64, _len: usize) -> bool {
        true
    }
    fn read(&self, bar: u8, offset: u64, data: &mut [u8]);
    fn write(&self, bar: u8, offset: u64, data: &[u8], memory: GuestMemory<'_>);
    fn start(&self) -> bool {
        true
    }
    fn stop(&self) {}
    /// Retire backend workers and guest mappings while the HDV handle remains live.
    fn shutdown(&self) {}
}

pub(crate) struct Device {
    pub profile: Profile,
    pub interrupt: Interrupt,
    pub endpoint: OnceLock<Box<dyn Endpoint>>,
    log: Publisher,
    details: PciDetails,
    config: Mutex<BTreeMap<u32, (u32, u32)>>,
    buffers: [Option<BufferedBar>; 6],
}

struct BufferedBar {
    bytes: Mutex<Vec<u8>>,
    masks: BTreeMap<u64, [u8; 4]>,
    mailbox: Option<MailboxOffsets>,
}

struct MailboxOffsets {
    submit: usize,
    status: usize,
    transmit: usize,
    echo: usize,
    capacity: usize,
}

impl From<&Mailbox> for MailboxOffsets {
    fn from(mailbox: &Mailbox) -> Self {
        Self {
            submit: mailbox.submit as usize,
            status: mailbox.status as usize,
            transmit: mailbox.transmit as usize,
            echo: mailbox.echo as usize,
            capacity: mailbox.capacity as usize,
        }
    }
}

impl Device {
    pub fn new(profile: Profile, log: Publisher) -> Result<Self, String> {
        let pci = &profile.pci;
        let pcie = u32::from(pci.pcie_offset);
        let msi = u32::from(pci.msi_offset.unwrap_or(0));
        let id = u32::from(pci.device_id) << 16 | u32::from(pci.vendor_id);
        let class = u32::from_be_bytes([
            pci.base_class,
            pci.subclass,
            pci.programming_interface,
            pci.revision,
        ]);
        let subsystem = u32::from(pci.subsystem_id) << 16 | u32::from(pci.subsystem_vendor_id);
        let mut config = BTreeMap::from([
            (0, (id, 0)),
            (4, (0x00100000, u32::from(pci.command_mask))),
            (8, (class, 0)),
            (0x2c, (subsystem, 0)),
            (0x34, (pcie, 0)),
            (pcie, (0x00020010 | (msi << 8), 0)),
        ]);
        config.extend(
            profile
                .config
                .iter()
                .map(|reg| (reg.offset, (reg.reset, reg.write_mask))),
        );

        let mut probed_bars = [0; 6];
        let mut buffers = std::array::from_fn(|_| None);
        for bar in &profile.bars {
            let i = usize::from(bar.index);
            let register = 0x10 + u32::from(bar.index) * 4;
            let mask = !(bar.size - 1);
            let flags = u32::from(bar.bits == 64) * 4 | u32::from(bar.prefetchable) * 8;
            probed_bars[i] = mask as u32 | flags;
            config.insert(register, (bar.initial_address as u32 | flags, mask as u32));
            if bar.bits == 64 {
                let high_mask = (mask >> 32) as u32;
                probed_bars[i + 1] = high_mask;
                config.insert(
                    register + 4,
                    ((bar.initial_address >> 32) as u32, high_mask),
                );
            }
            if profile.backend.is_none() {
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(bar.size as usize)
                    .map_err(|error| format!("Allocate BAR{}: {error}", bar.index))?;
                bytes.resize(bar.size as usize, 0);
                let mut masks = BTreeMap::new();
                for reg in &bar.registers {
                    let start = reg.offset as usize;
                    bytes[start..start + 4].copy_from_slice(&reg.reset.to_le_bytes());
                    masks.insert(reg.offset, reg.write_mask.to_le_bytes());
                }
                buffers[i] = Some(BufferedBar {
                    bytes: Mutex::new(bytes),
                    masks,
                    mailbox: profile
                        .mailbox
                        .as_ref()
                        .filter(|mailbox| mailbox.bar == bar.index)
                        .map(Into::into),
                });
            }
        }
        let details = PciDetails {
            vendor_id: pci.vendor_id,
            device_id: pci.device_id,
            revision_id: pci.revision,
            prog_if: pci.programming_interface,
            sub_class: pci.subclass,
            base_class: pci.base_class,
            sub_vendor_id: pci.subsystem_vendor_id,
            sub_system_id: pci.subsystem_id,
            probed_bars,
        };
        Ok(Self {
            profile,
            interrupt: Interrupt::default(),
            endpoint: OnceLock::new(),
            log,
            details,
            config: Mutex::new(config),
            buffers,
        })
    }

    fn msi_register(&self, offset: u32) -> Option<u32> {
        let base = u32::from(self.profile.pci.msi_offset?);
        offset.checked_sub(base).filter(|offset| *offset < 16)
    }

    fn read_config(&self, offset: u32) -> u32 {
        if let Some(register) = self.msi_register(offset) {
            let msi = self.interrupt.0.lock().unwrap_or_else(|p| p.into_inner());
            return match register {
                0 => 5 | MSI_64_BIT | (u32::from(msi.enabled) * MSI_ENABLE),
                4 => msi.address as u32,
                8 => (msi.address >> 32) as u32,
                12 => msi.data.into(),
                _ => 0,
            };
        }
        self.config
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&offset)
            .map_or(0, |reg| reg.0)
    }

    fn write_config(&self, offset: u32, value: u32) {
        if let Some(register) = self.msi_register(offset) {
            let mut msi = self.interrupt.0.lock().unwrap_or_else(|p| p.into_inner());
            match register {
                0 => msi.enabled = value & MSI_ENABLE != 0,
                4 => msi.address = (msi.address & !0xffff_ffff) | u64::from(value & !3),
                8 => msi.address = (msi.address & 0xffff_ffff) | (u64::from(value) << 32),
                12 => msi.data = value as u16,
                _ => {}
            }
        } else if let Some((current, mask)) = self
            .config
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_mut(&offset)
        {
            *current = (*current & !*mask) | (value & *mask);
        }
    }

    fn buffer(&self, bar: u8, offset: u64, len: usize) -> Result<&BufferedBar, String> {
        if !self
            .profile
            .bars
            .iter()
            .any(|b| b.index == bar && in_bar(b.size, offset, len as u64))
        {
            return Err(format!("Access outside BAR{bar}"));
        }
        self.buffers[usize::from(bar)]
            .as_ref()
            .ok_or_else(|| format!("BAR{bar} belongs to an external backend"))
    }

    pub fn read_buffer(&self, bar: u8, offset: u64, data: &mut [u8]) -> Result<(), String> {
        let buffer = self.buffer(bar, offset, data.len())?;
        let bytes = buffer.bytes.lock().unwrap_or_else(|p| p.into_inner());
        data.copy_from_slice(&bytes[offset as usize..offset as usize + data.len()]);
        Ok(())
    }

    pub fn write_buffer(&self, bar: u8, offset: u64, data: &[u8]) -> Result<(), String> {
        let buffer = self.buffer(bar, offset, data.len())?;
        let mut bytes = buffer.bytes.lock().unwrap_or_else(|p| p.into_inner());
        bytes[offset as usize..offset as usize + data.len()].copy_from_slice(data);
        Ok(())
    }

    fn write_guest_buffer(&self, buffer: &BufferedBar, offset: usize, data: &[u8]) {
        let mut bytes = buffer.bytes.lock().unwrap_or_else(|p| p.into_inner());
        for (index, value) in data.iter().enumerate() {
            let pos = offset + index;
            if buffer.mailbox.as_ref().is_some_and(|m| {
                (m.submit..m.submit + 4).contains(&pos)
                    || (m.status..m.status + 4).contains(&pos)
                    || (m.echo..m.echo + m.capacity).contains(&pos)
            }) {
                continue;
            }
            let mask = buffer
                .masks
                .get(&((pos & !3) as u64))
                .map_or(255, |mask| mask[pos % 4]);
            bytes[pos] = (bytes[pos] & !mask) | (value & mask);
        }
        if let Some(m) = &buffer.mailbox
            && offset == m.submit
            && let Ok(length) = <[u8; 4]>::try_from(data)
        {
            let length = u32::from_le_bytes(length) as usize;
            let status = if (1..=m.capacity).contains(&length)
                && self.log.message(&bytes[m.transmit..m.transmit + length])
            {
                bytes.copy_within(m.transmit..m.transmit + length, m.echo);
                bytes[m.echo + length..m.echo + m.capacity].fill(0);
                length as u32
            } else {
                bytes[m.echo..m.echo + m.capacity].fill(0);
                u32::MAX
            };
            bytes[m.status..m.status + 4].copy_from_slice(&status.to_le_bytes());
        }
    }

    fn trace(&self, kind: &str, bar: u8, offset: u64, data: &[u8]) {
        if !self.log.capture_access() {
            return;
        }
        let hex = data
            .iter()
            .take(64)
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        let suffix = if data.len() > 64 { "..." } else { "" };
        self.log.access(format_args!(
            "{kind} BAR{bar} offset=0x{offset:04x} len={} data=[{hex}]{suffix}",
            data.len()
        ));
    }
}

pub(crate) struct Probe(pub Arc<Device>);

impl PciOps for Probe {
    fn details(&self) -> PciDetails {
        self.0.log.access(format_args!(
            "GetDetails PCI={:04x}:{:04x}",
            self.0.details.vendor_id, self.0.details.device_id
        ));
        self.0.details
    }

    fn read_config(&self, offset: u32) -> u32 {
        let value = self.0.read_config(offset);
        self.0.log.access(format_args!(
            "HdvPciReadConfigSpace offset=0x{offset:03x} len=4 value=0x{value:08x}"
        ));
        value
    }

    fn write_config(&self, offset: u32, value: u32) {
        self.0.log.access(format_args!(
            "HdvPciWriteConfigSpace offset=0x{offset:03x} len=4 value=0x{value:08x}"
        ));
        self.0.write_config(offset, value);
    }

    fn bar_access_valid(&self, bar: u8, offset: u64, len: usize) -> bool {
        let valid = self
            .0
            .profile
            .bars
            .iter()
            .any(|b| b.index == bar && in_bar(b.size, offset, len as u64))
            && match self.0.endpoint.get() {
                Some(endpoint) => endpoint.access_valid(bar, offset, len),
                None => self.0.profile.backend.is_none(),
            };
        if !valid {
            self.0.log.access(format_args!(
                "MMIO rejected BAR{bar} offset=0x{offset:x} len={len}"
            ));
        }
        valid
    }

    fn read_bar(&self, bar: u8, offset: u64, data: &mut [u8]) {
        if let Some(endpoint) = self.0.endpoint.get() {
            endpoint.read(bar, offset, data);
        } else {
            let _ = self.0.read_buffer(bar, offset, data);
        }
        self.0
            .trace("HdvPciReadInterceptedMemory", bar, offset, data);
    }

    fn write_bar_with_memory(&self, bar: u8, offset: u64, data: &[u8], guest: GuestMemory<'_>) {
        if let Some(endpoint) = self.0.endpoint.get() {
            endpoint.write(bar, offset, data, guest);
        } else if let Some(buffer) = &self.0.buffers[usize::from(bar)] {
            self.0.write_guest_buffer(buffer, offset as usize, data);
        }
        self.0
            .trace("HdvPciWriteInterceptedMemory", bar, offset, data);
    }

    fn start(&self) -> bool {
        self.0.log.access(format_args!("Start"));
        self.0
            .endpoint
            .get()
            .is_none_or(|endpoint| endpoint.start())
    }

    fn stop(&self) {
        if let Some(endpoint) = self.0.endpoint.get() {
            endpoint.stop();
        }
        *self.0.interrupt.0.lock().unwrap_or_else(|p| p.into_inner()) = Msi::default();
        self.0.log.access(format_args!("Stop"));
    }
}
