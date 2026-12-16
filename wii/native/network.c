// Map the IPv4 TCP sockets and readiness API used by Tokio/mio onto Wii IOS.
// All protocol parsing and packet handling stay in Pumpkin.
#include <gccore.h>
#include <ogc/lwp_watchdog.h>
#include <network.h>
#include <poll.h>
#include <fcntl.h>
#include <errno.h>
#include <unistd.h>
#include <string.h>
#include <stdint.h>
#include <tuxedo/sync.h>

enum { SOCKET_BASE = 256, SOCKET_COUNT = 32, WAKE_FD = 300, POLLER_FD = 301, REGISTRY_FD = 302 };
enum { READABLE = 1, WRITABLE = 4, ERROR_READY = 8, HANGUP = 16 };
struct event { uint32_t flags; uint64_t token; };
struct registration {
    struct event event;
    uint32_t delivered;
    struct sockaddr_in peer;
    bool active;
};
static struct registration sockets[SOCKET_COUNT];
static struct event wake_event;
static KMutex lock;
static KCondVar wake;
static uint64_t wake_count;
extern void wii_console(const void *, size_t);

static bool is_socket(int fd) {
    return fd >= SOCKET_BASE && fd < SOCKET_BASE + SOCKET_COUNT;
}

static int result(int rc) {
    if (rc >= 0) return rc;
    switch (-rc) {
        case EINPROGRESS: errno = 115; break;
        case EADDRINUSE: errno = 98; break;
        case ECONNABORTED: errno = 103; break;
        case ETIMEDOUT: errno = 110; break;
        default: errno = -rc;
    }
    return -1;
}

static int register_socket(int s, const struct sockaddr_in *peer) {
    if (s < 0) return result(s);
    if (s >= SOCKET_COUNT) {
        net_close(s);
        errno = EMFILE;
        return -1;
    }
    int enabled = 1;
    int rc = net_ioctl(s, FIONBIO, &enabled);
    if (rc < 0) {
        net_close(s);
        return result(rc);
    }
    KMutexLock(&lock);
    sockets[s] = (struct registration){0};
    if (peer) sockets[s].peer = *peer;
    KMutexUnlock(&lock);
    return s + SOCKET_BASE;
}

int abi_socket(int domain, int type, int protocol) {
    if (domain != AF_INET || (type & 15) != SOCK_STREAM) {
        errno = 97; // EAFNOSUPPORT
        return -1;
    }
    return register_socket(net_socket(AF_INET, SOCK_STREAM, protocol), NULL);
}

static int export_address(const struct sockaddr_in *src, void *dest, unsigned *length) {
    if (!dest) return 0;
    if (!length || *length < sizeof(*src)) { errno = EINVAL; return -1; }
    struct sockaddr_in addr = *src;
    // Linux uses a big-endian 16-bit family where BSD uses length and family.
    addr.sin_len = 0;
    addr.sin_family = AF_INET;
    memcpy(dest, &addr, sizeof(addr));
    *length = sizeof(addr);
    return 0;
}

int abi_bind(int fd, const void *addr, unsigned length) {
    if (!is_socket(fd) || length < sizeof(struct sockaddr_in)) { errno = EINVAL; return -1; }
    struct sockaddr_in local;
    memcpy(&local, addr, sizeof(local));
    local.sin_len = sizeof(local);
    return result(net_bind(fd - SOCKET_BASE, (struct sockaddr *)&local, sizeof(local)));
}

int abi_listen(int fd, int backlog) {
    return result(net_listen(fd - SOCKET_BASE, backlog > 8 ? 8 : backlog));
}

static int io_result(int fd, int rc, unsigned interest, size_t requested) {
    // Tokio also clears readiness on a short read/write. A second packet
    // may arrive later without another recv() returning EAGAIN in between.
    if (rc == -EAGAIN || (rc > 0 && (size_t)rc < requested)) {
        KMutexLock(&lock);
        sockets[fd - SOCKET_BASE].delivered &= ~interest;
        KMutexUnlock(&lock);
    }
    return result(rc);
}

int abi_accept4(int fd, void *addr, unsigned *length, int flags) {
    (void)flags;
    struct sockaddr_in peer = {0};
    socklen_t len = sizeof(peer);
    int s = net_accept(fd - SOCKET_BASE, (struct sockaddr *)&peer, &len);
    if (s < 0) return io_result(fd, s, READABLE, 0);
    if (export_address(&peer, addr, length)) { net_close(s); return -1; }
    return register_socket(s, &peer);
}

int abi_getsockname(int fd, void *addr, unsigned *length) {
    struct sockaddr_in local = {0};
    socklen_t len = sizeof(local);
    int rc = net_getsockname(fd - SOCKET_BASE, (struct sockaddr *)&local, &len);
    if (rc < 0) return result(rc);
    return export_address(&local, addr, length);
}

int abi_getpeername(int fd, void *addr, unsigned *length) {
    if (!is_socket(fd)) { errno = EBADF; return -1; }
    return export_address(&sockets[fd - SOCKET_BASE].peer, addr, length);
}

int abi_setsockopt(int fd, int level, int key, const void *val, unsigned len) {
    if (level == 1 && key == 2) { level = SOL_SOCKET; key = SO_REUSEADDR; }
    else if (level != IPPROTO_TCP || key != 1) { errno = 92; return -1; }
    return result(net_setsockopt(fd - SOCKET_BASE, level, key, val, len));
}

int abi_getsockopt(int fd, int level, int key, void *val, unsigned *len) {
    if (level == 1 && key == 4) { level = SOL_SOCKET; key = SO_ERROR; }
    else { errno = 92; return -1; }
    return result(net_getsockopt(fd - SOCKET_BASE, level, key, val, len));
}

int abi_shutdown(int fd, int how) {
    return result(net_shutdown(fd - SOCKET_BASE, how));
}

int abi_recv(int fd, void *buf, size_t len, int flags) {
    if (!is_socket(fd)) { errno = EBADF; return -1; }
    int rc = net_recv(fd - SOCKET_BASE, buf, len > 16384 ? 16384 : len, flags & MSG_PEEK);
    return io_result(fd, rc, READABLE, len);
}

int abi_send(int fd, const void *buf, size_t len, int flags) {
    (void)flags;
    if (!is_socket(fd)) { errno = EBADF; return -1; }
    int rc = net_send(fd - SOCKET_BASE, buf, len > 16384 ? 16384 : len, 0);
    return io_result(fd, rc, WRITABLE, len);
}

int abi_close(int fd) {
    if (fd == WAKE_FD || fd == POLLER_FD || fd == REGISTRY_FD) return 0;
    if (!is_socket(fd)) return close(fd);
    KMutexLock(&lock);
    sockets[fd - SOCKET_BASE].active = false;
    KMutexUnlock(&lock);
    return result(net_close(fd - SOCKET_BASE));
}

int abi_fcntl(int fd, int cmd, int arg) {
    // mio clones the Poll registry with F_DUPFD_CLOEXEC.
    if (fd == POLLER_FD && (cmd == 1030 || cmd == 0)) return REGISTRY_FD;
    if (is_socket(fd) || fd == WAKE_FD || fd == POLLER_FD || fd == REGISTRY_FD) {
        if (cmd == 1) return 1;
        if (cmd == 3) return 2048;
        if (cmd == 2 || (cmd == 4 && (arg & 2048))) return 0;
        errno = EINVAL;
        return -1;
    }
    return fcntl(fd, cmd, arg);
}

int abi_read(int fd, void *buf, size_t len) {
    if (is_socket(fd)) return abi_recv(fd, buf, len, 0);
    if (fd != WAKE_FD) return read(fd, buf, len);
    if (len < 8) { errno = EINVAL; return -1; }
    KMutexLock(&lock);
    uint64_t count = wake_count;
    wake_count = 0;
    KMutexUnlock(&lock);
    if (!count) { errno = EAGAIN; return -1; }
    memcpy(buf, &count, sizeof(count));
    return 8;
}

int abi_write(int fd, const void *buf, size_t len) {
    if (fd == STDOUT_FILENO || fd == STDERR_FILENO) {
        wii_console(buf, len);
        return len;
    }
    if (is_socket(fd)) return abi_send(fd, buf, len, 0);
    if (fd != WAKE_FD) return write(fd, buf, len);
    if (len != 8) { errno = EINVAL; return -1; }
    uint64_t increment;
    memcpy(&increment, buf, sizeof(increment));
    KMutexLock(&lock);
    wake_count += increment;
    KCondVarSignal(&wake);
    KMutexUnlock(&lock);
    return 8;
}

struct vector { void *ptr; size_t len; };
int abi_writev(int fd, const struct vector *items, int count) {
    for (int i = 0; i < count; i++)
        if (items[i].len) return abi_write(fd, items[i].ptr, items[i].len);
    return 0;
}

// This port creates one Tokio runtime and one mio waker.
int abi_eventfd(unsigned initial, int flags) {
    (void)flags;
    wake_count = initial;
    return WAKE_FD;
}

int abi_epoll_create1(int flags) {
    (void)flags;
    return POLLER_FD;
}

int abi_epoll_ctl(int ep, int op, int fd, const struct event *event) {
    if ((ep != POLLER_FD && ep != REGISTRY_FD) || (!is_socket(fd) && fd != WAKE_FD)) {
        errno = EBADF;
        return -1;
    }
    KMutexLock(&lock);
    if (fd == WAKE_FD) {
        if (event) wake_event = *event;
    } else {
        struct registration *r = &sockets[fd - SOCKET_BASE];
        r->active = op != 2;
        if (r->active) r->event = *event;
        r->delivered = 0;
    }
    KCondVarSignal(&wake);
    KMutexUnlock(&lock);
    return 0;
}

int abi_epoll_wait(int ep, struct event *events, int capacity, int timeout) {
    if (ep != POLLER_FD || capacity < 1) { errno = EINVAL; return -1; }
    const uint64_t start = gettime();
    while (true) {
        struct pollsd pollset[SOCKET_COUNT];
        int total = 0, n = 0;
        KMutexLock(&lock);
        if (wake_count) {
            events[total++] = wake_event;
            wake_count = 0;
        }
        for (int i = 0; i < SOCKET_COUNT; ++i) {
            struct registration *r = &sockets[i];
            if (!r->active) continue;
            uint32_t mask = r->event.flags & ~r->delivered;
            uint32_t interest = ((mask & READABLE) ? POLLIN : 0) |
                                ((mask & WRITABLE) ? POLLOUT : 0);
            if (interest) pollset[n++] = (struct pollsd){i, interest, 0};
        }
        KMutexUnlock(&lock);
        if (n && net_poll(pollset, n, 0) > 0) {
            KMutexLock(&lock);
            for (int i = 0; i < n && total < capacity; i++) {
                struct registration *r = &sockets[pollset[i].socket];
                if (!r->active) continue;
                uint32_t ready = pollset[i].revents;
                uint32_t flags = ((ready & POLLIN) ? READABLE : 0) |
                                 ((ready & POLLOUT) ? WRITABLE : 0) |
                                 ((ready & (POLLERR | POLLNVAL)) ? ERROR_READY : 0) |
                                 ((ready & POLLHUP) ? HANGUP : 0);
                if (flags) {
                    events[total++] = (struct event){flags, r->event.token};
                    r->delivered |= flags;
                }
            }
            KMutexUnlock(&lock);
        }
        if (total || !timeout) return total;
        uint64_t elapsed = ticks_to_millisecs(gettime() - start);
        if (timeout > 0 && elapsed >= (unsigned)timeout) return 0;
        uint32_t slice = 4;
        if (timeout > 0 && timeout - elapsed < slice) slice = timeout - elapsed;
        KMutexLock(&lock);
        if (!wake_count) KCondVarWaitMs(&wake, &lock, slice);
        KMutexUnlock(&lock);
    }
}
