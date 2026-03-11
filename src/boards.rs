use crate::devices;
use riscv::register::sie;
use tg_console::log;
use tg_devices::{
    MmioRegion, PLIC as PLIC_REGION, UART0, UART0_IRQ, virtio_irq, virtio_mmio_region,
};

const HART_ID: usize = 0;
const VIRTIO_GPU_IRQ: u32 = 2;
const VIRTIO_INPUT_KBD_IRQ: u32 = 3;
const VIRTIO_INPUT_MOUSE_IRQ: u32 = 4;

/// QEMU `virt` 平台上的 UART 中断号。
pub const UART_IRQ: u32 = UART0_IRQ;

/// 教学内核映射的 MMIO 区域。
pub const MMIO: &[(usize, usize)] = &[
    (UART0.base, UART0.len),
    (PLIC_REGION.base, PLIC_REGION.len),
    (0x1000_1000, 0x1000),
    (0x1000_2000, 0x1000),
    (0x1000_3000, 0x1000),
    (0x1000_4000, 0x1000),
    (0x1000_5000, 0x1000),
    (0x1000_6000, 0x1000),
    (0x1000_7000, 0x1000),
    (0x1000_8000, 0x1000),
];

/// 返回指定 VirtIO 槽位的 MMIO 区域和中断号。
pub fn virtio_slot(slot: usize) -> Option<(MmioRegion, u32)> {
    Some((virtio_mmio_region(slot)?, virtio_irq(slot)?))
}

/// 初始化教学内核目前实际使用的外设中断。
pub fn device_init() {
    let mut plic = unsafe { Plic::new(PLIC_REGION.base) };
    let supervisor = IntrTargetPriority::Supervisor;
    let machine = IntrTargetPriority::Machine;

    plic.set_threshold(HART_ID, supervisor, 0);
    plic.set_threshold(HART_ID, machine, 1);
    for irq in [VIRTIO_GPU_IRQ, VIRTIO_INPUT_KBD_IRQ, VIRTIO_INPUT_MOUSE_IRQ] {
        plic.enable(HART_ID, supervisor, irq as usize);
        plic.set_priority(irq as usize, 1);
    }

    unsafe {
        sie::set_sext();
    }
}

/// 处理外设中断。
pub fn irq_handler() {
    let mut plic = unsafe { Plic::new(PLIC_REGION.base) };
    let intr_src_id = plic.claim(HART_ID, IntrTargetPriority::Supervisor);
    if intr_src_id == 0 {
        return;
    }

    match intr_src_id {
        id if devices::handle_irq(id) => {}
        id => log::warn!("unhandled external IRQ {}", id),
    }

    plic.complete(HART_ID, IntrTargetPriority::Supervisor, intr_src_id);
}

#[allow(clippy::upper_case_acronyms)]
struct Plic {
    base_addr: usize,
}

#[derive(Copy, Clone)]
enum IntrTargetPriority {
    Machine = 0,
    Supervisor = 1,
}

impl IntrTargetPriority {
    const fn supported_number() -> usize {
        2
    }
}

impl Plic {
    fn priority_ptr(&self, intr_source_id: usize) -> *mut u32 {
        assert!(intr_source_id > 0 && intr_source_id <= 132);
        (self.base_addr + intr_source_id * 4) as *mut u32
    }

    fn hart_id_with_priority(hart_id: usize, target_priority: IntrTargetPriority) -> usize {
        hart_id * IntrTargetPriority::supported_number() + target_priority as usize
    }

    fn enable_ptr(
        &self,
        hart_id: usize,
        target_priority: IntrTargetPriority,
        intr_source_id: usize,
    ) -> (*mut u32, usize) {
        let id = Self::hart_id_with_priority(hart_id, target_priority);
        let (reg_id, reg_shift) = (intr_source_id / 32, intr_source_id % 32);
        (
            (self.base_addr + 0x2000 + 0x80 * id + 0x4 * reg_id) as *mut u32,
            reg_shift,
        )
    }

    fn threshold_ptr_of_hart_with_priority(
        &self,
        hart_id: usize,
        target_priority: IntrTargetPriority,
    ) -> *mut u32 {
        let id = Self::hart_id_with_priority(hart_id, target_priority);
        (self.base_addr + 0x20_0000 + 0x1000 * id) as *mut u32
    }

    fn claim_comp_ptr_of_hart_with_priority(
        &self,
        hart_id: usize,
        target_priority: IntrTargetPriority,
    ) -> *mut u32 {
        let id = Self::hart_id_with_priority(hart_id, target_priority);
        (self.base_addr + 0x20_0004 + 0x1000 * id) as *mut u32
    }

    unsafe fn new(base_addr: usize) -> Self {
        Self { base_addr }
    }

    fn set_priority(&mut self, intr_source_id: usize, priority: u32) {
        assert!(priority < 8);
        unsafe {
            self.priority_ptr(intr_source_id).write_volatile(priority);
        }
    }

    fn enable(
        &mut self,
        hart_id: usize,
        target_priority: IntrTargetPriority,
        intr_source_id: usize,
    ) {
        let (reg_ptr, shift) = self.enable_ptr(hart_id, target_priority, intr_source_id);
        unsafe {
            reg_ptr.write_volatile(reg_ptr.read_volatile() | 1 << shift);
        }
    }

    fn set_threshold(
        &mut self,
        hart_id: usize,
        target_priority: IntrTargetPriority,
        threshold: u32,
    ) {
        assert!(threshold < 8);
        let threshold_ptr = self.threshold_ptr_of_hart_with_priority(hart_id, target_priority);
        unsafe {
            threshold_ptr.write_volatile(threshold);
        }
    }

    fn claim(&mut self, hart_id: usize, target_priority: IntrTargetPriority) -> u32 {
        let claim_comp_ptr = self.claim_comp_ptr_of_hart_with_priority(hart_id, target_priority);
        unsafe { claim_comp_ptr.read_volatile() }
    }

    fn complete(
        &mut self,
        hart_id: usize,
        target_priority: IntrTargetPriority,
        completion: u32,
    ) {
        let claim_comp_ptr = self.claim_comp_ptr_of_hart_with_priority(hart_id, target_priority);
        unsafe {
            claim_comp_ptr.write_volatile(completion);
        }
    }
}

