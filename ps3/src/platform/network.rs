//! The PS3 has BSD sockets and poll. Mio uses one epoll selector and an
//! eventfd waker for the server's Tokio runtime.

use super::{fail, monotonic};
use ps3::sys::syscalls::{net::*, sys_timer_usleep};
use std::{
    ffi::c_void,
    ptr,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

// LV2 files occupy 3..255. Socket IDs are in a separate kernel namespace.
const SELECTOR: i32 = 256;
const WAKER: i32 = SELECTOR + u32::BITS as i32;
const SOCKET_BASE: i32 = WAKER + 1;
const MAX_EVENTS: usize = 64;
const POLL_SLICE_MS: i32 = 2;

pub(super) fn is_network(fd: i32) -> bool {
    fd >= SELECTOR
}

fn errno(code: i32) -> i32 {
    match code {
        SYS_NET_EAGAIN => libc::EAGAIN,
        SYS_NET_EINPROGRESS => libc::EINPROGRESS,
        SYS_NET_EALREADY => libc::EALREADY,
        SYS_NET_ENOTSOCK => libc::ENOTSOCK,
        SYS_NET_EMSGSIZE => libc::EMSGSIZE,
        SYS_NET_ENOPROTOOPT => libc::ENOPROTOOPT,
        SYS_NET_EOPNOTSUPP => libc::EOPNOTSUPP,
        SYS_NET_EAFNOSUPPORT => libc::EAFNOSUPPORT,
        SYS_NET_EADDRINUSE => libc::EADDRINUSE,
        SYS_NET_EADDRNOTAVAIL => libc::EADDRNOTAVAIL,
        SYS_NET_ENETDOWN => libc::ENETDOWN,
        SYS_NET_ENETUNREACH => libc::ENETUNREACH,
        SYS_NET_ECONNABORTED => libc::ECONNABORTED,
        SYS_NET_ECONNRESET => libc::ECONNRESET,
        SYS_NET_EISCONN => libc::EISCONN,
        SYS_NET_ENOTCONN => libc::ENOTCONN,
        SYS_NET_ETIMEDOUT => libc::ETIMEDOUT,
        SYS_NET_ECONNREFUSED => libc::ECONNREFUSED,
        SYS_NET_EHOSTUNREACH => libc::EHOSTUNREACH,
        _ => code,
    }
}

fn check(rc: i32) -> i32 {
    if rc < 0 { fail(errno(-rc)) } else { rc }
}

fn nonblocking(socket: i32, enable: bool) -> i32 {
    let value = i32::from(enable);
    check(unsafe {
        sys_net_bnet_setsockopt(socket, SOL_SOCKET, SO_NBIO, ptr::from_ref(&value).cast(), 4)
    })
}

fn wrap(socket: i32, flags: i32) -> i32 {
    if socket < 0 {
        return check(socket);
    }
    if flags & libc::SOCK_NONBLOCK != 0 && nonblocking(socket, true) < 0 {
        unsafe { sys_net_bnet_close(socket) };
        return -1;
    }
    SOCKET_BASE + socket
}

#[unsafe(no_mangle)]
extern "C" fn socket(domain: i32, kind: i32, protocol: i32) -> i32 {
    if domain != libc::AF_INET {
        return fail(libc::EAFNOSUPPORT);
    }
    let ty = kind & !(libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC);
    wrap(unsafe { sys_net_bnet_socket(AF_INET, ty, protocol) }, kind)
}

pub(super) fn close(fd: i32) -> i32 {
    let mut entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    entries.retain(|entry| entry.fd != fd);
    match fd {
        SELECTOR..WAKER => {
            let bit = 1 << (fd - SELECTOR);
            if SELECTORS.fetch_and(!bit, Ordering::AcqRel) == bit {
                entries.clear();
            }
        }
        WAKER => WAKE.store(false, Ordering::Release),
        _ => {
            drop(entries);
            return check(unsafe { sys_net_bnet_close(fd - SOCKET_BASE) });
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fcntl(fd: i32, cmd: i32, mut args: ...) -> i32 {
    match cmd {
        libc::F_DUPFD_CLOEXEC if (SELECTOR..WAKER).contains(&fd) => {
            new_selector_handle(unsafe { args.next_arg::<i32>() })
        }
        libc::F_GETFD => libc::FD_CLOEXEC,
        libc::F_SETFD => 0,
        libc::F_GETFL => {
            if fd >= SOCKET_BASE {
                libc::O_NONBLOCK
            } else {
                0
            }
        }
        libc::F_SETFL if fd >= SOCKET_BASE => nonblocking(
            fd - SOCKET_BASE,
            unsafe { args.next_arg::<i32>() } & libc::O_NONBLOCK != 0,
        ),
        _ => fail(libc::ENOSYS),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ioctl(fd: i32, req: usize, mut args: ...) -> i32 {
    if req == libc::FIONBIO as usize && fd >= SOCKET_BASE {
        return nonblocking(
            fd - SOCKET_BASE,
            unsafe { *args.next_arg::<*const i32>() } != 0,
        );
    }
    fail(libc::ENOTTY)
}

type AddressOperation = unsafe fn(i32, *const c_void, u32) -> i32;
type NameOperation = unsafe fn(i32, *mut c_void, *mut u32) -> i32;

unsafe fn address(fd: i32, addr: *const libc::sockaddr_in, len: u32, op: AddressOperation) -> i32 {
    if len < size_of::<libc::sockaddr_in>() as u32
        || unsafe { (*addr).sin_family } != libc::AF_INET as u16
    {
        return fail(libc::EAFNOSUPPORT);
    }
    let addr = unsafe { &*addr };
    let cell = SockAddrIn {
        sin_len: size_of::<SockAddrIn>() as u8,
        sin_family: AF_INET as u8,
        sin_port: addr.sin_port,
        sin_addr: addr.sin_addr.s_addr,
        sin_zero: [0; 8],
    };
    check(unsafe {
        op(
            fd - SOCKET_BASE,
            ptr::from_ref(&cell).cast(),
            cell.sin_len.into(),
        )
    })
}

unsafe fn name(fd: i32, addr: *mut libc::sockaddr_in, len: *mut u32, op: NameOperation) -> i32 {
    let mut cell = SockAddrIn::default();
    let mut size = size_of::<SockAddrIn>() as u32;
    let rc = unsafe { op(fd - SOCKET_BASE, ptr::from_mut(&mut cell).cast(), &mut size) };
    if rc >= 0 && !addr.is_null() && !len.is_null() {
        let inet = libc::sockaddr_in {
            sin_family: libc::AF_INET as u16,
            sin_port: cell.sin_port,
            sin_addr: libc::in_addr {
                s_addr: cell.sin_addr,
            },
            sin_zero: [0; 8],
        };
        unsafe {
            let n = (*len as usize).min(size_of_val(&inet));
            addr.cast::<u8>()
                .copy_from_nonoverlapping(ptr::from_ref(&inet).cast(), n);
            *len = size_of_val(&inet) as u32;
        }
    }
    rc
}

#[unsafe(no_mangle)]
unsafe extern "C" fn bind(fd: i32, addr: *const libc::sockaddr_in, len: u32) -> i32 {
    unsafe { address(fd, addr, len, sys_net_bnet_bind) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn connect(fd: i32, addr: *const libc::sockaddr_in, len: u32) -> i32 {
    unsafe { address(fd, addr, len, sys_net_bnet_connect) }
}

#[unsafe(no_mangle)]
extern "C" fn listen(fd: i32, backlog: i32) -> i32 {
    check(unsafe { sys_net_bnet_listen(fd - SOCKET_BASE, backlog) })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn accept4(
    fd: i32,
    addr: *mut libc::sockaddr_in,
    len: *mut u32,
    flags: i32,
) -> i32 {
    let socket = unsafe { name(fd, addr, len, sys_net_bnet_accept) };
    if socket == -SYS_NET_EAGAIN {
        rearm(fd, POLLIN);
    }
    wrap(socket, flags)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn getsockname(fd: i32, addr: *mut libc::sockaddr_in, len: *mut u32) -> i32 {
    check(unsafe { name(fd, addr, len, sys_net_bnet_getsockname) })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn getpeername(fd: i32, addr: *mut libc::sockaddr_in, len: *mut u32) -> i32 {
    check(unsafe { name(fd, addr, len, sys_net_bnet_getpeername) })
}

fn option(level: i32, key: i32) -> Option<(i32, i32)> {
    Some(match (level, key) {
        (libc::SOL_SOCKET, libc::SO_REUSEADDR) => (SOL_SOCKET, SO_REUSEADDR),
        (libc::SOL_SOCKET, libc::SO_KEEPALIVE) => (SOL_SOCKET, SO_KEEPALIVE),
        (libc::SOL_SOCKET, libc::SO_ERROR) => (SOL_SOCKET, SO_ERROR),
        (libc::SOL_SOCKET, libc::SO_LINGER) => (SOL_SOCKET, SO_LINGER),
        (libc::IPPROTO_TCP, libc::TCP_NODELAY) => (IPPROTO_TCP, TCP_NODELAY),
        _ => return None,
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn setsockopt(
    fd: i32,
    level: i32,
    key: i32,
    data: *const c_void,
    len: u32,
) -> i32 {
    let Some((level, key)) = option(level, key) else {
        return fail(libc::ENOPROTOOPT);
    };
    check(unsafe { sys_net_bnet_setsockopt(fd - SOCKET_BASE, level, key, data, len) })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn getsockopt(
    fd: i32,
    level: i32,
    key: i32,
    data: *mut c_void,
    len: *mut u32,
) -> i32 {
    let Some((level, key)) = option(level, key) else {
        return fail(libc::ENOPROTOOPT);
    };
    let rc = check(unsafe { sys_net_bnet_getsockopt(fd - SOCKET_BASE, level, key, data, len) });
    if rc == 0 && key == SO_ERROR && unsafe { *len } >= 4 {
        let err = data.cast::<i32>();
        unsafe { err.write(errno(err.read())) };
    }
    rc
}

#[unsafe(no_mangle)]
extern "C" fn shutdown(fd: i32, how: i32) -> i32 {
    check(unsafe { sys_net_bnet_shutdown(fd - SOCKET_BASE, how) })
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn recv(fd: i32, buf: *mut c_void, len: usize, flags: i32) -> isize {
    if fd == WAKER {
        if len < 8 {
            return fail(libc::EINVAL) as isize;
        }
        if !WAKE.swap(false, Ordering::AcqRel) {
            return fail(libc::EAGAIN) as isize;
        }
        unsafe { buf.cast::<u64>().write_unaligned(1) };
        return 8;
    }
    let flags = if flags & libc::MSG_PEEK != 0 {
        MSG_PEEK
    } else {
        0
    };
    let rc = unsafe {
        sys_net_bnet_recvfrom(
            fd - SOCKET_BASE,
            buf,
            len,
            flags,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if needs_rearm(rc, len) {
        rearm(fd, POLLIN);
    }
    check(rc) as isize
}

#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn send(fd: i32, buf: *const c_void, len: usize, _: i32) -> isize {
    if fd == WAKER {
        if len != 8 {
            return fail(libc::EINVAL) as isize;
        }
        WAKE.store(true, Ordering::Release);
        return 8;
    }
    let rc = unsafe { sys_net_bnet_sendto(fd - SOCKET_BASE, buf, len, 0, ptr::null(), 0) };
    if needs_rearm(rc, len) {
        rearm(fd, POLLOUT);
    }
    check(rc) as isize
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sendto(
    fd: i32,
    buf: *const c_void,
    len: usize,
    flags: i32,
    addr: *const c_void,
    _: u32,
) -> isize {
    if !addr.is_null() {
        return fail(libc::EOPNOTSUPP) as isize;
    }
    unsafe { send(fd, buf, len, flags) }
}

#[derive(Clone, Copy)]
struct Registration {
    fd: i32,
    token: u64,
    interest: i16,
    armed: i16,
}

static ENTRIES: Mutex<Vec<Registration>> = Mutex::new(Vec::new());
static WAKE: AtomicBool = AtomicBool::new(false);
static SELECTORS: AtomicU32 = AtomicU32::new(0);

// Mio duplicates the poll handle for its registry. All handles observe the
// same registrations until the last copy is closed.
fn new_selector_handle(minimum: i32) -> i32 {
    let first = minimum.saturating_sub(SELECTOR).max(0) as u32;
    let allowed = u32::MAX.checked_shl(first).unwrap_or(0);
    let previous = SELECTORS.try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
        let slot = (!used & allowed).trailing_zeros();
        1_u32.checked_shl(slot).map(|bit| used | bit)
    });
    match previous {
        Ok(used) => SELECTOR + (!used & allowed).trailing_zeros() as i32,
        Err(_) => fail(libc::EMFILE),
    }
}

#[unsafe(no_mangle)]
extern "C" fn epoll_create1(_: i32) -> i32 {
    new_selector_handle(SELECTOR)
}

#[unsafe(no_mangle)]
extern "C" fn eventfd(_: u32, _: i32) -> i32 {
    WAKER
}

#[unsafe(no_mangle)]
unsafe extern "C" fn epoll_ctl(_: i32, op: i32, fd: i32, event: *const libc::epoll_event) -> i32 {
    let mut entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    let index = entries.iter().position(|s| s.fd == fd);
    if op == libc::EPOLL_CTL_DEL {
        let Some(index) = index else {
            return fail(libc::ENOENT);
        };
        entries.swap_remove(index);
        return 0;
    }
    let event = unsafe { &*event };
    let interest = event.events as i16 & (POLLIN | POLLOUT);
    let entry = Registration {
        fd,
        token: event.u64,
        interest,
        armed: interest,
    };
    match (op, index) {
        (libc::EPOLL_CTL_MOD, Some(i)) => entries[i] = entry,
        (libc::EPOLL_CTL_MOD, None) => return fail(libc::ENOENT),
        (libc::EPOLL_CTL_ADD, Some(_)) => return fail(libc::EEXIST),
        (libc::EPOLL_CTL_ADD, None) if entries.len() < MAX_EVENTS => entries.push(entry),
        (libc::EPOLL_CTL_ADD, None) => return fail(libc::ENOSPC),
        _ => return fail(libc::EINVAL),
    }
    0
}

// Tokio clears readiness on a short transfer as well as EWOULDBLOCK.
fn needs_rearm(rc: i32, requested: usize) -> bool {
    rc == -SYS_NET_EAGAIN || (rc > 0 && (rc as usize) < requested)
}

fn rearm(fd: i32, direction: i16) {
    let mut entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = entries.iter_mut().find(|entry| entry.fd == fd) {
        entry.armed |= entry.interest & direction;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn epoll_wait(
    _: i32,
    out: *mut libc::epoll_event,
    limit: i32,
    timeout: i32,
) -> i32 {
    let start = monotonic();
    let mut fds = [PollFd::default(); MAX_EVENTS];
    let mut tokens = [0; MAX_EVENTS];
    loop {
        let mut count = 0;
        {
            let entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
            for entry in entries.iter().filter(|e| e.armed != 0) {
                if entry.fd == WAKER {
                    if WAKE.swap(false, Ordering::AcqRel) {
                        unsafe {
                            out.write(libc::epoll_event {
                                events: libc::EPOLLIN as u32,
                                u64: entry.token,
                            })
                        };
                        return 1;
                    }
                    continue;
                }
                fds[count] = PollFd {
                    fd: entry.fd - SOCKET_BASE,
                    events: entry.armed,
                    revents: 0,
                };
                tokens[count] = entry.token;
                count += 1;
            }
        }

        // LV2 poll cannot include a user-space waker. Bound the time until
        // we observe a new task or a newly registered socket.
        let elapsed = monotonic().saturating_sub(start);
        let wait = if timeout < 0 {
            POLL_SLICE_MS
        } else {
            (timeout - elapsed.as_millis() as i32).clamp(0, POLL_SLICE_MS)
        };
        if count == 0 {
            if wait > 0 {
                sys_timer_usleep(wait as u64 * 1000);
            }
        } else {
            let rc = unsafe { sys_net_bnet_poll(fds.as_mut_ptr(), count as i32, wait) };
            if rc < 0 {
                return check(rc);
            }
            if rc > 0 {
                let mut entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
                let mut n = 0;
                for (i, p) in fds[..count].iter().enumerate() {
                    if p.revents == 0 {
                        continue;
                    }
                    let Some(entry) = entries
                        .iter_mut()
                        .find(|e| e.fd == p.fd + SOCKET_BASE && e.token == tokens[i])
                    else {
                        continue;
                    };
                    let mut ready = p.revents & entry.armed;
                    if p.revents & (POLLERR | POLLHUP | POLLNVAL) != 0 {
                        ready |= POLLERR | POLLHUP;
                    }
                    if ready != 0 {
                        entry.armed &= !ready;
                        unsafe {
                            out.add(n).write(libc::epoll_event {
                                events: ready as u32,
                                u64: entry.token,
                            })
                        };
                        n += 1;
                        if n == limit as usize {
                            break;
                        }
                    }
                }
                if n != 0 {
                    return n as i32;
                }
            }
        }
        if timeout >= 0
            && monotonic().saturating_sub(start) >= Duration::from_millis(timeout as u64)
        {
            return 0;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn poll(fds: *mut libc::pollfd, count: usize, timeout: i32) -> i32 {
    if count > MAX_EVENTS {
        return fail(libc::EINVAL);
    }
    if count == 0 {
        return 0;
    }
    let fds = unsafe { std::slice::from_raw_parts_mut(fds, count) };
    let mut cell = [PollFd::default(); MAX_EVENTS];
    for (fd, p) in fds.iter().zip(cell.iter_mut()) {
        p.fd = fd.fd - SOCKET_BASE;
        p.events = fd.events;
    }
    let rc = unsafe { sys_net_bnet_poll(cell.as_mut_ptr(), count as i32, timeout) };
    for (fd, p) in fds.iter_mut().zip(cell) {
        fd.revents = p.revents;
    }
    check(rc)
}
