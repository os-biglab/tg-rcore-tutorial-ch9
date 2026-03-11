pub mod uart;

use crate::boards;
use core::ptr::read_volatile;
use tg_devices::{DeviceKind, DeviceRegistry, MmioDevice, PLIC, UART0};

const VIRTIO_MAGIC: u32 = 0x7472_6976;

struct VirtioMmioHeader {
    base: usize,
}

impl VirtioMmioHeader {
    const fn new(base: usize) -> Self {
        Self { base }
    }

    fn read_u32(&self, offset: usize) -> u32 {
        unsafe { read_volatile((self.base + offset) as *const u32) }
    }

    fn magic(&self) -> u32 {
        self.read_u32(0x000)
    }

    fn version(&self) -> u32 {
        self.read_u32(0x004)
    }

    fn device_id(&self) -> u32 {
        self.read_u32(0x008)
    }

    fn vendor_id(&self) -> u32 {
        self.read_u32(0x00c)
    }

    fn is_valid(&self) -> bool {
        self.magic() == VIRTIO_MAGIC && self.version() != 0 && self.device_id() != 0
    }
}

/// 扫描并登记教学内核可见的设备。
pub fn scan_devices() -> DeviceRegistry {
    let mut registry = DeviceRegistry::new();
    registry.push(MmioDevice {
        kind: DeviceKind::Uart,
        name: "ns16550a-uart",
        region: UART0,
        irq: Some(boards::UART_IRQ),
        vendor_id: None,
    });
    registry.push(MmioDevice {
        kind: DeviceKind::Plic,
        name: "riscv-plic",
        region: PLIC,
        irq: None,
        vendor_id: None,
    });

    for slot in 0..tg_devices::VIRTIO_MMIO_COUNT {
        if let Some(device) = probe_virtio(slot) {
            registry.push(device);
        }
    }

    registry
}

fn probe_virtio(slot: usize) -> Option<MmioDevice> {
    let (region, irq) = boards::virtio_slot(slot)?;
    let header = VirtioMmioHeader::new(region.base);
    if !header.is_valid() {
        return None;
    }

    let (kind, name) = match header.device_id() {
        1 => (DeviceKind::VirtioNetwork, "virtio-net"),
        2 => (DeviceKind::VirtioBlock, "virtio-blk"),
        3 => (DeviceKind::VirtioConsole, "virtio-console"),
        16 => (DeviceKind::VirtioGpu, "virtio-gpu"),
        18 => (DeviceKind::VirtioInput, "virtio-input"),
        _ => (DeviceKind::VirtioOther, "virtio-other"),
    };

    Some(MmioDevice {
        kind,
        name,
        region,
        irq: Some(irq),
        vendor_id: Some(header.vendor_id()),
    })
}
