//! Map Pumpkin's working directory to the title's HDD directory.

use super::{ROOT, fail, malloc, network};
use ps3::sys::{
    error::*,
    syscalls::{self, fs::*},
};
use std::{
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs,
    io::{self, Read, Write},
    mem,
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr, slice,
    sync::Mutex,
};

const MAX_PATH: usize = 1024;
const PREVIOUS: &str = ".ps3-prev";
const DESTINATION: &str = ".ps3-rename";

fn check(status: i32) -> i32 {
    let errno = match status {
        CELL_OK => return 0,
        CELL_ENOENT => libc::ENOENT,
        CELL_EEXIST => libc::EEXIST,
        CELL_EISDIR => libc::EISDIR,
        CELL_ENOTDIR => libc::ENOTDIR,
        CELL_ENOTEMPTY => libc::ENOTEMPTY,
        CELL_EACCES | CELL_EPERM => libc::EACCES,
        CELL_EBUSY => libc::EBUSY,
        CELL_EBADF => libc::EBADF,
        CELL_EMFILE => libc::EMFILE,
        CELL_EINVAL => libc::EINVAL,
        CELL_ENOSPC => libc::ENOSPC,
        CELL_EROFS => libc::EROFS,
        CELL_ENAMETOOLONG => libc::ENAMETOOLONG,
        _ => libc::EIO,
    };
    fail(errno)
}

unsafe fn path(name: *const c_char) -> Result<CString, i32> {
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    let root = ROOT.as_bytes();
    if name.is_empty() {
        return Err(libc::ENOENT);
    }
    let relative = if name.starts_with(b"/") {
        let suffix = name.strip_prefix(root).ok_or(libc::ENOENT)?;
        if !suffix.is_empty() && !suffix.starts_with(b"/") {
            return Err(libc::ENOENT);
        }
        suffix
    } else {
        name
    };
    let mut result = root.to_vec();
    for component in relative.split(|&b| b == b'/') {
        match component {
            b"" | b"." => {}
            b".." => return Err(libc::EACCES),
            part => {
                if part.len() > 255 || result.len() + part.len() + 1 >= MAX_PATH {
                    return Err(libc::ENAMETOOLONG);
                }
                result.push(b'/');
                result.extend_from_slice(part);
            }
        }
    }
    CString::new(result).map_err(|_| libc::EINVAL)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn getcwd(buf: *mut u8, len: usize) -> *mut u8 {
    if len <= ROOT.len() {
        fail(libc::ERANGE);
        return ptr::null_mut();
    }
    unsafe {
        buf.copy_from_nonoverlapping(ROOT.as_ptr(), ROOT.len());
        buf.add(ROOT.len()).write(0);
    }
    buf
}

#[unsafe(no_mangle)]
unsafe extern "C" fn realpath(name: *const c_char, buf: *mut u8) -> *mut u8 {
    let name = match unsafe { path(name) } {
        Ok(p) => p,
        Err(code) => {
            fail(code);
            return ptr::null_mut();
        }
    };
    let mut stat = CellFsStat::default();
    if check(unsafe { sys_fs_stat(name.as_ptr().cast(), &mut stat) }) < 0 {
        return ptr::null_mut();
    }
    let bytes = name.as_bytes_with_nul();
    let out = if buf.is_null() {
        unsafe { malloc(bytes.len()).cast() }
    } else {
        buf
    };
    if !out.is_null() {
        unsafe { out.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
    }
    out
}

macro_rules! resolve {
    ($name:expr) => {
        match unsafe { path($name) } {
            Ok(p) => p,
            Err(code) => return fail(code),
        }
    };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mkdir(name: *const c_char, mode: u32) -> i32 {
    let name = resolve!(name);
    check(unsafe { sys_fs_mkdir(name.as_ptr().cast(), mode as i32) })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn chmod(name: *const c_char, mode: u32) -> i32 {
    let name = resolve!(name);
    check(unsafe { sys_fs_chmod(name.as_ptr().cast(), mode as i32) })
}

#[unsafe(no_mangle)]
extern "C" fn fchmod(fd: i32, mode: u32) -> i32 {
    // LV2 chmod only accepts paths. fs::copy re-applies the source mode
    // to the already-created backup, so verify it on the open file.
    let mut stat = CellFsStat::default();
    if check(unsafe { sys_fs_fstat(fd, &mut stat) }) < 0 {
        return -1;
    }
    if (stat.st_mode ^ mode) & 0o7777 == 0 {
        0
    } else {
        fail(libc::EOPNOTSUPP)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rmdir(name: *const c_char) -> i32 {
    let name = resolve!(name);
    check(unsafe { sys_fs_rmdir(name.as_ptr().cast()) })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn unlink(name: *const c_char) -> i32 {
    let name = resolve!(name);
    check(unsafe { sys_fs_unlink(name.as_ptr().cast()) })
}

// LV2 has no atomic replace. A single serialized rename can be pending.
// Sync its destination before moving the previous save out of the way.
fn record_destination(name: &CStr) -> io::Result<()> {
    if Path::new(PREVIOUS).try_exists()? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let mut file = fs::File::create(DESTINATION)?;
    file.write_all(name.to_bytes())?;
    file.sync_all()
}

pub(crate) fn recover_save() -> io::Result<()> {
    if Path::new(PREVIOUS).try_exists()? {
        let mut name = Vec::new();
        fs::File::open(DESTINATION)?
            .take(MAX_PATH as u64)
            .read_to_end(&mut name)?;
        let target = Path::new(OsStr::from_bytes(&name));
        if name.len() == MAX_PATH || !target.starts_with(ROOT) || target == Path::new(ROOT) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if target.try_exists()? {
            fs::remove_file(PREVIOUS)?;
        } else {
            fs::rename(PREVIOUS, target)?;
        }
    }
    if Path::new(DESTINATION).try_exists()? {
        fs::remove_file(DESTINATION)?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rename(old: *const c_char, new: *const c_char) -> i32 {
    static RENAME: Mutex<()> = Mutex::new(());
    let old = resolve!(old);
    let new = resolve!(new);
    let _lock = RENAME.lock().unwrap_or_else(|e| e.into_inner());
    let rename_file =
        |from: &CStr, to: &CStr| unsafe { sys_fs_rename(from.as_ptr().cast(), to.as_ptr().cast()) };
    let result = rename_file(&old, &new);
    if result != CELL_EEXIST {
        return check(result);
    }
    if old == new {
        return 0;
    }

    // LV2 refuses to rename over an existing save. Keep the previous file
    // until the replacement succeeds, and restore it on failure.
    let mut stat = CellFsStat::default();
    for name in [&old, &new] {
        if check(unsafe { sys_fs_stat(name.as_ptr().cast(), &mut stat) }) < 0 {
            return -1;
        }
        if stat.st_mode & CELL_FS_S_IFMT != CELL_FS_S_IFREG {
            return fail(libc::EISDIR);
        }
    }
    let Ok(backup) = CString::new(format!("{ROOT}/{PREVIOUS}")) else {
        return fail(libc::EINVAL);
    };
    if let Err(err) = record_destination(&new) {
        return fail(err.raw_os_error().unwrap_or(libc::EIO));
    }
    if check(rename_file(&new, &backup)) < 0 {
        return -1;
    }
    let result = rename_file(&old, &new);
    if result != CELL_OK {
        if rename_file(&backup, &new) != CELL_OK {
            syscalls::sys_tty_write("Failed to restore previous save (.ps3-prev)\n");
        }
        return check(result);
    }
    if let Err(error) = fs::remove_file(PREVIOUS).and_then(|()| fs::remove_file(DESTINATION)) {
        tracing::warn!("Unable to clean up previous save: {error}");
    }
    0
}

macro_rules! open_file {
    ($func:ident) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $func(name: *const c_char, flags: i32, mut args: ...) -> i32 {
            let name = resolve!(name);
            let mode = if flags & libc::O_CREAT != 0 {
                unsafe { args.next_arg::<u32>() as i32 }
            } else {
                0
            };
            // These file flags have the same bits on PPC64 and CellOS.
            let flags = flags
                & (CELL_FS_O_ACCMODE
                    | CELL_FS_O_CREAT
                    | CELL_FS_O_EXCL
                    | CELL_FS_O_TRUNC
                    | CELL_FS_O_APPEND);
            let mut fd = -1;
            let status =
                unsafe { sys_fs_open(name.as_ptr().cast(), flags, &mut fd, mode, ptr::null(), 0) };
            if check(status) < 0 { -1 } else { fd }
        }
    };
}
open_file!(open);
open_file!(open64);

#[unsafe(no_mangle)]
unsafe extern "C" fn close(fd: i32) -> i32 {
    if network::is_network(fd) {
        return network::close(fd);
    }
    check(unsafe { sys_fs_close(fd) })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn read(fd: i32, buf: *mut c_void, len: usize) -> isize {
    if network::is_network(fd) {
        return unsafe { network::recv(fd, buf, len, 0) };
    }
    let mut n = 0;
    if check(unsafe { sys_fs_read(fd, buf, len as u64, &mut n) }) < 0 {
        return -1;
    }
    n as isize
}

#[unsafe(no_mangle)]
unsafe extern "C" fn write(fd: i32, buf: *const c_void, len: usize) -> isize {
    if network::is_network(fd) {
        return unsafe { network::send(fd, buf, len, 0) };
    }
    if fd == libc::STDOUT_FILENO || fd == libc::STDERR_FILENO {
        if len != 0 {
            let data = unsafe { slice::from_raw_parts(buf.cast(), len) };
            let _ = crate::console::ConsoleOutput.write_all(data);
        }
        return len as isize;
    }
    let mut n = 0;
    if check(unsafe { sys_fs_write(fd, buf, len as u64, &mut n) }) < 0 {
        return -1;
    }
    n as isize
}

#[unsafe(no_mangle)]
unsafe extern "C" fn writev(fd: i32, iov: *const libc::iovec, count: i32) -> isize {
    if count <= 0 {
        return 0;
    }
    let mut total = 0;
    for part in unsafe { slice::from_raw_parts(iov, count as usize) } {
        let n = unsafe { write(fd, part.iov_base, part.iov_len) };
        if n < 0 {
            return if total == 0 { -1 } else { total };
        }
        total += n;
        if n as usize != part.iov_len {
            break;
        }
    }
    total
}

#[unsafe(no_mangle)]
extern "C" fn lseek64(fd: i32, offset: i64, origin: i32) -> i64 {
    let mut pos = 0;
    if check(unsafe { sys_fs_lseek(fd, offset, origin, &mut pos) }) < 0 {
        return -1;
    }
    pos as i64
}

// LV2 read/write use a cursor. Preserve it across concurrent positioned I/O.
fn positioned(fd: i32, offset: i64, io: impl FnOnce() -> isize) -> isize {
    static CURSOR: Mutex<()> = Mutex::new(());
    let _lock = CURSOR.lock().unwrap_or_else(|e| e.into_inner());
    let old = lseek64(fd, 0, CELL_FS_SEEK_CUR);
    if old < 0 || lseek64(fd, offset, CELL_FS_SEEK_SET) < 0 {
        return -1;
    }
    let n = io();
    if lseek64(fd, old, CELL_FS_SEEK_SET) < 0 {
        -1
    } else {
        n
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pread64(fd: i32, buf: *mut c_void, len: usize, offset: i64) -> isize {
    positioned(fd, offset, || unsafe { read(fd, buf, len) })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pwrite64(fd: i32, buf: *const c_void, len: usize, offset: i64) -> isize {
    positioned(fd, offset, || unsafe { write(fd, buf, len) })
}

#[unsafe(no_mangle)]
extern "C" fn ftruncate64(fd: i32, size: i64) -> i32 {
    if size < 0 {
        return fail(libc::EINVAL);
    }
    check(unsafe { sys_fs_ftruncate(fd, size as u64) })
}

#[unsafe(no_mangle)]
extern "C" fn fsync(fd: i32) -> i32 {
    check(unsafe { sys_fs_fsync(fd) })
}

#[unsafe(no_mangle)]
extern "C" fn fdatasync(fd: i32) -> i32 {
    fsync(fd)
}

unsafe fn stat(out: *mut libc::stat64, query: impl FnOnce(&mut CellFsStat) -> i32) -> i32 {
    let mut info = CellFsStat::default();
    if check(query(&mut info)) < 0 {
        return -1;
    }
    let mut st: libc::stat64 = unsafe { mem::zeroed() };
    st.st_mode = info.st_mode;
    st.st_uid = info.st_uid as u32;
    st.st_gid = info.st_gid as u32;
    st.st_nlink = 1;
    st.st_size = info.st_size as i64;
    st.st_blksize = info.st_blksize as i64;
    st.st_blocks = info.st_size.div_ceil(512) as i64;
    st.st_atime = info.st_atime;
    st.st_mtime = info.st_mtime;
    st.st_ctime = info.st_ctime;
    unsafe { out.write(st) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn stat64(name: *const c_char, out: *mut libc::stat64) -> i32 {
    let name = resolve!(name);
    unsafe { stat(out, |info| sys_fs_stat(name.as_ptr().cast(), info)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn lstat64(name: *const c_char, out: *mut libc::stat64) -> i32 {
    unsafe { stat64(name, out) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fstat64(fd: i32, out: *mut libc::stat64) -> i32 {
    unsafe { stat(out, |info| sys_fs_fstat(fd, info)) }
}

struct Directory {
    fd: i32,
    entry: libc::dirent64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn opendir(name: *const c_char) -> *mut Directory {
    let name = match unsafe { path(name) } {
        Ok(p) => p,
        Err(code) => {
            fail(code);
            return ptr::null_mut();
        }
    };
    let mut fd = -1;
    if check(unsafe { sys_fs_opendir(name.as_ptr().cast(), &mut fd) }) < 0 {
        return ptr::null_mut();
    }
    Box::into_raw(Box::new(Directory {
        fd,
        entry: unsafe { mem::zeroed() },
    }))
}

#[unsafe(no_mangle)]
extern "C" fn fdopendir(_: i32) -> *mut Directory {
    fail(libc::ENOSYS);
    ptr::null_mut()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dirfd(dir: *const Directory) -> i32 {
    unsafe { (*dir).fd }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn readdir64(dir: *mut Directory) -> *mut libc::dirent64 {
    let dir = unsafe { &mut *dir };
    let mut ent = CellFsDirent::default();
    let mut n = 0;
    if check(unsafe { sys_fs_readdir(dir.fd, &mut ent, &mut n) }) < 0 || n == 0 {
        return ptr::null_mut();
    }
    dir.entry.d_type = match ent.d_type {
        CELL_FS_TYPE_REGULAR => libc::DT_REG,
        CELL_FS_TYPE_DIRECTORY => libc::DT_DIR,
        _ => libc::DT_UNKNOWN,
    };
    dir.entry.d_reclen = size_of::<libc::dirent64>() as u16;
    let len = ent.d_namlen as usize;
    unsafe {
        dir.entry
            .d_name
            .as_mut_ptr()
            .cast::<u8>()
            .copy_from_nonoverlapping(ent.d_name.as_ptr(), len)
    };
    dir.entry.d_name[len] = 0;
    &mut dir.entry
}

#[unsafe(no_mangle)]
unsafe extern "C" fn closedir(dir: *mut Directory) -> i32 {
    let dir = unsafe { Box::from_raw(dir) };
    check(unsafe { sys_fs_closedir(dir.fd) })
}
