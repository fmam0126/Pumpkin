// Rust std uses the 32-bit PowerPC Linux ABI. Calls with incompatible layouts
// are renamed in the Rust archive only; the C runtime keeps its own ABI.
#include <gccore.h>
#include <ogc/lwp_watchdog.h>
#include <tuxedo/sync.h>
#include <errno.h>
#include <malloc.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

int * __errno_location(void) { return &errno; }

int posix_memalign(void **out, size_t alignment, size_t size) {
    void *ptr = memalign(alignment, size);
    if (!ptr) return ENOMEM;
    *out = ptr;
    return 0;
}

// The Broadway has no 64-bit reservation instruction. A single CPU executes
// both user threads and interrupts, so masking interrupts covers the full RMW.
uint64_t __atomic_load_8(const volatile void *ptr, int order) {
    (void)order;
    u32 state = IRQ_Disable();
    uint64_t value = *(const volatile uint64_t *)ptr;
    IRQ_Restore(state);
    return value;
}

void __atomic_store_8(volatile void *ptr, uint64_t value, int order) {
    (void)order;
    u32 state = IRQ_Disable();
    *(volatile uint64_t *)ptr = value;
    IRQ_Restore(state);
}

bool __atomic_compare_exchange_8(volatile void *ptr, void *expected, uint64_t value,
                                 bool weak, int success, int failure) {
    (void)weak; (void)success; (void)failure;
    u32 state = IRQ_Disable();
    uint64_t old = *(volatile uint64_t *)ptr;
    bool same = old == *(uint64_t *)expected;
    if (same) *(volatile uint64_t *)ptr = value;
    else *(uint64_t *)expected = old;
    IRQ_Restore(state);
    return same;
}

#define ATOMIC_RMW(name, expression) \
    uint64_t __atomic_##name##_8(volatile void *ptr, uint64_t value, int order) { \
        (void)order; \
        u32 state = IRQ_Disable(); \
        uint64_t old = *(volatile uint64_t *)ptr; \
        *(volatile uint64_t *)ptr = (expression); \
        IRQ_Restore(state); \
        return old; \
    }
ATOMIC_RMW(exchange, value)
ATOMIC_RMW(fetch_add, old + value)
ATOMIC_RMW(fetch_sub, old - value)
ATOMIC_RMW(fetch_or, old | value)
ATOMIC_RMW(fetch_and, old & value)
ATOMIC_RMW(fetch_xor, old ^ value)

struct time32 { int32_t sec, nsec; };

int abi_clock_gettime(int id, struct time32 *out) {
    if (id == 0) {
        struct timespec ts;
        if (clock_gettime(CLOCK_REALTIME, &ts)) return -1;
        *out = (struct time32){ts.tv_sec, ts.tv_nsec};
    } else {
        uint64_t now = gettime();
        *out = (struct time32){ticks_to_secs(now), tick_nanosecs(now)};
    }
    return 0;
}

int abi_nanosleep(const struct time32 *ts, struct time32 *left) {
    (void)left;
    KThreadSleepTicks(secs_to_ticks(ts->sec) + nanosecs_to_ticks(ts->nsec));
    return 0;
}

// Waiters are keyed by address. Recheck the value under the lock to close
// the race between the atomic operation in std and actually going to sleep.
struct waiter {
    const uint32_t *key;
    KCondVar ready;
    struct waiter *next;
};
static KMutex wait_lock;
static struct waiter *waiters;

static int futex(const uint32_t *key, int op, uint32_t value, const struct time32 *timeout) {
    int result = 0;
    KMutexLock(&wait_lock);
    if (op == 1) {
        for (struct waiter *w = waiters; w && (unsigned)result < value; w = w->next) {
            if (w->key == key) {
                w->key = NULL;
                KCondVarSignal(&w->ready);
                ++result;
            }
        }
    } else if (op == 0 || op == 9) {
        if (__atomic_load_n(key, __ATOMIC_RELAXED) != value) {
            errno = EAGAIN;
            result = -1;
        } else {
            struct waiter w = {.key = key, .next = waiters};
            waiters = &w;
            if (timeout) {
                uint64_t ticks = secs_to_ticks(timeout->sec) + nanosecs_to_ticks(timeout->nsec);
                uint64_t now = op == 9 ? gettime() : 0;
                if (ticks > now) KCondVarWaitTimeoutTicks(&w.ready, &wait_lock, ticks - now);
                if (w.key) {
                    errno = 110; // Linux ETIMEDOUT
                    result = -1;
                }
            } else {
                KCondVarWait(&w.ready, &wait_lock);
            }
            struct waiter **cursor = &waiters;
            while (*cursor != &w) cursor = &(*cursor)->next;
            *cursor = w.next;
        }
    } else {
        errno = 38;
        result = -1;
    }
    KMutexUnlock(&wait_lock);
    return result;
}

// This offline build needs non-cryptographic seeds for hash tables and
// generated UUIDs. Do not enable authentication using timer entropy.
int getrandom(void *data, size_t size, unsigned flags) {
    (void)flags;
    static uint64_t state;
    uint8_t *out = data;
    u32 irq = IRQ_Disable();
    state ^= gettime();
    for (size_t n = 0; n < size; n++) {
        state += UINT64_C(0x9e3779b97f4a7c15);
        uint64_t z = state;
        z = (z ^ (z >> 30)) * UINT64_C(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)) * UINT64_C(0x94d049bb133111eb);
        out[n] = (uint8_t)(z ^ (z >> 31));
    }
    IRQ_Restore(irq);
    return (int)size;
}

long abi_syscall(long number, ...) {
    va_list ap;
    va_start(ap, number);
    long rc;
    switch (number) {
        case 207: // gettid
            rc = (long)pthread_self();
            break;
        case 221: { // futex
            const uint32_t *key = va_arg(ap, const uint32_t *);
            int op = va_arg(ap, int) & 0x7f;
            unsigned value = va_arg(ap, unsigned);
            const struct time32 *timeout = op == 1 ? NULL : va_arg(ap, const struct time32 *);
            rc = futex(key, op, value, timeout);
            break;
        }
        case 359: { // getrandom
            void *buf = va_arg(ap, void *);
            size_t n = va_arg(ap, size_t);
            rc = getrandom(buf, n, va_arg(ap, unsigned));
            break;
        }
        default:
            errno = 38; // Linux ENOSYS
            rc = -1;
    }
    va_end(ap);
    return rc;
}

long abi_sysconf(int name) {
    switch (name) {
        case 30: return 4096; // page size
        case 75: return 16384; // minimum thread stack
        case 83: case 84: return 1; // CPU count
        default: errno = EINVAL; return -1;
    }
}
