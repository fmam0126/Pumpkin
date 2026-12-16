#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#include <tuxedo/sync.h>

// Expose sd:/pumpkin as the root of the server's filesystem. Paths from
// pumpkin.toml, including absolute paths, must never select another volume.
#define ROOT "sd:/pumpkin"
static int sd_path(char out[PATH_MAX], const char *path) {
    if (!path || !*path) { errno = ENOENT; return -1; }
    size_t length = sizeof(ROOT) - 1;
    memcpy(out, ROOT, length + 1);
    while (*path) {
        if (*path == '/') { ++path; continue; }
        size_t part = strcspn(path, "/");
        if (part == 1 && *path == '.') { ++path; continue; }
        if ((part == 2 && !memcmp(path, "..", 2)) ||
            memchr(path, ':', part) || memchr(path, '\\', part)) {
            errno = EACCES;
            return -1;
        }
        if (part >= PATH_MAX - length - 1) { errno = 36; return -1; }
        out[length++] = '/';
        memcpy(out + length, path, part);
        length += part;
        out[length] = 0;
        path += part;
    }
    return 0;
}

char *abi_getcwd(char *buf, size_t size) {
    if (!buf) return strdup("/");
    if (size < 2) { errno = ERANGE; return NULL; }
    return strcpy(buf, "/");
}

char *abi_realpath(const char *path, char *resolved) {
    char local[PATH_MAX];
    struct stat st;
    if (sd_path(local, path) || stat(local, &st)) return NULL;
    const char *result = local + sizeof(ROOT) - 1;
    if (!*result) result = "/";
    return resolved ? strcpy(resolved, result) : strdup(result);
}

int abi_open64(const char *path, int flags, int mode) {
    char local[PATH_MAX];
    if (sd_path(local, path)) return -1;
    int f = flags & 3;
    if (flags & 64) f |= O_CREAT;
    if (flags & 128) f |= O_EXCL;
    if (flags & 512) f |= O_TRUNC;
    if (flags & 1024) f |= O_APPEND;
    return open(local, f, mode);
}

int abi_mkdir(const char *path, int mode) {
    char local[PATH_MAX];
    return sd_path(local, path) ? -1 : mkdir(local, mode);
}

int abi_unlink(const char *path) {
    char local[PATH_MAX];
    return sd_path(local, path) ? -1 : unlink(local);
}

int abi_rmdir(const char *path) {
    char local[PATH_MAX];
    return sd_path(local, path) ? -1 : rmdir(local);
}

int abi_rename(const char *old, const char *new_path) {
    char from[PATH_MAX], to[PATH_MAX];
    if (sd_path(from, old) || sd_path(to, new_path)) return -1;
    if (!strcmp(from, to)) return access(from, F_OK);
    if (rename(from, to) == 0) return 0;
    if (errno != EEXIST) return -1;

    // libfat refuses to replace a file. Stage the old version first, so a
    // failed rename never discards it. Leave any previous recovery file alone.
    struct stat st;
    if (stat(to, &st)) return -1;
    if (!S_ISREG(st.st_mode)) { errno = EISDIR; return -1; }
    char previous[PATH_MAX];
    if (snprintf(previous, sizeof(previous), "%s.previous", to) >= (int)sizeof(previous)) {
        errno = 36;
        return -1;
    }
    if (rename(to, previous)) return -1;
    if (rename(from, to)) {
        int error = errno;
        rename(previous, to);
        errno = error;
        return -1;
    }
    return unlink(previous);
}

int64_t abi_lseek64(int fd, int64_t offset, int whence) {
    if ((int64_t)(off_t)offset != offset) { errno = 75; return -1; }
    return lseek(fd, (off_t)offset, whence);
}

int abi_ftruncate64(int fd, int64_t size) {
    if ((int64_t)(off_t)size != size) { errno = 75; return -1; }
    return ftruncate(fd, (off_t)size);
}

static KMutex positional_io;
static int transfer_at(int fd, void *buf, size_t len, int64_t offset, bool writing) {
    KMutexLock(&positional_io);
    off_t old = lseek(fd, 0, SEEK_CUR);
    int n = -1;
    if (old != -1 && abi_lseek64(fd, offset, SEEK_SET) >= 0) {
        n = writing ? write(fd, buf, len) : read(fd, buf, len);
        if (lseek(fd, old, SEEK_SET) == -1) n = -1;
    }
    KMutexUnlock(&positional_io);
    return n;
}

int abi_pread64(int fd, void *buf, size_t len, int64_t offset) {
    return transfer_at(fd, buf, len, offset, false);
}

int abi_pwrite64(int fd, const void *buf, size_t len, int64_t offset) {
    return transfer_at(fd, (void *)buf, len, offset, true);
}

// Layout in libc's linux/gnu/b32/powerpc.rs. Newlib has different field
// widths, alignment and timestamps, so never pass a Rust stat buffer to it.
struct ppc_stat64 {
    uint64_t dev, ino;
    uint32_t mode, nlink, uid, gid;
    uint64_t rdev;
    uint16_t pad;
    int64_t size;
    int32_t blksize;
    int64_t blocks;
    int32_t atime, atime_ns, mtime, mtime_ns, ctime, ctime_ns;
    uint32_t reserved[2];
};

static void copy_stat(struct ppc_stat64 *dst, const struct stat *src) {
    *dst = (struct ppc_stat64){
        .dev = src->st_dev, .ino = src->st_ino, .mode = src->st_mode,
        .nlink = src->st_nlink, .size = src->st_size, .blksize = 4096,
        .blocks = (src->st_size + 511) / 512,
        .atime = src->st_atime, .mtime = src->st_mtime, .ctime = src->st_ctime,
    };
}

int abi_stat64(const char *path, struct ppc_stat64 *out) {
    struct stat st;
    char local[PATH_MAX];
    if (sd_path(local, path) || stat(local, &st)) return -1;
    copy_stat(out, &st);
    return 0;
}

int abi_lstat64(const char *path, struct ppc_stat64 *out) {
    return abi_stat64(path, out);
}

int abi_fstat64(int fd, struct ppc_stat64 *out) {
    struct stat st;
    if (fstat(fd, &st)) return -1;
    copy_stat(out, &st);
    return 0;
}

int abi_fchmod(int fd, unsigned mode) {
    // FAT has no Unix permission bits to preserve. std::fs::copy calls
    // fchmod on the destination even on a FAT-to-FAT backup.
    (void)mode;
    struct stat st;
    if (fstat(fd, &st)) return -1;
    if (S_ISREG(st.st_mode)) return 0;
    errno = 95; // EOPNOTSUPP
    return -1;
}

struct ppc_dirent64 {
    uint64_t ino;
    int64_t offset;
    uint16_t len;
    uint8_t type;
    char name[256];
};
struct directory {
    DIR *native;
    struct ppc_dirent64 entry;
};

struct directory *abi_opendir(const char *path) {
    char local[PATH_MAX];
    if (sd_path(local, path)) return NULL;
    struct directory *dir = calloc(1, sizeof(*dir));
    if (dir) {
        dir->native = opendir(local);
        if (!dir->native) { free(dir); return NULL; }
    }
    return dir;
}

struct ppc_dirent64 *abi_readdir64(struct directory *dir) {
    struct dirent *item = readdir(dir->native);
    if (!item) {
        if (errno == ENOENT) errno = 0;
        return NULL;
    }
    dir->entry.ino = item->d_ino;
    dir->entry.offset++;
    dir->entry.len = sizeof(dir->entry);
    dir->entry.type = item->d_type;
    snprintf(dir->entry.name, sizeof(dir->entry.name), "%s", item->d_name);
    return &dir->entry;
}

int abi_closedir(struct directory *dir) {
    int result = closedir(dir->native);
    free(dir);
    return result;
}
