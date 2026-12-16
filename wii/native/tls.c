// libsysbase's pthread_key_* API uses weak __syscall_tls_* hooks. The Wii
// backend supplies pthreads but leaves these hooks for the application.
#include <gccore.h>
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/iosupport.h>
#include <tuxedo/thread.h>

enum { KEY_COUNT = 128, DESTRUCTOR_PASSES = 4 };
struct key {
    bool allocated;
    void (*destroy)(void *);
};
struct local {
    KThread *owner;
    void *values[KEY_COUNT];
    struct local *next;
};
static struct key keys[KEY_COUNT];
static struct local *threads;

int __syscall_tls_create(uint32_t *key, void (*destroy)(void *)) {
    u32 irq = IRQ_Disable();
    for (unsigned i = 0; i < KEY_COUNT; ++i) {
        if (!keys[i].allocated) {
            keys[i] = (struct key){true, destroy};
            *key = i;
            IRQ_Restore(irq);
            return 0;
        }
    }
    IRQ_Restore(irq);
    return EAGAIN;
}

int __syscall_tls_delete(uint32_t key) {
    if (key >= KEY_COUNT) return EINVAL;
    u32 irq = IRQ_Disable();
    keys[key] = (struct key){0};
    for (struct local *it = threads; it; it = it->next) it->values[key] = NULL;
    IRQ_Restore(irq);
    return 0;
}

static struct local *current(void) {
    KThread *owner = KThreadGetSelf();
    for (struct local *it = threads; it; it = it->next) {
        if (it->owner == owner) return it;
    }
    return NULL;
}

int __syscall_tls_set(uint32_t key, const void *value) {
    u32 irq = IRQ_Disable();
    struct local *it = current();
    bool valid = it && key < KEY_COUNT && keys[key].allocated;
    if (valid) it->values[key] = (void *)value;
    IRQ_Restore(irq);
    return valid ? 0 : EINVAL;
}

void *__syscall_tls_get(uint32_t key) {
    u32 irq = IRQ_Disable();
    struct local *it = current();
    void *value = it && key < KEY_COUNT ? it->values[key] : NULL;
    IRQ_Restore(irq);
    return value;
}

struct entry {
    void *(*fn)(void *);
    void *arg;
};

static void *run(void *arg) {
    struct entry entry = *(struct entry *)arg;
    free(arg);
    struct local local = {.owner = KThreadGetSelf()};
    u32 irq = IRQ_Disable();
    local.next = threads;
    threads = &local;
    IRQ_Restore(irq);
    void *result = entry.fn(entry.arg);
    for (int pass = 0; pass < DESTRUCTOR_PASSES; ++pass) {
        bool done = true;
        for (int i = 0; i < KEY_COUNT; ++i) {
            irq = IRQ_Disable();
            void *ptr = local.values[i];
            local.values[i] = NULL;
            void (*destroy)(void *) = keys[i].destroy;
            IRQ_Restore(irq);
            if (ptr && destroy) {
                destroy(ptr);
                done = false;
            }
        }
        if (done) break;
    }
    irq = IRQ_Disable();
    struct local **cursor = &threads;
    while (*cursor != &local) cursor = &(*cursor)->next;
    *cursor = local.next;
    IRQ_Restore(irq);
    return result;
}

int abi_pthread_create(pthread_t *thread, const pthread_attr_t *attr,
                       void *(*fn)(void *), void *arg) {
    struct entry *entry = malloc(sizeof(*entry));
    if (!entry) return ENOMEM;
    *entry = (struct entry){fn, arg};
    int rc = pthread_create(thread, attr, run, entry);
    if (rc) free(entry);
    return rc;
}
