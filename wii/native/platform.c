#include <gccore.h>
#include <fat.h>
#include <sdcard/wiisd_io.h>
#include <network.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#include <tuxedo/sync.h>

extern void pumpkin_main(void);
extern int abi_pthread_create(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *);
// IOS sets its own arena low-water mark, which otherwise takes precedence
// over the linker symbol. Never let malloc reach Pumpkin's MEM2 data.
extern char __Arena2Lo[];
void *__myArena2Lo = __Arena2Lo;
int MALLOC_MEM2 = 1;
static volatile bool stopping;
static volatile bool power_off;
static bool mounted;
static KMutex output_lock;

static void on_reset(u32 irq, void *context) {
    (void)irq;
    (void)context;
    stopping = true;
}

static void on_power(void) {
    power_off = true;
    stopping = true;
}

bool wii_stop_requested(void) {
    return stopping;
}

// ogc-rs clears its aligned buffer through the cached address. libogc's
// console then copies each row directly to the VI framebuffer on retrace.
// Flush the initial clear and use the uncached alias for those later writes.
void abi_VIDEO_SetNextFramebuffer(void *buffer) {
    DCFlushRange(buffer, VIDEO_GetFrameBufferSize(VIDEO_GetPreferredMode(NULL)));
    VIDEO_SetNextFramebuffer(MEM_K0_TO_K1(buffer));
}

static void display(const char *text, size_t len) {
    // Keep the address and port together on narrow TVs. The log on SD
    // retains the exact messages emitted by Pumpkin.
    int columns = 0, rows = 0;
    CON_GetMetrics(&columns, &rows);
    while (columns > 1 && len >= (size_t)columns) {
        const char *newline = memchr(text, '\n', columns);
        size_t count = newline ? (size_t)(newline - text) : (size_t)columns - 1;
        if (!newline) {
            while (count && text[count] != ' ') --count;
            if (!count) break; // Leave a single long token to libogc.
        }
        fwrite(text, 1, count, stdout);
        fputc('\n', stdout);
        text += count + 1;
        len -= count + 1;
    }
    fwrite(text, 1, len, stdout);
    fflush(stdout);
}

void wii_console(const void *bytes, size_t len) {
    KMutexLock(&output_lock);
    display(bytes, len);
    if (mounted) {
        // Close each log record so the SD image is readable after an emulator stop.
        FILE *log = fopen("sd:/pumpkin/console.log", "ab");
        if (log) {
            fwrite(bytes, 1, len, log);
            fclose(log);
        }
    }
    KMutexUnlock(&output_lock);
}

int wii_mount(void) {
    if (!fatMountSimple("sd", &__io_wiisd)) return -1;
    if (mkdir("sd:/pumpkin", 0755) && errno != EEXIST) return errno;
    if (chdir("sd:/pumpkin")) return errno;
    FILE *log = fopen("console.log", "ab");
    if (!log) return errno;
    fclose(log);
    mounted = true;
    const char line[] = "Pumpkin / Nintendo Wii\n";
    wii_console(line, sizeof(line) - 1);
    return 0;
}

_Noreturn void abi_abort(void) {
    char text[240];
    uintptr_t *frame;
    __asm__ volatile("mr %0,1" : "=r"(frame));
    int len = snprintf(text, sizeof(text), "Aborted at %p\n", __builtin_return_address(0));
    for (int i = 0; i < 12; ++i) {
        uintptr_t prev = *frame;
        if (prev <= (uintptr_t)frame || (prev & 3) || prev - (uintptr_t)frame > 1024 * 1024) break;
        frame = (uintptr_t *)prev;
        len += snprintf(text + len, sizeof(text) - len, "%08lx ", (unsigned long)frame[1]);
    }
    text[len++] = '\n';
    wii_console(text, len);
    while (true) VIDEO_WaitVSync();
}

int wii_network(void) {
    char address[16] = {0};
    return if_config(address, NULL, NULL, true, 5);
}

static void *start_server(void *arg) {
    (void)arg;
    pumpkin_main();
    return NULL;
}

int main(void) {
    SYS_SetTimeslice(1);
    SYS_SetResetCallback(on_reset);
    SYS_SetPowerCallback(on_power);
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    // The default libogc main stack is too small for Rust's startup future.
    pthread_attr_setstacksize(&attr, 1024 * 1024);
    pthread_t thread;
    int rc = abi_pthread_create(&thread, &attr, start_server, NULL);
    pthread_attr_destroy(&attr);
    if (rc != 0) return rc;
    pthread_join(thread, NULL);
    if (mounted) fatUnmount("sd:");
    while (!stopping) VIDEO_WaitVSync();
    // libogc copies the console on retrace. Let both video fields display
    // the final save messages before handing control back to the system.
    VIDEO_WaitVSync();
    VIDEO_WaitVSync();
    if (power_off) SYS_ResetSystem(SYS_POWEROFF, 0, 0);
    return 0;
}
