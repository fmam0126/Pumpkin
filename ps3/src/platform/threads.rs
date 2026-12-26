//! PPU threads, POSIX thread-local keys and the futex operations used by std.

use super::{abort, duration, fail, monotonic};
use ps3::sys::{
    error::{CELL_ETIMEDOUT, CELL_OK},
    syscalls::{self, raw},
};
use spin::Mutex;
use std::{
    arch::asm,
    ffi::{c_char, c_void},
    io, ptr,
    sync::atomic::{
        AtomicBool, AtomicI32, AtomicPtr, AtomicU8, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    },
};

const MAX_THREADS: usize = 32;
const MAX_KEYS: usize = 128;
const DESTRUCTOR_PASSES: usize = 4;
const PRIORITY: i32 = 1001;
const STACK_SIZE: usize = 2 * 1024 * 1024;

type Destructor = unsafe extern "C" fn(*mut c_void);
type Start = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
static KEYS: Mutex<[Option<Option<Destructor>>; MAX_KEYS]> = Mutex::new([None; MAX_KEYS]);

struct Thread {
    stack: AtomicU64,
    ticker: AtomicBool,
    errno: AtomicI32,
    semaphore: AtomicU32,
    values: [AtomicPtr<c_void>; MAX_KEYS],
}

static THREADS: [Thread; MAX_THREADS] = [const {
    Thread {
        stack: AtomicU64::new(0),
        ticker: AtomicBool::new(false),
        errno: AtomicI32::new(0),
        semaphore: AtomicU32::new(0),
        values: [const { AtomicPtr::new(ptr::null_mut()) }; MAX_KEYS],
    }
}; MAX_THREADS];

// A hint per 64 KiB stack region avoids scanning the TLS arrays on every
// lookup. A colliding address or a reused slot must still match the live stack.
static STACK_HINTS: [AtomicU8; 1024] = [const { AtomicU8::new(0) }; 1024];
const _: () = assert!(MAX_THREADS <= u8::MAX as usize + 1);

// The SDK starts secondary threads with r13 = 0. Identify a thread by its
// disjoint stack instead of taking over the firmware's thread pointer.
fn index() -> usize {
    let sp: u32;
    unsafe { asm!("mr {}, 1", out(reg) sp, options(nostack, nomem, preserves_flags)) };
    let matches = |t: &Thread| {
        // Slot reuse synchronizes in register(). Only this thread owns its stack.
        let range = t.stack.load(Relaxed);
        sp.wrapping_sub((range >> 32) as u32) < range as u32
    };
    let hint = &STACK_HINTS[(sp >> 16) as usize % STACK_HINTS.len()];
    let cached = usize::from(hint.load(Relaxed));
    if matches(&THREADS[cached]) {
        return cached;
    }
    let i = THREADS.iter().position(matches).unwrap_or_else(|| {
        syscalls::sys_tty_write("Unknown PPU thread stack\n");
        abort()
    });
    hint.store(i as u8, Relaxed);
    i
}

fn current() -> &'static Thread {
    &THREADS[index()]
}

pub(crate) fn mark_ticker() {
    current().ticker.store(true, Relaxed);
}

pub(crate) fn register() -> io::Result<()> {
    let mut stack = raw::SysPpuThreadStack::default();
    let attr = raw::SysSemaphoreAttribute {
        protocol: raw::SYS_SYNC_FIFO,
        pshared: raw::SYS_SYNC_NOT_PROCESS_SHARED,
        ipc_key: 0,
        flags: 0,
        reserved: 0,
        name: *b"pumpkin\0",
    };
    let mut sem = 0;
    unsafe {
        if raw::sys_ppu_thread_get_stack_information(&mut stack) != CELL_OK
            || raw::sys_semaphore_create(&mut sem, &attr, 0, 1) != CELL_OK
        {
            return Err(io::Error::from_raw_os_error(libc::EAGAIN));
        }
    }
    let range = (u64::from(stack.address) << 32) | u64::from(stack.size);
    for t in &THREADS {
        if t.stack.compare_exchange(0, range, Acquire, Relaxed).is_ok() {
            t.semaphore.store(sem, Relaxed);
            t.errno.store(0, Relaxed);
            return Ok(());
        }
    }
    unsafe { raw::sys_semaphore_destroy(sem) };
    Err(io::Error::from_raw_os_error(libc::EAGAIN))
}

fn unregister() {
    let thread = current();
    for _ in 0..DESTRUCTOR_PASSES {
        let mut done = true;
        for (key, entry) in thread.values.iter().enumerate() {
            let value = entry.swap(ptr::null_mut(), Relaxed);
            if !value.is_null() {
                let destroy = KEYS.lock()[key].flatten();
                if let Some(destroy) = destroy {
                    unsafe { destroy(value) };
                    done = false;
                }
            }
        }
        if done {
            break;
        }
    }
    for entry in &thread.values {
        entry.store(ptr::null_mut(), Relaxed);
    }
    unsafe { raw::sys_semaphore_destroy(thread.semaphore.load(Relaxed)) };
    thread.ticker.store(false, Relaxed);
    thread.stack.store(0, Release);
}

pub(super) fn set_errno(err: i32) {
    current().errno.store(err, Relaxed);
}

#[unsafe(no_mangle)]
extern "C" fn __errno_location() -> *mut i32 {
    current().errno.as_ptr()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_key_create(key: *mut u32, destructor: Option<Destructor>) -> i32 {
    let mut keys = KEYS.lock();
    let Some(index) = keys.iter().position(Option::is_none) else {
        return libc::EAGAIN;
    };
    keys[index] = Some(destructor);
    unsafe { key.write(index as u32) };
    0
}

#[unsafe(no_mangle)]
extern "C" fn pthread_key_delete(key: u32) -> i32 {
    let mut keys = KEYS.lock();
    let Some(slot) = keys.get_mut(key as usize) else {
        return libc::EINVAL;
    };
    *slot = None;
    for t in &THREADS {
        t.values[key as usize].store(ptr::null_mut(), Relaxed);
    }
    0
}

// Yielding to another runnable worker can keep both PPU contexts busy
// indefinitely. Align brief sleeps to the same timebase on every thread.
// At 79.8 MHz the ticker wakes about 205 us before the other workers.
// This avoids queuing it behind both generation workers on every wake.
const PERIOD_TICKS: u64 = 1 << 20;
const TICKER_IDLE: u64 = PERIOD_TICKS * 3 / 32;
const WORKER_IDLE: u64 = PERIOD_TICKS * 7 / 64;
const YIELD_US: u64 = 500;

#[cfg(feature = "density")]
#[inline]
pub(crate) fn checkpoint() {
    cooperate(0);
}

#[inline(always)]
fn cooperate(min_us: u64) {
    let phase = syscalls::sys_time_get_timebase() & (PERIOD_TICKS - 1);
    let mut delay = min_us;
    if phase < WORKER_IDLE {
        let end = if current().ticker.load(Relaxed) {
            TICKER_IDLE
        } else {
            WORKER_IDLE
        };
        let remaining = end.saturating_sub(phase) * 1_000_000;
        delay = delay.max(remaining.div_ceil(super::timebase_frequency()));
    }
    if delay != 0 {
        syscalls::sys_timer_usleep(delay);
    }
}

#[unsafe(no_mangle)]
extern "C" fn pthread_getspecific(key: u32) -> *mut c_void {
    // CPU-bound jobs look up thread-local state even when they never yield.
    // Keep this path free of allocation, locks and recursive TLS access.
    cooperate(0);
    current().values[key as usize].load(Relaxed)
}

#[unsafe(no_mangle)]
extern "C" fn pthread_setspecific(key: u32, value: *mut c_void) -> i32 {
    current().values[key as usize].store(value, Relaxed);
    0
}

#[unsafe(no_mangle)]
pub(super) extern "C" fn pthread_self() -> u64 {
    index() as u64 + 1
}

#[unsafe(no_mangle)]
extern "C" fn sched_yield() -> i32 {
    cooperate(YIELD_US);
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_attr_init(attr: *mut usize) -> i32 {
    unsafe { attr.write(STACK_SIZE) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_attr_setstacksize(attr: *mut usize, size: usize) -> i32 {
    unsafe { attr.write(size) };
    0
}

#[unsafe(no_mangle)]
extern "C" fn pthread_attr_destroy(_: *mut usize) -> i32 {
    0
}

#[unsafe(no_mangle)]
extern "C" fn pthread_getattr_np(_: u64, _: *mut usize) -> i32 {
    libc::ENOSYS
}

#[unsafe(no_mangle)]
extern "C" fn pthread_attr_getstack(_: *const usize, _: *mut *mut c_void, _: *mut usize) -> i32 {
    libc::ENOSYS
}

#[unsafe(no_mangle)]
extern "C" fn pthread_attr_getguardsize(_: *const usize, _: *mut usize) -> i32 {
    libc::ENOSYS
}

#[unsafe(no_mangle)]
extern "C" fn pthread_setname_np(_: u64, _: *const c_char) -> i32 {
    libc::ENOSYS
}

struct Entry {
    start: Start,
    arg: *mut c_void,
}

extern "C" fn run_thread(arg: u64) -> ! {
    if register().is_err() {
        syscalls::sys_tty_write("Cannot register PPU worker\n");
        abort();
    }
    let Entry { start, arg } = *unsafe { Box::from_raw(arg as *mut Entry) };
    let value = unsafe { start(arg) };
    unregister();
    unsafe { syscalls::sys_ppu_thread_exit(value as u64) };
    abort()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_create(
    id: *mut u64,
    attr: *const usize,
    start: Start,
    arg: *mut c_void,
) -> i32 {
    let size = if attr.is_null() {
        STACK_SIZE
    } else {
        unsafe { attr.read() }
    };
    let entry = Box::into_raw(Box::new(Entry { start, arg }));
    // moldier stores the compact CellOS descriptor in word 3 of an ELFv1 OPD.
    let descriptor = run_thread as *const () as u64 + 2 * size_of::<u64>() as u64;
    let result = unsafe {
        syscalls::sys_ppu_thread_create(
            id,
            descriptor,
            entry as u64,
            PRIORITY,
            size,
            raw::SYS_PPU_THREAD_CREATE_JOINABLE,
            c"Pumpkin".as_ptr().cast(),
        )
    };
    if result != CELL_OK {
        unsafe { drop(Box::from_raw(entry)) };
        return libc::EAGAIN;
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pthread_join(id: u64, value: *mut u64) -> i32 {
    let mut result = 0;
    if unsafe { raw::sys_ppu_thread_join(id, &mut result) } != CELL_OK {
        return libc::ESRCH;
    }
    if !value.is_null() {
        unsafe { value.write(result) };
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn pthread_detach(id: u64) -> i32 {
    if unsafe { raw::sys_ppu_thread_detach(id) } != CELL_OK {
        return libc::ESRCH;
    }
    0
}

// A std mutex would call straight back into futex. Only hold this lock while
// publishing/removing a waiter or posting a notification, never while parked.
static WAITERS: Mutex<[usize; MAX_THREADS]> = Mutex::new([0; MAX_THREADS]);

pub(super) unsafe fn futex(
    key: *const u32,
    op: i32,
    value: u32,
    timeout: *const libc::timespec,
) -> i32 {
    let mut waiters = WAITERS.lock();
    if op == libc::FUTEX_WAKE {
        let mut count = 0;
        for (i, address) in waiters.iter_mut().enumerate() {
            if count == value {
                break;
            }
            if *address == key as usize {
                let sem = THREADS[i].semaphore.load(Relaxed);
                if unsafe { raw::sys_semaphore_post(sem, 1) } == CELL_OK {
                    *address = 0;
                    count += 1;
                }
            }
        }
        return count as i32;
    }
    if !matches!(op, libc::FUTEX_WAIT | libc::FUTEX_WAIT_BITSET) {
        return fail(libc::ENOSYS);
    }
    if unsafe { &*key.cast::<AtomicU32>() }.load(Relaxed) != value {
        return fail(libc::EAGAIN);
    }
    let micros = if let Some(ts) = unsafe { timeout.as_ref() } {
        let mut delay = duration(ts);
        if op == libc::FUTEX_WAIT_BITSET {
            delay = delay.saturating_sub(monotonic());
        }
        if delay.is_zero() {
            return fail(libc::ETIMEDOUT);
        }
        delay.as_nanos().div_ceil(1000) as u64
    } else {
        0
    };
    let i = index();
    let sem = THREADS[i].semaphore.load(Relaxed);
    waiters[i] = key as usize;
    drop(waiters);
    let status = unsafe { raw::sys_semaphore_wait(sem, micros) };
    let mut waiters = WAITERS.lock();
    if waiters[i] == 0 {
        if status != CELL_OK {
            // A wake raced the timeout. Drain its permit before reusing the slot.
            unsafe { raw::sys_semaphore_trywait(sem) };
        }
        return 0;
    }
    waiters[i] = 0;
    fail(if status == CELL_ETIMEDOUT {
        libc::ETIMEDOUT
    } else {
        libc::EINTR
    })
}
