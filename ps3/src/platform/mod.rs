//! Unix ABI used by std, Tokio and their dependencies on the PPU.
//!
//! All pointer-bearing exports below are private to the statically linked
//! executable. Their callers supply the same buffers and lengths as libc.
//! CellOS never receives a Linux structure without a layout conversion.

mod files;
mod network;
mod threads;

use ps3::sys::syscalls::{self, raw};
use std::{
    alloc::{Layout, alloc, dealloc},
    ffi::{CStr, c_char, c_int, c_void},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

#[cfg(not(any(feature = "spe", feature = "density")))]
pub const ROOT: &str = "/dev_hdd0/data/PUMPKIN01";
#[cfg(all(feature = "spe", not(feature = "density")))]
pub const ROOT: &str = "/dev_hdd0/data/PUMPKNSPE";
#[cfg(all(feature = "density", not(feature = "terrain")))]
pub const ROOT: &str = "/dev_hdd0/data/PUMPKNDEN";
#[cfg(feature = "terrain")]
pub const ROOT: &str = "/dev_hdd0/data/PUMPKN114";

pub(crate) use files::recover_save;
#[cfg(feature = "density")]
pub(crate) use threads::checkpoint;
pub(crate) use threads::{mark_ticker, register as init_thread};

fn fail(code: c_int) -> c_int {
    threads::set_errno(code);
    -1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn exit(status: i32) -> ! {
    syscalls::sys_process_exit(status)
}

#[unsafe(no_mangle)]
extern "C" fn abort() -> ! {
    syscalls::sys_tty_write("Pumpkin aborted\n");
    syscalls::sys_process_exit(1)
}

#[unsafe(no_mangle)]
extern "C" fn getpid() -> i32 {
    unsafe { raw::sys_process_getpid() as i32 }
}

#[unsafe(no_mangle)]
extern "C" fn sysconf(name: c_int) -> i64 {
    match name {
        libc::_SC_PAGESIZE => 4096,
        libc::_SC_THREAD_STACK_MIN => libc::PTHREAD_STACK_MIN as i64,
        libc::_SC_NPROCESSORS_CONF | libc::_SC_NPROCESSORS_ONLN => 1,
        _ => fail(libc::EINVAL) as i64,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sched_getaffinity(_: i32, len: usize, mask: *mut usize) -> c_int {
    if len < size_of::<usize>() {
        return fail(libc::EINVAL);
    }
    unsafe {
        mask.cast::<u8>().write_bytes(0, len);
        mask.write(1);
    }
    0
}

fn timebase_frequency() -> u64 {
    static HZ: AtomicU64 = AtomicU64::new(0);
    let mut hz = HZ.load(Ordering::Relaxed);
    if hz == 0 {
        hz = unsafe { raw::sys_time_get_timebase_frequency() };
        HZ.store(hz, Ordering::Relaxed);
    }
    hz
}

fn monotonic() -> Duration {
    let hz = timebase_frequency();
    let ticks = syscalls::sys_time_get_timebase();
    Duration::new(ticks / hz, ((ticks % hz) * 1_000_000_000 / hz) as u32)
}

fn duration(ts: &libc::timespec) -> Duration {
    Duration::new(ts.tv_sec.max(0) as u64, ts.tv_nsec as u32)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn clock_gettime(clock: i32, out: *mut libc::timespec) -> i32 {
    if clock == libc::CLOCK_REALTIME {
        let (mut sec, mut ns) = (0, 0);
        if unsafe { raw::sys_time_get_current_time(&mut sec, &mut ns) } != 0 {
            return fail(libc::EIO);
        }
        unsafe {
            out.write(libc::timespec {
                tv_sec: sec,
                tv_nsec: ns,
            })
        };
    } else {
        let t = monotonic();
        unsafe {
            out.write(libc::timespec {
                tv_sec: t.as_secs() as i64,
                tv_nsec: t.subsec_nanos().into(),
            })
        };
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn clock_nanosleep(
    _: i32,
    flags: i32,
    req: *const libc::timespec,
    _: *mut libc::timespec,
) -> i32 {
    if flags != 0 {
        return libc::ENOTSUP;
    }
    let delay = duration(unsafe { &*req });
    syscalls::sys_timer_usleep(delay.as_nanos().div_ceil(1000) as u64);
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn getrandom(buf: *mut c_void, len: usize, _: u32) -> isize {
    // Package 2 is the user-mode CellOS random byte service.
    let n = len.min(syscalls::SYS_SS_RANDOM_NUMBER_MAX_SIZE);
    if unsafe { syscalls::sys_ss_random_number_generator(2, buf, n as u64) } == 0 {
        n as isize
    } else {
        fail(libc::EIO) as isize
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn syscall(number: i64, mut args: ...) -> i64 {
    match number {
        libc::SYS_gettid => threads::pthread_self() as i64,
        libc::SYS_getrandom => unsafe {
            getrandom(args.next_arg(), args.next_arg(), args.next_arg()) as i64
        },
        libc::SYS_futex => unsafe {
            let key = args.next_arg::<*const u32>();
            let op = args.next_arg::<i32>() & libc::FUTEX_CMD_MASK;
            let val = args.next_arg::<u32>();
            let timeout = if op == libc::FUTEX_WAKE {
                ptr::null()
            } else {
                args.next_arg()
            };
            threads::futex(key, op, val, timeout) as i64
        },
        _ => fail(libc::ENOSYS) as i64,
    }
}

// Rust's System allocator is also used explicitly by some dependencies.
// Store its layout before the aligned payload so free can return it to Talc.
#[unsafe(no_mangle)]
unsafe extern "C" fn posix_memalign(out: *mut *mut c_void, align: usize, len: usize) -> i32 {
    if !align.is_power_of_two() || align < align_of::<usize>() {
        return libc::EINVAL;
    }
    let prefix = align.max(size_of::<Layout>());
    let Ok(layout) = Layout::from_size_align(prefix.saturating_add(len.max(1)), align) else {
        return libc::ENOMEM;
    };
    let block = unsafe { alloc(layout) };
    if block.is_null() {
        return libc::ENOMEM;
    }
    unsafe {
        let payload = block.add(prefix);
        payload.cast::<Layout>().sub(1).write(layout);
        out.write(payload.cast());
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn malloc(len: usize) -> *mut c_void {
    let mut ptr = ptr::null_mut();
    if unsafe { posix_memalign(&mut ptr, align_of::<u128>(), len) } != 0 {
        fail(libc::ENOMEM);
    }
    ptr
}

#[unsafe(no_mangle)]
unsafe extern "C" fn free(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe {
            let layout = ptr.cast::<Layout>().sub(1).read();
            let prefix = layout.align().max(size_of::<Layout>());
            dealloc(ptr.cast::<u8>().sub(prefix), layout);
        }
    }
}

macro_rules! math {
    ($($f:ident($($x:ident),+): $t:ty),+ $(,)?) => {$(
        #[unsafe(no_mangle)]
        extern "C" fn $f($($x:$t),+) -> $t {
            libm::$f($($x),+)
        }
    )+};
}

math!(
    acos(x): f64, asin(x): f64, asinf(x): f32, atan2(y,x): f64, atan2f(y,x): f32,
    cos(x): f64, cosf(x): f32, exp2(x): f64, exp2f(x): f32,
    hypot(x,y): f64, hypotf(x,y): f32, log(x): f64, logf(x): f32,
    pow(x,y): f64, sin(x): f64, sinf(x): f32,
);

#[unsafe(no_mangle)]
static mut environ: *const *const c_char = ptr::null();

#[unsafe(no_mangle)]
extern "C" fn getenv(_: *const c_char) -> *const c_char {
    ptr::null()
}

#[unsafe(no_mangle)]
extern "C" fn isatty(_: i32) -> i32 {
    0
}

#[unsafe(no_mangle)]
extern "C" fn gnu_get_libc_version() -> *const c_char {
    c"0.0".as_ptr()
}

#[unsafe(no_mangle)]
extern "C" fn dlopen(_: *const c_char, _: i32) -> *mut c_void {
    ptr::null_mut()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dlsym(_: *mut c_void, name: *const c_char) -> *mut c_void {
    if unsafe { CStr::from_ptr(name) } == c"getrandom" {
        return getrandom as *mut c_void;
    }
    ptr::null_mut()
}

#[unsafe(no_mangle)]
extern "C" fn dlerror() -> *const c_char {
    c"No dynamic libraries on PS3".as_ptr()
}

#[unsafe(no_mangle)]
extern "C" fn getauxval(_: usize) -> usize {
    fail(libc::ENOENT);
    0
}

#[unsafe(no_mangle)]
extern "C" fn getaddrinfo(
    _: *const c_char,
    _: *const c_char,
    _: *const libc::addrinfo,
    _: *mut *mut libc::addrinfo,
) -> i32 {
    libc::EAI_NONAME
}

#[unsafe(no_mangle)]
extern "C" fn gai_strerror(_: i32) -> *const c_char {
    c"DNS unavailable on PS3".as_ptr()
}

#[unsafe(no_mangle)]
extern "C" fn freeaddrinfo(_: *mut libc::addrinfo) {}

#[unsafe(no_mangle)]
extern "C" fn localtime_r(_: *const i64, _: *mut libc::tm) -> *mut libc::tm {
    ptr::null_mut()
}

#[unsafe(no_mangle)]
extern "C" fn umask(_: u32) -> u32 {
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn __xpg_strerror_r(err: i32, buf: *mut u8, len: usize) -> i32 {
    let what = match err {
        libc::ENOENT => c"No such file or directory",
        libc::EINVAL => c"Invalid argument",
        libc::EACCES => c"Access denied",
        libc::EEXIST => c"Already exists",
        libc::EADDRINUSE => c"Address in use",
        libc::EIO => c"I/O error",
        libc::ENOMEM => c"Out of memory",
        libc::ENOSYS => c"Unsupported on PS3",
        _ => c"CellOS error",
    }
    .to_bytes_with_nul();
    if len < what.len() {
        return libc::ERANGE;
    }
    unsafe { buf.copy_from_nonoverlapping(what.as_ptr(), what.len()) };
    0
}

// No OS unwinder is present in a panic=abort process.
#[unsafe(no_mangle)]
extern "C" fn _Unwind_Backtrace(
    _: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32,
    _: *mut c_void,
) -> i32 {
    const END_OF_STACK: i32 = 5;
    END_OF_STACK
}

#[unsafe(no_mangle)]
extern "C" fn _Unwind_FindEnclosingFunction(_: *mut c_void) -> *mut c_void {
    ptr::null_mut()
}

#[unsafe(no_mangle)]
extern "C" fn mmap64(_: *mut c_void, _: usize, _: i32, _: i32, _: i32, _: i64) -> *mut c_void {
    fail(libc::ENOSYS);
    libc::MAP_FAILED
}

#[unsafe(no_mangle)]
unsafe extern "C" fn openat(_: i32, _: *const c_char, _: i32, _: ...) -> i32 {
    fail(libc::ENOSYS)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn openat64(_: i32, _: *const c_char, _: i32, _: ...) -> i32 {
    fail(libc::ENOSYS)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn prctl(_: i32, _: ...) -> i32 {
    fail(libc::ENOSYS)
}

macro_rules! unavailable {
    ($($name:ident($($ty:ty),*) -> $result:ty),+ $(,)?) => {$(
        #[unsafe(no_mangle)]
        extern "C" fn $name($(_: $ty),*) -> $result { fail(libc::ENOSYS) as $result }
    )+};
}

unavailable!(
    __res_init() -> i32,
    chdir(*const c_char) -> i32,
    chown(*const c_char, u32, u32) -> i32,
    chroot(*const c_char) -> i32,
    dlclose(*mut c_void) -> i32,
    fchmodat(i32, *const c_char, u32, i32) -> i32,
    flock(i32, i32) -> i32,
    fstatat64(i32, *const c_char, *mut libc::stat64, i32) -> i32,
    gethostname(*mut c_char, usize) -> i32,
    inotify_add_watch(i32, *const c_char, u32) -> i32,
    inotify_init1(i32) -> i32,
    inotify_rm_watch(i32, i32) -> i32,
    kill(i32, i32) -> i32,
    lchown(*const c_char, u32, u32) -> i32,
    linkat(i32, *const c_char, i32, *const c_char, i32) -> i32,
    mkdirat(i32, *const c_char, u32) -> i32,
    mkfifo(*const c_char, u32) -> i32,
    mprotect(*mut c_void, usize, i32) -> i32,
    munmap(*mut c_void, usize) -> i32,
    pause() -> i32,
    readlink(*const c_char, *mut c_char, usize) -> isize,
    readlinkat(i32, *const c_char, *mut c_char, usize) -> isize,
    renameat(i32, *const c_char, i32, *const c_char) -> i32,
    select(i32, *mut libc::fd_set, *mut libc::fd_set, *mut libc::fd_set, *mut libc::timeval) -> i32,
    sendfile64(i32, i32, *mut i64, usize) -> isize,
    setenv(*const c_char, *const c_char, i32) -> i32,
    sigaction(i32, *const libc::sigaction, *mut libc::sigaction) -> i32,
    sigaltstack(*const libc::stack_t, *mut libc::stack_t) -> i32,
    sigemptyset(*mut libc::sigset_t) -> i32,
    socketpair(i32, i32, i32, *mut i32) -> i32,
    splice(i32, *mut i64, i32, *mut i64, usize, u32) -> isize,
    symlink(*const c_char, *const c_char) -> i32,
    sysinfo(*mut libc::sysinfo) -> i32,
    tcgetattr(i32, *mut libc::termios) -> i32,
    tcsetattr(i32, i32, *const libc::termios) -> i32,
    uname(*mut libc::utsname) -> i32,
    unlinkat(i32, *const c_char, i32) -> i32,
    unsetenv(*const c_char) -> i32,
    utimensat(i32, *const c_char, *const libc::timespec, i32) -> i32,
    _Unwind_GetCFA(*mut c_void) -> usize,
    _Unwind_GetDataRelBase(*mut c_void) -> usize,
    _Unwind_GetIP(*mut c_void) -> usize,
    _Unwind_GetTextRelBase(*mut c_void) -> usize,
);
