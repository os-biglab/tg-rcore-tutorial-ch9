//! # 第九章：外设与设备抽象
//!
//! 在第八章线程与同步原语的基础上，本章进一步引入：
//! - VirtIO GPU 图形显示；
//! - VirtIO Input 键盘/鼠标输入；
//! - 面向用户态程序的 framebuffer / input syscall。

#![no_std]
#![no_main]
#![cfg_attr(target_arch = "riscv64", deny(warnings, missing_docs))]
#![cfg_attr(not(target_arch = "riscv64"), allow(dead_code, unused_imports))]

mod boards;
mod devices;
mod drivers;
mod fs;
mod process;
mod processor;
mod virtio_block;

#[macro_use]
extern crate tg_console;

#[macro_use]
extern crate alloc;

use crate::{
    fs::{read_all, FS},
    impls::{Sv39Manager, SyscallContext},
    process::{Process, Thread},
    processor::{ProcManager, ProcessorInner, ThreadManager},
};
use alloc::alloc::alloc;
use core::{alloc::Layout, cell::UnsafeCell, mem::MaybeUninit};
use impls::Console;
pub use processor::PROCESSOR;
use riscv::register::*;
#[cfg(not(target_arch = "riscv64"))]
use stub::Sv39;
use tg_console::log;
use tg_easy_fs::{FSManager, OpenFlags};
use tg_kernel_context::foreign::MultislotPortal;
#[cfg(target_arch = "riscv64")]
use tg_kernel_vm::page_table::Sv39;
use tg_kernel_vm::{
    page_table::{MmuMeta, PPN, VAddr, VmFlags, VmMeta, VPN},
    AddressSpace,
};
use tg_signal::SignalResult;
use tg_syscall::Caller;
use tg_task_manage::ProcId;
use tg_devices::UART0;
use xmas_elf::ElfFile;

#[cfg(target_arch = "riscv64")]
const fn build_flags(s: &str) -> VmFlags<Sv39> {
    VmFlags::build_from_str(s)
}

#[cfg(target_arch = "riscv64")]
fn parse_flags(s: &str) -> Result<VmFlags<Sv39>, ()> {
    s.parse()
}

#[cfg(not(target_arch = "riscv64"))]
use stub::{build_flags, parse_flags};

const MEMORY: usize = 48 << 20;
const PROTAL_TRANSIT: VPN<Sv39> = VPN::MAX;

struct KernelSpace {
    inner: UnsafeCell<MaybeUninit<AddressSpace<Sv39, Sv39Manager>>>,
}

unsafe impl Sync for KernelSpace {}

impl KernelSpace {
    const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    unsafe fn write(&self, space: AddressSpace<Sv39, Sv39Manager>) {
        unsafe { *self.inner.get() = MaybeUninit::new(space) };
    }

    pub(crate) unsafe fn assume_init_ref(&self) -> &AddressSpace<Sv39, Sv39Manager> {
        unsafe { &*(*self.inner.get()).as_ptr() }
    }
}

pub(crate) static KERNEL_SPACE: KernelSpace = KernelSpace::new();

const MMIO: &[(usize, usize)] = boards::MMIO;

#[cfg(target_arch = "riscv64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
unsafe extern "C" fn _start() -> ! {
    const STACK_SIZE: usize = 32 * 4096;
    #[unsafe(link_section = ".boot.stack")]
    static mut STACK: [u8; STACK_SIZE] = [0u8; STACK_SIZE];

    core::arch::naked_asm!(
        "la sp, {stack} + {stack_size}",
        "j  {main}",
        stack = sym STACK,
        stack_size = const STACK_SIZE,
        main = sym rust_main,
    )
}

extern "C" fn rust_main() -> ! {
    let layout = tg_linker::KernelLayout::locate();
    unsafe { layout.zero_bss() };
    tg_console::init_console(&Console);
    tg_console::set_log_level(option_env!("LOG"));
    tg_console::test_log();
    tg_kernel_alloc::init(layout.start() as _);
    unsafe {
        tg_kernel_alloc::transfer(core::slice::from_raw_parts_mut(
            layout.end() as _,
            MEMORY - layout.len(),
        ))
    };

    let portal_size = MultislotPortal::calculate_size(1);
    let portal_layout = Layout::from_size_align(portal_size, 1 << Sv39::PAGE_BITS).unwrap();
    let portal_ptr = unsafe { alloc(portal_layout) };
    assert!(portal_layout.size() < 1 << Sv39::PAGE_BITS);
    kernel_space(layout, MEMORY, portal_ptr as _);
    let portal = unsafe { MultislotPortal::init_transit(PROTAL_TRANSIT.base().val(), 1) };

    log_detected_devices();
    devices::init();
    boards::device_init();

    tg_syscall::init_io(&SyscallContext);
    tg_syscall::init_process(&SyscallContext);
    tg_syscall::init_scheduling(&SyscallContext);
    tg_syscall::init_clock(&SyscallContext);
    tg_syscall::init_signal(&SyscallContext);
    tg_syscall::init_thread(&SyscallContext);
    tg_syscall::init_sync_mutex(&SyscallContext);
    tg_syscall::init_devices(&SyscallContext);

    let initproc = read_all(FS.open("initproc", OpenFlags::RDONLY).unwrap());
    if let Some((process, thread)) = Process::from_elf(ElfFile::new(initproc.as_slice()).unwrap()) {
        PROCESSOR.get_mut().set_proc_manager(ProcManager::new());
        PROCESSOR.get_mut().set_manager(ThreadManager::new());
        let (pid, tid) = (process.pid, thread.tid);
        PROCESSOR
            .get_mut()
            .add_proc(pid, process, ProcId::from_usize(usize::MAX));
        PROCESSOR.get_mut().add(tid, thread, pid);
    }

    loop {
        let processor: *mut ProcessorInner = PROCESSOR.get_mut() as *mut ProcessorInner;
        if let Some(task) = unsafe { (*processor).find_next() } {
            unsafe { task.context.execute(portal, ()) };

            match scause::read().cause() {
                scause::Trap::Exception(scause::Exception::UserEnvCall) => {
                    use tg_syscall::{SyscallId as Id, SyscallResult as Ret};
                    let ctx = &mut task.context.context;
                    ctx.move_next();
                    let id: Id = ctx.a(7).into();
                    let args = [ctx.a(0), ctx.a(1), ctx.a(2), ctx.a(3), ctx.a(4), ctx.a(5)];
                    let syscall_ret = tg_syscall::handle(Caller { entity: 0, flow: 0 }, id, args);

                    let current_proc = unsafe { (*processor).get_current_proc().unwrap() };
                    match current_proc.signal.handle_signals(ctx) {
                        SignalResult::ProcessKilled(exit_code) => unsafe {
                            (*processor).make_current_exited(exit_code as _)
                        },
                        _ => match syscall_ret {
                            Ret::Done(ret) => match id {
                                Id::EXIT => unsafe { (*processor).make_current_exited(ret) },
                                Id::SEMAPHORE_DOWN | Id::MUTEX_LOCK | Id::CONDVAR_WAIT => {
                                    let ctx = &mut task.context.context;
                                    *ctx.a_mut(0) = ret as _;
                                    if ret == -1 {
                                        unsafe { (*processor).make_current_blocked() };
                                    } else {
                                        unsafe { (*processor).make_current_suspend() };
                                    }
                                }
                                _ => {
                                    let ctx = &mut task.context.context;
                                    *ctx.a_mut(0) = ret as _;
                                    unsafe { (*processor).make_current_suspend() };
                                }
                            },
                            Ret::Unsupported(_) => {
                                log::info!("id = {id:?}");
                                unsafe { (*processor).make_current_exited(-2) };
                            }
                        },
                    }
                }
                scause::Trap::Interrupt(scause::Interrupt::SupervisorExternal) => {
                    boards::irq_handler();
                    unsafe { (*processor).make_current_suspend() };
                }
                e => {
                    log::error!("unsupported trap: {e:?}");
                    unsafe { (*processor).make_current_exited(-3) };
                }
            }
        } else {
            println!("no task");
            break;
        }
    }

    tg_sbi::shutdown(false)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("{info}");
    tg_sbi::shutdown(true)
}

fn kernel_space(layout: tg_linker::KernelLayout, memory: usize, portal: usize) {
    let mut space = AddressSpace::new();
    for region in layout.iter() {
        log::info!("{region}");
        use tg_linker::KernelRegionTitle::*;
        let flags = match region.title {
            Text => "X_RV",
            Rodata => "__RV",
            Data | Boot => "_WRV",
        };
        let s = VAddr::<Sv39>::new(region.range.start);
        let e = VAddr::<Sv39>::new(region.range.end);
        space.map_extern(
            s.floor()..e.ceil(),
            PPN::new(s.floor().val()),
            build_flags(flags),
        )
    }
    let s = VAddr::<Sv39>::new(layout.end());
    let e = VAddr::<Sv39>::new(layout.start() + memory);
    log::info!("(heap) ---> {:#10x}..{:#10x}", s.val(), e.val());
    space.map_extern(
        s.floor()..e.ceil(),
        PPN::new(s.floor().val()),
        build_flags("_WRV"),
    );
    space.map_extern(
        PROTAL_TRANSIT..PROTAL_TRANSIT + 1,
        PPN::new(portal >> Sv39::PAGE_BITS),
        build_flags("__G_XWRV"),
    );
    println!();
    for (base, len) in MMIO {
        let s = VAddr::<Sv39>::new(*base);
        let e = VAddr::<Sv39>::new(*base + *len);
        log::info!("MMIO range -> {:#10x}..{:#10x}", s.val(), e.val());
        space.map_extern(
            s.floor()..e.ceil(),
            PPN::new(s.floor().val()),
            build_flags("_WRV"),
        );
    }
    unsafe { satp::set(satp::Mode::Sv39, 0, space.root_ppn().val()) };
    unsafe { KERNEL_SPACE.write(space) };
}

fn log_detected_devices() {
    let registry = drivers::scan_devices();
    log::info!("detected {} MMIO devices", registry.len());
    for device in registry.devices() {
        log::info!(
            "device {} kind={:?} base={:#x} len={:#x} irq={:?} vendor={:?}",
            device.name,
            device.kind,
            device.region.base,
            device.region.len,
            device.irq,
            device.vendor_id,
        );
    }
    drivers::uart::Ns16550a::new(UART0.base).write_line("tg ch9 uart ready");
}

fn map_portal(space: &AddressSpace<Sv39, Sv39Manager>) {
    let portal_idx = PROTAL_TRANSIT.index_in(Sv39::MAX_LEVEL);
    space.root()[portal_idx] = unsafe { KERNEL_SPACE.assume_init_ref() }.root()[portal_idx];
}

mod impls {
    use crate::{
        build_flags,
        devices,
        fs::{read_all, Fd, FS},
        process::Process as ProcStruct,
        processor::ProcessorInner,
        Sv39, Thread, PROCESSOR,
    };
    use alloc::sync::Arc;
    use alloc::{
        alloc::{alloc_zeroed, dealloc},
        collections::BTreeSet,
        string::String,
        vec::Vec,
    };
    use core::{alloc::Layout, ptr::NonNull};
    use spin::Mutex;
    use tg_console::log;
    use tg_devices::UART0;
    use tg_easy_fs::{make_pipe, FSManager, OpenFlags, UserBuffer};
    use tg_kernel_vm::{
        page_table::{MmuMeta, PPN, Pte, VAddr, VmFlags, VmMeta, VPN},
        PageManager,
    };
    use tg_signal::SignalNo;
    use tg_sync::{Condvar, Mutex as MutexTrait, MutexBlocking, Semaphore};
    use tg_syscall::*;
    use tg_task_manage::{ProcId, ThreadId};
    use xmas_elf::ElfFile;

    #[repr(transparent)]
    pub struct Sv39Manager(NonNull<Pte<Sv39>>);

    impl Sv39Manager {
        const OWNED: VmFlags<Sv39> = unsafe { VmFlags::from_raw(1 << 8) };

        #[inline]
        fn page_alloc<T>(count: usize) -> *mut T {
            unsafe {
                alloc_zeroed(Layout::from_size_align_unchecked(
                    count << Sv39::PAGE_BITS,
                    1 << Sv39::PAGE_BITS,
                ))
            }
            .cast()
        }
    }

    impl PageManager<Sv39> for Sv39Manager {
        #[inline]
        fn new_root() -> Self {
            Self(NonNull::new(Self::page_alloc(1)).unwrap())
        }

        #[inline]
        fn root_ppn(&self) -> PPN<Sv39> {
            PPN::new(self.0.as_ptr() as usize >> Sv39::PAGE_BITS)
        }

        #[inline]
        fn root_ptr(&self) -> NonNull<Pte<Sv39>> {
            self.0
        }

        #[inline]
        fn p_to_v<T>(&self, ppn: PPN<Sv39>) -> NonNull<T> {
            unsafe { NonNull::new_unchecked(VPN::<Sv39>::new(ppn.val()).base().as_mut_ptr()) }
        }

        #[inline]
        fn v_to_p<T>(&self, ptr: NonNull<T>) -> PPN<Sv39> {
            PPN::new(VAddr::<Sv39>::new(ptr.as_ptr() as _).floor().val())
        }

        #[inline]
        fn check_owned(&self, pte: Pte<Sv39>) -> bool {
            pte.flags().contains(Self::OWNED)
        }

        #[inline]
        fn allocate(&mut self, len: usize, flags: &mut VmFlags<Sv39>) -> NonNull<u8> {
            *flags |= Self::OWNED;
            NonNull::new(Self::page_alloc(len)).unwrap()
        }

        fn deallocate(&mut self, pte: Pte<Sv39>, len: usize) -> usize {
            if !self.check_owned(pte) {
                return 0;
            }
            unsafe {
                dealloc(
                    self.p_to_v::<u8>(pte.ppn()).as_ptr(),
                    Layout::from_size_align_unchecked(len << Sv39::PAGE_BITS, 1 << Sv39::PAGE_BITS),
                );
            }
            len
        }

        fn drop_root(&mut self) {
            unsafe {
                dealloc(
                    self.0.as_ptr().cast(),
                    Layout::from_size_align_unchecked(1 << Sv39::PAGE_BITS, 1 << Sv39::PAGE_BITS),
                );
            }
        }
    }

    pub struct Console;
    impl tg_console::Console for Console {
        fn put_char(&self, c: u8) {
            tg_sbi::console_putchar(c);
        }
    }

    pub struct SyscallContext;
    const READABLE: VmFlags<Sv39> = build_flags("RV");
    const WRITEABLE: VmFlags<Sv39> = build_flags("W_V");
    const DEADLOCK_ERR: isize = -0xdead;
    const FRAMEBUFFER_VA: usize = 0x1000_0000;

    fn has_path_mutex(
        proc: &ProcStruct,
        from: ThreadId,
        target: ThreadId,
        visited: &mut BTreeSet<ThreadId>,
    ) -> bool {
        for (mutex_id, waiters) in proc.mutex_waiters.iter().enumerate() {
            if !waiters.contains(&from) {
                continue;
            }
            if let Some(owner) = proc.mutex_owner.get(mutex_id).copied().flatten() {
                if owner == target {
                    return true;
                }
                if visited.insert(owner) && has_path_mutex(proc, owner, target, visited) {
                    return true;
                }
            }
        }
        false
    }

    fn would_deadlock_mutex(proc: &ProcStruct, waiter: ThreadId, owner: ThreadId) -> bool {
        if waiter == owner {
            return true;
        }
        let mut visited = BTreeSet::new();
        visited.insert(owner);
        has_path_mutex(proc, owner, waiter, &mut visited)
    }

    fn would_deadlock_sem(proc: &ProcStruct, waiter: ThreadId, sem_id: usize) -> bool {
        let m = proc.sem_total.len();
        if sem_id >= m {
            return false;
        }

        let mut tids = BTreeSet::new();
        for sem in proc.sem_allocation.iter() {
            for (&tid, &count) in sem.iter() {
                if count > 0 {
                    tids.insert(tid);
                }
            }
        }
        for sem in proc.sem_need.iter() {
            for (&tid, &need) in sem.iter() {
                if need > 0 {
                    tids.insert(tid);
                }
            }
        }
        tids.insert(waiter);

        let thread_list: Vec<ThreadId> = tids.into_iter().collect();
        let n = thread_list.len();
        if n == 0 {
            return false;
        }

        let mut allocation = vec![vec![0usize; m]; n];
        let mut need = vec![vec![0usize; m]; n];
        for (i, tid) in thread_list.iter().enumerate() {
            for j in 0..m {
                allocation[i][j] = proc
                    .sem_allocation
                    .get(j)
                    .and_then(|s| s.get(tid).copied())
                    .unwrap_or(0);
                need[i][j] = proc
                    .sem_need
                    .get(j)
                    .and_then(|s| s.get(tid).copied())
                    .unwrap_or(0);
            }
        }

        if let Some(i) = thread_list.iter().position(|tid| *tid == waiter) {
            need[i][sem_id] = need[i][sem_id].saturating_add(1);
        }

        let mut work = vec![0usize; m];
        for j in 0..m {
            let allocated_sum: usize = allocation.iter().map(|row| row[j]).sum();
            work[j] = proc.sem_total[j].saturating_sub(allocated_sum);
        }

        let mut finish = vec![false; n];
        loop {
            let mut progress = false;
            for i in 0..n {
                if finish[i] {
                    continue;
                }
                if (0..m).all(|j| need[i][j] <= work[j]) {
                    for j in 0..m {
                        work[j] = work[j].saturating_add(allocation[i][j]);
                    }
                    finish[i] = true;
                    progress = true;
                }
            }
            if !progress {
                break;
            }
        }

        finish.iter().any(|done| !done)
    }

    impl IO for SyscallContext {
        fn write(&self, _caller: Caller, fd: usize, buf: usize, count: usize) -> isize {
            let current = PROCESSOR.get_mut().get_current_proc().unwrap();
            if let Some(ptr) = current.address_space.translate(VAddr::new(buf), READABLE) {
                if fd == STDOUT || fd == STDDEBUG {
                    print!("{}", unsafe {
                        core::str::from_utf8_unchecked(core::slice::from_raw_parts(ptr.as_ptr(), count))
                    });
                    count as _
                } else if let Some(file) = &current.fd_table[fd] {
                    let file = file.lock();
                    if file.writable() {
                        let mut v: Vec<&'static mut [u8]> = Vec::new();
                        unsafe { v.push(core::slice::from_raw_parts_mut(ptr.as_ptr(), count)) };
                        file.write(UserBuffer::new(v)) as _
                    } else {
                        log::error!("file not writable");
                        -1
                    }
                } else {
                    log::error!("unsupported fd: {fd}");
                    -1
                }
            } else {
                log::error!("ptr not readable");
                -1
            }
        }

        fn read(&self, _caller: Caller, fd: usize, buf: usize, count: usize) -> isize {
            let current = PROCESSOR.get_mut().get_current_proc().unwrap();
            if let Some(ptr) = current.address_space.translate(VAddr::new(buf), WRITEABLE) {
                if fd == STDIN {
                    let uart = crate::drivers::uart::Ns16550a::new(UART0.base);
                    let mut ptr = ptr.as_ptr();
                    for _ in 0..count {
                        unsafe {
                            *ptr = uart.read();
                            ptr = ptr.add(1);
                        }
                    }
                    count as _
                } else if let Some(file) = &current.fd_table[fd] {
                    let file = file.lock();
                    if file.readable() {
                        let mut v: Vec<&'static mut [u8]> = Vec::new();
                        unsafe { v.push(core::slice::from_raw_parts_mut(ptr.as_ptr(), count)) };
                        file.read(UserBuffer::new(v)) as _
                    } else {
                        log::error!("file not readable");
                        -1
                    }
                } else {
                    log::error!("unsupported fd: {fd}");
                    -1
                }
            } else {
                log::error!("ptr not writeable");
                -1
            }
        }

        fn open(&self, _caller: Caller, path: usize, flags: usize) -> isize {
            let current = PROCESSOR.get_mut().get_current_proc().unwrap();
            if let Some(ptr) = current.address_space.translate(VAddr::new(path), READABLE) {
                let mut string = String::new();
                let mut raw_ptr: *mut u8 = ptr.as_ptr();
                loop {
                    unsafe {
                        let ch = *raw_ptr;
                        if ch == 0 {
                            break;
                        }
                        string.push(ch as char);
                        raw_ptr = (raw_ptr as usize + 1) as *mut u8;
                    }
                }
                if let Some(file_handle) =
                    FS.open(string.as_str(), OpenFlags::from_bits(flags as u32).unwrap())
                {
                    let new_fd = current.fd_table.len();
                    current
                        .fd_table
                        .push(Some(Mutex::new(Fd::File((*file_handle).clone()))));
                    new_fd as isize
                } else {
                    -1
                }
            } else {
                log::error!("ptr not writeable");
                -1
            }
        }

        fn close(&self, _caller: Caller, fd: usize) -> isize {
            let current = PROCESSOR.get_mut().get_current_proc().unwrap();
            if fd >= current.fd_table.len() || current.fd_table[fd].is_none() {
                return -1;
            }
            current.fd_table[fd].take();
            0
        }

        fn pipe(&self, _caller: Caller, pipe: usize) -> isize {
            let current = PROCESSOR.get_mut().get_current_proc().unwrap();
            let (read_end, write_end) = make_pipe();
            let read_fd = current.fd_table.len();
            let write_fd = read_fd + 1;
            if let Some(mut ptr) = current
                .address_space
                .translate::<usize>(VAddr::new(pipe), WRITEABLE)
            {
                unsafe { *ptr.as_mut() = read_fd };
            } else {
                return -1;
            }
            if let Some(mut ptr) = current.address_space.translate::<usize>(
                VAddr::new(pipe + core::mem::size_of::<usize>()),
                WRITEABLE,
            ) {
                unsafe { *ptr.as_mut() = write_fd };
            } else {
                return -1;
            }
            current.fd_table.push(Some(Mutex::new(Fd::PipeRead(read_end))));
            current.fd_table.push(Some(Mutex::new(Fd::PipeWrite(write_end))));
            0
        }
    }

    impl Process for SyscallContext {
        fn exit(&self, _caller: Caller, exit_code: usize) -> isize {
            exit_code as isize
        }

        fn fork(&self, _caller: Caller) -> isize {
            let processor: *mut ProcessorInner = PROCESSOR.get_mut() as *mut ProcessorInner;
            let current_proc = unsafe { (*processor).get_current_proc().unwrap() };
            let parent_pid = current_proc.pid;
            let (proc, mut thread) = current_proc.fork().unwrap();
            let pid = proc.pid;
            *thread.context.context.a_mut(0) = 0 as _;
            unsafe {
                (*processor).add_proc(pid, proc, parent_pid);
                (*processor).add(thread.tid, thread, pid);
            }
            pid.get_usize() as isize
        }

        fn exec(&self, _caller: Caller, path: usize, count: usize) -> isize {
            let current = PROCESSOR.get_mut().get_current_proc().unwrap();
            current
                .address_space
                .translate(VAddr::new(path), READABLE)
                .map(|ptr| unsafe {
                    core::str::from_utf8_unchecked(core::slice::from_raw_parts(ptr.as_ptr(), count))
                })
                .and_then(|name| FS.open(name, OpenFlags::RDONLY))
                .map_or_else(
                    || {
                        log::error!("unknown app, select one in the list: ");
                        FS.readdir("").unwrap().into_iter().for_each(|app| println!("{app}"));
                        println!();
                        -1
                    },
                    |fd| {
                        current.exec(ElfFile::new(&read_all(fd)).unwrap());
                        0
                    },
                )
        }

        fn wait(&self, _caller: Caller, pid: isize, exit_code_ptr: usize) -> isize {
            let processor: *mut ProcessorInner = PROCESSOR.get_mut() as *mut ProcessorInner;
            let current = unsafe { (*processor).get_current_proc().unwrap() };
            if let Some((dead_pid, exit_code)) = unsafe { (*processor).wait(ProcId::from_usize(pid as usize)) } {
                if let Some(mut ptr) = current
                    .address_space
                    .translate::<i32>(VAddr::new(exit_code_ptr), WRITEABLE)
                {
                    unsafe { *ptr.as_mut() = exit_code as i32 };
                }
                dead_pid.get_usize() as isize
            } else {
                -1
            }
        }

        fn getpid(&self, _caller: Caller) -> isize {
            PROCESSOR.get_mut().get_current_proc().unwrap().pid.get_usize() as _
        }
    }

    impl Scheduling for SyscallContext {
        fn sched_yield(&self, _caller: Caller) -> isize {
            0
        }
    }

    impl Clock for SyscallContext {
        fn clock_gettime(&self, _caller: Caller, clock_id: ClockId, tp: usize) -> isize {
            match clock_id {
                ClockId::CLOCK_MONOTONIC => {
                    if let Some(mut ptr) = PROCESSOR
                        .get_mut()
                        .get_current_proc()
                        .unwrap()
                        .address_space
                        .translate(VAddr::new(tp), WRITEABLE)
                    {
                        let time = riscv::register::time::read() * 10000 / 125;
                        *unsafe { ptr.as_mut() } = TimeSpec {
                            tv_sec: time / 1_000_000_000,
                            tv_nsec: time % 1_000_000_000,
                        };
                        0
                    } else {
                        log::error!("ptr not readable");
                        -1
                    }
                }
                _ => -1,
            }
        }
    }

    impl Signal for SyscallContext {
        fn kill(&self, _caller: Caller, pid: isize, signum: u8) -> isize {
            if let Some(target_task) = PROCESSOR.get_mut().get_proc(ProcId::from_usize(pid as usize)) {
                if let Ok(signal_no) = SignalNo::try_from(signum) {
                    if signal_no != SignalNo::ERR {
                        target_task.signal.add_signal(signal_no);
                        return 0;
                    }
                }
            }
            -1
        }

        fn sigaction(&self, _caller: Caller, signum: u8, action: usize, old_action: usize) -> isize {
            if signum as usize > tg_signal::MAX_SIG {
                return -1;
            }
            let current = PROCESSOR.get_mut().get_current_proc().unwrap();
            if let Ok(signal_no) = SignalNo::try_from(signum) {
                if signal_no == SignalNo::ERR {
                    return -1;
                }
                if old_action != 0 {
                    if let Some(mut ptr) = current.address_space.translate(VAddr::new(old_action), WRITEABLE) {
                        if let Some(signal_action) = current.signal.get_action_ref(signal_no) {
                            *unsafe { ptr.as_mut() } = signal_action;
                        } else {
                            return -1;
                        }
                    } else {
                        return -1;
                    }
                }
                if action != 0 {
                    if let Some(ptr) = current.address_space.translate(VAddr::new(action), READABLE) {
                        if !current.signal.set_action(signal_no, &unsafe { *ptr.as_ptr() }) {
                            return -1;
                        }
                    } else {
                        return -1;
                    }
                }
                return 0;
            }
            -1
        }

        fn sigprocmask(&self, _caller: Caller, mask: usize) -> isize {
            PROCESSOR
                .get_mut()
                .get_current_proc()
                .unwrap()
                .signal
                .update_mask(mask) as isize
        }

        fn sigreturn(&self, _caller: Caller) -> isize {
            let processor: *mut ProcessorInner = PROCESSOR.get_mut() as *mut ProcessorInner;
            let current = unsafe { (*processor).get_current_proc().unwrap() };
            let current_thread = unsafe { (*processor).current().unwrap() };
            if current.signal.sig_return(&mut current_thread.context.context) {
                0
            } else {
                -1
            }
        }
    }

    impl tg_syscall::Thread for SyscallContext {
        fn thread_create(&self, _caller: Caller, entry: usize, arg: usize) -> isize {
            let processor: *mut ProcessorInner = PROCESSOR.get_mut() as *mut ProcessorInner;
            let current_proc = unsafe { (*processor).get_current_proc().unwrap() };
            let mut vpn = VPN::<Sv39>::new((1 << 26) - 2);
            let addrspace = &mut current_proc.address_space;
            loop {
                let idx = vpn.index_in(Sv39::MAX_LEVEL);
                if !addrspace.root()[idx].is_valid() {
                    break;
                }
                vpn = VPN::<Sv39>::new(vpn.val() - 3);
            }
            let stack = unsafe {
                alloc_zeroed(Layout::from_size_align_unchecked(
                    2 << Sv39::PAGE_BITS,
                    1 << Sv39::PAGE_BITS,
                ))
            };
            addrspace.map_extern(
                vpn..vpn + 2,
                PPN::new(stack as usize >> Sv39::PAGE_BITS),
                build_flags("U_WRV"),
            );
            let satp = (8 << 60) | addrspace.root_ppn().val();
            let mut context = tg_kernel_context::LocalContext::user(entry);
            *context.sp_mut() = (vpn + 2).base().val();
            *context.a_mut(0) = arg;
            let thread = Thread::new(satp, context);
            let tid = thread.tid;
            unsafe { (*processor).add(tid, thread, current_proc.pid) };
            tid.get_usize() as _
        }

        fn gettid(&self, _caller: Caller) -> isize {
            PROCESSOR.get_mut().current().unwrap().tid.get_usize() as _
        }

        fn waittid(&self, _caller: Caller, tid: usize) -> isize {
            let processor: *mut ProcessorInner = PROCESSOR.get_mut() as *mut ProcessorInner;
            let current_thread = unsafe { (*processor).current().unwrap() };
            if tid == current_thread.tid.get_usize() {
                return -1;
            }
            if let Some(exit_code) = unsafe { (*processor).waittid(ThreadId::from_usize(tid)) } {
                exit_code
            } else {
                -1
            }
        }
    }

    impl SyncMutex for SyscallContext {
        fn semaphore_create(&self, _caller: Caller, res_count: usize) -> isize {
            let current_proc = PROCESSOR.get_mut().get_current_proc().unwrap();
            let id = if let Some(id) = current_proc
                .semaphore_list
                .iter()
                .enumerate()
                .find(|(_, item)| item.is_none())
                .map(|(id, _)| id)
            {
                current_proc.semaphore_list[id] = Some(Arc::new(Semaphore::new(res_count)));
                if id >= current_proc.sem_allocation.len() {
                    current_proc.sem_allocation.resize_with(id + 1, Default::default);
                }
                if id >= current_proc.sem_need.len() {
                    current_proc.sem_need.resize_with(id + 1, Default::default);
                }
                if id >= current_proc.sem_total.len() {
                    current_proc.sem_total.resize(id + 1, 0);
                }
                current_proc.sem_allocation[id].clear();
                current_proc.sem_need[id].clear();
                current_proc.sem_total[id] = res_count;
                id
            } else {
                current_proc.semaphore_list.push(Some(Arc::new(Semaphore::new(res_count))));
                current_proc.sem_allocation.push(Default::default());
                current_proc.sem_need.push(Default::default());
                current_proc.sem_total.push(res_count);
                current_proc.semaphore_list.len() - 1
            };
            id as isize
        }

        fn semaphore_up(&self, _caller: Caller, sem_id: usize) -> isize {
            let processor: *mut ProcessorInner = PROCESSOR.get_mut() as *mut ProcessorInner;
            let tid = unsafe { (*processor).current().unwrap().tid };
            let current_proc = unsafe { (*processor).get_current_proc().unwrap() };
            if sem_id >= current_proc.semaphore_list.len() || current_proc.semaphore_list[sem_id].is_none() {
                return -1;
            }
            let sem = Arc::clone(current_proc.semaphore_list[sem_id].as_ref().unwrap());

            if sem_id < current_proc.sem_allocation.len() {
                let mut remove = false;
                if let Some(count) = current_proc.sem_allocation[sem_id].get_mut(&tid) {
                    if *count > 0 {
                        *count -= 1;
                    }
                    remove = *count == 0;
                }
                if remove {
                    current_proc.sem_allocation[sem_id].remove(&tid);
                }
            }

            if let Some(tid) = sem.up() {
                if sem_id < current_proc.sem_need.len() {
                    let mut remove = false;
                    if let Some(need) = current_proc.sem_need[sem_id].get_mut(&tid) {
                        if *need > 0 {
                            *need -= 1;
                        }
                        remove = *need == 0;
                    }
                    if remove {
                        current_proc.sem_need[sem_id].remove(&tid);
                    }
                }
                if sem_id < current_proc.sem_allocation.len() {
                    *current_proc.sem_allocation[sem_id].entry(tid).or_insert(0) += 1;
                }
                unsafe { (*processor).re_enque(tid) };
            }
            0
        }

        fn semaphore_down(&self, _caller: Caller, sem_id: usize) -> isize {
            let processor: *mut ProcessorInner = PROCESSOR.get_mut() as *mut ProcessorInner;
            let current = unsafe { (*processor).current().unwrap() };
            let tid = current.tid;
            let current_proc = unsafe { (*processor).get_current_proc().unwrap() };
            if sem_id >= current_proc.semaphore_list.len() || current_proc.semaphore_list[sem_id].is_none() {
                return -1;
            }
            let sem = Arc::clone(current_proc.semaphore_list[sem_id].as_ref().unwrap());
            let should_block = {
                let sem_inner = sem.inner.exclusive_access();
                sem_inner.count <= 0
            };
            if should_block
                && current_proc.deadlock_detect_enabled
                && would_deadlock_sem(current_proc, tid, sem_id)
            {
                return DEADLOCK_ERR;
            }
            if sem.down(tid) {
                if sem_id < current_proc.sem_allocation.len() {
                    *current_proc.sem_allocation[sem_id].entry(tid).or_insert(0) += 1;
                }
                0
            } else {
                if sem_id < current_proc.sem_need.len() {
                    *current_proc.sem_need[sem_id].entry(tid).or_insert(0) += 1;
                }
                -1
            }
        }

        fn mutex_create(&self, _caller: Caller, blocking: bool) -> isize {
            let new_mutex: Option<Arc<dyn MutexTrait>> = if blocking {
                Some(Arc::new(MutexBlocking::new()))
            } else {
                None
            };
            let current_proc = PROCESSOR.get_mut().get_current_proc().unwrap();
            if let Some(id) = current_proc
                .mutex_list
                .iter()
                .enumerate()
                .find(|(_, item)| item.is_none())
                .map(|(id, _)| id)
            {
                current_proc.mutex_list[id] = new_mutex;
                if id >= current_proc.mutex_owner.len() {
                    current_proc.mutex_owner.resize(id + 1, None);
                }
                if id >= current_proc.mutex_waiters.len() {
                    current_proc.mutex_waiters.resize_with(id + 1, Default::default);
                }
                current_proc.mutex_owner[id] = None;
                current_proc.mutex_waiters[id].clear();
                id as isize
            } else {
                current_proc.mutex_list.push(new_mutex);
                current_proc.mutex_owner.push(None);
                current_proc.mutex_waiters.push(Default::default());
                current_proc.mutex_list.len() as isize - 1
            }
        }

        fn mutex_unlock(&self, _caller: Caller, mutex_id: usize) -> isize {
            let processor: *mut ProcessorInner = PROCESSOR.get_mut() as *mut ProcessorInner;
            let tid = unsafe { (*processor).current().unwrap().tid };
            let current_proc = unsafe { (*processor).get_current_proc().unwrap() };
            if mutex_id >= current_proc.mutex_list.len() || current_proc.mutex_list[mutex_id].is_none() {
                return -1;
            }
            let mutex = Arc::clone(current_proc.mutex_list[mutex_id].as_ref().unwrap());
            if mutex_id < current_proc.mutex_owner.len() && current_proc.mutex_owner[mutex_id] == Some(tid) {
                current_proc.mutex_owner[mutex_id] = None;
            }
            if let Some(tid) = mutex.unlock() {
                if mutex_id < current_proc.mutex_waiters.len() {
                    current_proc.mutex_waiters[mutex_id].remove(&tid);
                }
                if mutex_id < current_proc.mutex_owner.len() {
                    current_proc.mutex_owner[mutex_id] = Some(tid);
                }
                unsafe { (*processor).re_enque(tid) };
            }
            0
        }

        fn mutex_lock(&self, _caller: Caller, mutex_id: usize) -> isize {
            let processor: *mut ProcessorInner = PROCESSOR.get_mut() as *mut ProcessorInner;
            let current = unsafe { (*processor).current().unwrap() };
            let tid = current.tid;
            let current_proc = unsafe { (*processor).get_current_proc().unwrap() };
            if mutex_id >= current_proc.mutex_list.len() || current_proc.mutex_list[mutex_id].is_none() {
                return -1;
            }
            if current_proc.deadlock_detect_enabled {
                if let Some(owner) = current_proc.mutex_owner.get(mutex_id).copied().flatten() {
                    if would_deadlock_mutex(current_proc, tid, owner) {
                        return DEADLOCK_ERR;
                    }
                }
            }
            let mutex = Arc::clone(current_proc.mutex_list[mutex_id].as_ref().unwrap());
            if mutex.lock(tid) {
                if mutex_id < current_proc.mutex_owner.len() {
                    current_proc.mutex_owner[mutex_id] = Some(tid);
                }
                if mutex_id < current_proc.mutex_waiters.len() {
                    current_proc.mutex_waiters[mutex_id].remove(&tid);
                }
                0
            } else {
                if mutex_id < current_proc.mutex_waiters.len() {
                    current_proc.mutex_waiters[mutex_id].insert(tid);
                }
                -1
            }
        }

        fn condvar_create(&self, _caller: Caller, _arg: usize) -> isize {
            let current_proc = PROCESSOR.get_mut().get_current_proc().unwrap();
            let id = if let Some(id) = current_proc
                .condvar_list
                .iter()
                .enumerate()
                .find(|(_, item)| item.is_none())
                .map(|(id, _)| id)
            {
                current_proc.condvar_list[id] = Some(Arc::new(Condvar::new()));
                id
            } else {
                current_proc.condvar_list.push(Some(Arc::new(Condvar::new())));
                current_proc.condvar_list.len() - 1
            };
            id as isize
        }

        fn condvar_signal(&self, _caller: Caller, condvar_id: usize) -> isize {
            let processor: *mut ProcessorInner = PROCESSOR.get_mut() as *mut ProcessorInner;
            let current_proc = unsafe { (*processor).get_current_proc().unwrap() };
            let condvar = Arc::clone(current_proc.condvar_list[condvar_id].as_ref().unwrap());
            if let Some(tid) = condvar.signal() {
                unsafe { (*processor).re_enque(tid) };
            }
            0
        }

        fn condvar_wait(&self, _caller: Caller, condvar_id: usize, mutex_id: usize) -> isize {
            let processor: *mut ProcessorInner = PROCESSOR.get_mut() as *mut ProcessorInner;
            let current = unsafe { (*processor).current().unwrap() };
            let tid = current.tid;
            let current_proc = unsafe { (*processor).get_current_proc().unwrap() };
            if condvar_id >= current_proc.condvar_list.len() || current_proc.condvar_list[condvar_id].is_none() {
                return -1;
            }
            if mutex_id >= current_proc.mutex_list.len() || current_proc.mutex_list[mutex_id].is_none() {
                return -1;
            }
            let condvar = Arc::clone(current_proc.condvar_list[condvar_id].as_ref().unwrap());
            let mutex = Arc::clone(current_proc.mutex_list[mutex_id].as_ref().unwrap());
            if mutex_id < current_proc.mutex_owner.len() && current_proc.mutex_owner[mutex_id] == Some(tid) {
                current_proc.mutex_owner[mutex_id] = None;
            }
            let (flag, waking_tid) = condvar.wait_with_mutex(tid, mutex);
            if let Some(waking_tid) = waking_tid {
                if mutex_id < current_proc.mutex_waiters.len() {
                    current_proc.mutex_waiters[mutex_id].remove(&waking_tid);
                }
                if mutex_id < current_proc.mutex_owner.len() {
                    current_proc.mutex_owner[mutex_id] = Some(waking_tid);
                }
                unsafe { (*processor).re_enque(waking_tid) };
            }
            if !flag {
                if mutex_id < current_proc.mutex_waiters.len() {
                    current_proc.mutex_waiters[mutex_id].insert(tid);
                }
                -1
            } else {
                if mutex_id < current_proc.mutex_owner.len() {
                    current_proc.mutex_owner[mutex_id] = Some(tid);
                }
                if mutex_id < current_proc.mutex_waiters.len() {
                    current_proc.mutex_waiters[mutex_id].remove(&tid);
                }
                0
            }
        }

        fn enable_deadlock_detect(&self, _caller: Caller, is_enable: i32) -> isize {
            let current_proc = PROCESSOR.get_mut().get_current_proc().unwrap();
            match is_enable {
                0 => {
                    current_proc.deadlock_detect_enabled = false;
                    0
                }
                1 => {
                    current_proc.deadlock_detect_enabled = true;
                    0
                }
                _ => -1,
            }
        }
    }

    impl Devices for SyscallContext {
        fn framebuffer(&self, _caller: Caller) -> isize {
            let current = PROCESSOR.get_mut().get_current_proc().unwrap();
            if !current.framebuffer_mapped {
                let len = devices::framebuffer_len();
                let pages = len.div_ceil(1 << Sv39::PAGE_BITS);
                let buffer = unsafe {
                    alloc_zeroed(Layout::from_size_align_unchecked(
                        pages << Sv39::PAGE_BITS,
                        1 << Sv39::PAGE_BITS,
                    ))
                };
                let start = VAddr::<Sv39>::new(FRAMEBUFFER_VA).floor();
                current.address_space.map_extern(
                    start..start + pages,
                    PPN::new(buffer as usize >> Sv39::PAGE_BITS),
                    build_flags("U_WRV"),
                );
                current.framebuffer_mapped = true;
            }
            FRAMEBUFFER_VA as isize
        }

        fn framebuffer_flush(&self, _caller: Caller) -> isize {
            let current = PROCESSOR.get_mut().get_current_proc().unwrap();
            if !current.framebuffer_mapped {
                return -1;
            }
            let src_ptr = if let Some(ptr) = current
                .address_space
                .translate::<u8>(VAddr::new(FRAMEBUFFER_VA), READABLE)
            {
                ptr
            } else {
                return -1;
            };
            let src = unsafe {
                core::slice::from_raw_parts(src_ptr.as_ptr(), devices::framebuffer_len())
            };
            let dst = devices::framebuffer();
            let len = core::cmp::min(src.len(), dst.len());
            dst[..len].copy_from_slice(&src[..len]);
            devices::flush();
            0
        }

        fn framebuffer_info(&self, _caller: Caller) -> isize {
            let (xres, yres) = devices::framebuffer_resolution();
            (((xres as u64) << 32) | yres as u64) as isize
        }

        fn event_get(&self, _caller: Caller) -> isize {
            devices::event_get_packed().map(|event| event as isize).unwrap_or(0)
        }

        fn key_pressed(&self, _caller: Caller) -> isize {
            if !crate::drivers::uart::Ns16550a::new(UART0.base).read_buffer_is_empty() {
                1
            } else {
                0
            }
        }
    }
}

#[cfg(not(target_arch = "riscv64"))]
mod stub {
    use tg_kernel_vm::page_table::{MmuMeta, VmFlags};

    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
    pub struct Sv39;

    impl MmuMeta for Sv39 {
        const P_ADDR_BITS: usize = 56;
        const PAGE_BITS: usize = 12;
        const LEVEL_BITS: &'static [usize] = &[9, 9, 9];
        const PPN_POS: usize = 10;

        fn is_leaf(value: usize) -> bool {
            value & 0b1110 != 0
        }
    }

    pub const fn build_flags(_s: &str) -> VmFlags<Sv39> {
        unsafe { VmFlags::from_raw(0) }
    }

    pub fn parse_flags(_s: &str) -> Result<VmFlags<Sv39>, ()> {
        Ok(unsafe { VmFlags::from_raw(0) })
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn main() -> i32 {
        0
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn __libc_start_main() -> i32 {
        0
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn rust_eh_personality() {}
}
