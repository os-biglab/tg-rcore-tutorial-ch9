use core::{
    hint::spin_loop,
    fmt,
    ptr::{read_volatile, write_volatile},
};
use tg_devices::CharDevice;

/// QEMU `virt` 机器上的 ns16550a UART。
pub struct Ns16550a {
    base: usize,
}

impl Ns16550a {
    /// 创建 UART 设备实例。
    pub const fn new(base: usize) -> Self {
        Self { base }
    }

    #[inline]
    fn reg(&self, offset: usize) -> *mut u8 {
        (self.base + offset) as *mut u8
    }

    fn line_status(&self) -> u8 {
        unsafe { read_volatile(self.reg(5)) }
    }

    /// 输入缓冲区是否为空。
    pub fn read_buffer_is_empty(&self) -> bool {
        self.line_status() & 0x01 == 0
    }

    /// 阻塞读取一个字符。
    pub fn read(&self) -> u8 {
        loop {
            if let Some(ch) = self.get_char() {
                return ch;
            }
            spin_loop();
        }
    }

    /// 发送一行文本。
    pub fn write_line(&self, s: &str) {
        for &b in s.as_bytes() {
            self.put_char(b);
        }
        self.put_char(b'\n');
    }
}

impl CharDevice for Ns16550a {
    fn put_char(&self, ch: u8) {
        while self.line_status() & 0x20 == 0 {}
        unsafe { write_volatile(self.reg(0), ch) }
    }

    fn get_char(&self) -> Option<u8> {
        if self.line_status() & 0x01 == 0 {
            None
        } else {
            Some(unsafe { read_volatile(self.reg(0)) })
        }
    }
}

impl fmt::Write for Ns16550a {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_line(s);
        Ok(())
    }
}
