//! 图形与输入设备支持。

use crate::virtio_block::VirtioHal;
use alloc::collections::VecDeque;
use core::slice;
use tg_devices::InputPacket;
use tg_sync::UPIntrFreeCell;
use virtio_drivers::{VirtIOGpu, VirtIOHeader, VirtIOInput};
use spin::Lazy;

const VIRTIO_GPU: usize = 0x1000_2000;
const VIRTIO_INPUT_KBD: usize = 0x1000_3000;
const VIRTIO_INPUT_MOUSE: usize = 0x1000_4000;
const VIRTIO_GPU_IRQ: u32 = 2;
const VIRTIO_INPUT_KBD_IRQ: u32 = 3;
const VIRTIO_INPUT_MOUSE_IRQ: u32 = 4;

struct GpuDevice {
    gpu: UPIntrFreeCell<VirtIOGpu<'static, VirtioHal>>,
    fb_ptr: usize,
    fb_len: usize,
    xres: usize,
    yres: usize,
}

unsafe impl Send for GpuDevice {}
unsafe impl Sync for GpuDevice {}

impl GpuDevice {
    fn new() -> Self {
        unsafe {
            let mut gpu = VirtIOGpu::<VirtioHal>::new(&mut *(VIRTIO_GPU as *mut VirtIOHeader))
                .expect("failed to create VirtIOGpu");
            let frame_buffer = gpu.setup_framebuffer().expect("failed to setup framebuffer");
            let fb_ptr = frame_buffer.as_mut_ptr() as usize;
            let fb_len = frame_buffer.len();
            let (xres, yres) = gpu.resolution();
            Self {
                gpu: UPIntrFreeCell::new(gpu),
                fb_ptr,
                fb_len,
                xres: xres as usize,
                yres: yres as usize,
            }
        }
    }

    fn framebuffer(&self) -> &'static mut [u8] {
        unsafe { slice::from_raw_parts_mut(self.fb_ptr as *mut u8, self.fb_len) }
    }

    fn flush(&self) {
        self.gpu
            .exclusive_access()
            .flush()
            .expect("failed to flush framebuffer");
    }

    fn handle_irq(&self) {
        self.gpu.exclusive_access().ack_interrupt();
    }

    fn framebuffer_len(&self) -> usize {
        self.fb_len
    }

    fn resolution(&self) -> (usize, usize) {
        (self.xres, self.yres)
    }
}

struct InputDevice {
    inner: UPIntrFreeCell<InputInner>,
}

struct InputInner {
    device: VirtIOInput<'static, VirtioHal>,
    queue: VecDeque<InputPacket>,
}

unsafe impl Send for InputInner {}
unsafe impl Send for InputDevice {}
unsafe impl Sync for InputDevice {}

impl InputDevice {
    fn new(mmio: usize) -> Self {
        unsafe {
            Self {
                inner: UPIntrFreeCell::new(InputInner {
                    device: VirtIOInput::<VirtioHal>::new(&mut *(mmio as *mut VirtIOHeader))
                        .expect("failed to create VirtIOInput"),
                    queue: VecDeque::new(),
                }),
            }
        }
    }

    fn poll(&self) {
        let mut inner = self.inner.exclusive_access();
        inner.device.ack_interrupt();
        while let Some(event) = inner.device.pop_pending_event() {
            inner.queue.push_back(InputPacket {
                event_type: event.event_type,
                code: event.code,
                value: event.value,
            });
        }
    }

    fn pop(&self) -> Option<InputPacket> {
        self.poll();
        self.inner.exclusive_access().queue.pop_front()
    }

    fn handle_irq(&self) {
        self.poll();
    }
}

static GPU_DEVICE: Lazy<GpuDevice> = Lazy::new(GpuDevice::new);
static KEYBOARD_DEVICE: Lazy<InputDevice> = Lazy::new(|| InputDevice::new(VIRTIO_INPUT_KBD));
static MOUSE_DEVICE: Lazy<InputDevice> = Lazy::new(|| InputDevice::new(VIRTIO_INPUT_MOUSE));

/// 提前初始化图形与输入设备。
pub fn init() {
    Lazy::force(&GPU_DEVICE);
    Lazy::force(&KEYBOARD_DEVICE);
    Lazy::force(&MOUSE_DEVICE);
}

/// 获取 GPU 帧缓冲区。
pub fn framebuffer() -> &'static mut [u8] {
    GPU_DEVICE.framebuffer()
}

/// 刷新 GPU 帧缓冲区。
pub fn flush() {
    GPU_DEVICE.flush();
}

/// 获取帧缓冲区长度。
pub fn framebuffer_len() -> usize {
    GPU_DEVICE.framebuffer_len()
}

/// 获取帧缓冲区分辨率。
pub fn framebuffer_resolution() -> (usize, usize) {
    GPU_DEVICE.resolution()
}

/// 获取一个输入事件，并将其编码为 `u64`。
pub fn event_get_packed() -> Option<u64> {
    KEYBOARD_DEVICE
        .pop()
        .or_else(|| MOUSE_DEVICE.pop())
        .map(pack_event)
}

/// 按中断号处理设备中断。
pub fn handle_irq(irq: u32) -> bool {
    match irq {
        VIRTIO_GPU_IRQ => {
            GPU_DEVICE.handle_irq();
            true
        }
        VIRTIO_INPUT_KBD_IRQ => {
            KEYBOARD_DEVICE.handle_irq();
            true
        }
        VIRTIO_INPUT_MOUSE_IRQ => {
            MOUSE_DEVICE.handle_irq();
            true
        }
        _ => false,
    }
}

fn pack_event(event: InputPacket) -> u64 {
    ((event.event_type as u64) << 48) | ((event.code as u64) << 32) | event.value as u64
}
