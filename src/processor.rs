//! 处理器与调度模块。

use crate::process::{Process, Thread};
use alloc::collections::{BTreeMap, VecDeque};
use core::cell::UnsafeCell;
use tg_task_manage::{Manage, PThreadManager, ProcId, Schedule, ThreadId};

/// 处理器内部类型（双层管理器）。
pub type ProcessorInner = PThreadManager<Process, Thread, ThreadManager, ProcManager>;

/// 全局处理器包装。
pub struct Processor {
    inner: UnsafeCell<ProcessorInner>,
}

unsafe impl Sync for Processor {}

impl Processor {
    pub const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(PThreadManager::new()),
        }
    }

    #[inline]
    pub fn get_mut(&self) -> &mut ProcessorInner {
        unsafe { &mut (*self.inner.get()) }
    }
}

/// 全局处理器实例。
pub static PROCESSOR: Processor = Processor::new();

/// 线程管理器。
pub struct ThreadManager {
    tasks: BTreeMap<ThreadId, Thread>,
    ready_queue: VecDeque<ThreadId>,
}

impl ThreadManager {
    pub fn new() -> Self {
        Self {
            tasks: BTreeMap::new(),
            ready_queue: VecDeque::new(),
        }
    }
}

impl Manage<Thread, ThreadId> for ThreadManager {
    fn insert(&mut self, id: ThreadId, task: Thread) {
        self.tasks.insert(id, task);
    }

    fn get_mut(&mut self, id: ThreadId) -> Option<&mut Thread> {
        self.tasks.get_mut(&id)
    }

    fn delete(&mut self, id: ThreadId) {
        self.tasks.remove(&id);
    }
}

impl Schedule<ThreadId> for ThreadManager {
    fn add(&mut self, id: ThreadId) {
        self.ready_queue.push_back(id);
    }

    fn fetch(&mut self) -> Option<ThreadId> {
        self.ready_queue.pop_front()
    }
}

/// 进程管理器。
pub struct ProcManager {
    procs: BTreeMap<ProcId, Process>,
}

impl ProcManager {
    pub fn new() -> Self {
        Self {
            procs: BTreeMap::new(),
        }
    }
}

impl Manage<Process, ProcId> for ProcManager {
    fn insert(&mut self, id: ProcId, item: Process) {
        self.procs.insert(id, item);
    }

    fn get_mut(&mut self, id: ProcId) -> Option<&mut Process> {
        self.procs.get_mut(&id)
    }

    fn delete(&mut self, id: ProcId) {
        self.procs.remove(&id);
    }
}
