//! The boot thread owns GCM. Server workers only append text to the console.

use noto_sans_mono_bitmap::{FontWeight, RasterHeight, get_raster, get_raster_width};
use ps3::{
    rsx::{Context, Error, FlipMode, Framebuffer, Swapchain, video},
    sys::{SYS_MEMORY_PAGE_SIZE_1M, sys_memory_allocate, syscalls},
};
use std::{
    collections::VecDeque,
    ffi::c_void,
    io::{self, Write},
    ptr, slice,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

const FONT: FontWeight = FontWeight::Regular;
const HEIGHT: RasterHeight = RasterHeight::Size20;
const WIDTH: usize = get_raster_width(FONT, HEIGHT);
const ROW_HEIGHT: usize = HEIGHT.val() + 3;
const MARGIN: usize = 24;
const IO_BYTES: usize = 1024 * 1024;
const COMMAND_BYTES: u32 = 64 * 1024;
const CELL_SYSUTIL_REQUEST_EXITGAME: u64 = 0x0101;

static LOG: OnceLock<Mutex<Log>> = OnceLock::new();
static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn cellSysutilRegisterCallback(slot: u32, handler: *const u64, data: *mut c_void) -> i32;
    fn cellSysutilCheckCallback() -> i32;
}

extern "C" fn system_event(status: u64, _: u64, _: *mut c_void) {
    if status == CELL_SYSUTIL_REQUEST_EXITGAME {
        EXIT_REQUESTED.store(true, Ordering::Release);
    }
}

struct Log {
    lines: VecDeque<String>,
    cols: usize,
    rows: usize,
    escape: bool,
    generation: u64,
}

impl Log {
    fn newline(&mut self) {
        if self.lines.len() == self.rows {
            self.lines.pop_front();
        }
        self.lines.push_back(String::with_capacity(self.cols));
    }

    fn write(&mut self, text: &str) {
        for ch in text.chars() {
            if ch == '\n' {
                self.escape = false;
                self.newline();
            } else if self.escape {
                self.escape = !ch.is_ascii_alphabetic();
            } else if ch == '\x1b' {
                self.escape = true;
            } else if !ch.is_control() {
                if self.lines.back().is_none_or(|line| line.len() == self.cols) {
                    self.newline();
                }
                if let Some(line) = self.lines.back_mut() {
                    line.push(if ch.is_ascii() { ch } else { '?' });
                }
            }
        }
        self.generation = self.generation.wrapping_add(1);
    }
}

pub struct ConsoleOutput;

impl Write for ConsoleOutput {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        unsafe { syscalls::sys_tty_write_raw(0, buf.as_ptr(), buf.len()) };
        if let Some(log) = LOG.get() {
            let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
            log.write(&String::from_utf8_lossy(buf));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Display {
    context: Context,
    swapchain: Swapchain,
    last_drawn: [u64; 2],
}

impl Display {
    pub fn new() -> Result<Self, Error> {
        // This mapping and the two registered VRAM buffers live until process exit.
        let io = unsafe { sys_memory_allocate(IO_BYTES, SYS_MEMORY_PAGE_SIZE_1M) }
            .map_err(Error::Firmware)?;
        let mut context =
            unsafe { Context::init(COMMAND_BYTES, slice::from_raw_parts_mut(io, IO_BYTES))? };
        let output = video::Output::Primary;
        let mode = output.state(0)?.display_mode;
        let size = context.configuration().local_size;
        let mut vram = unsafe { context.local_arena(0..size)? };
        let swapchain = unsafe { Swapchain::new(&mut context, &mut vram, output, mode, [0, 1])? };
        context.set_flip_mode(FlipMode::VSync);
        let size = swapchain
            .back_buffer()
            .ok_or(Error::InvalidContext)?
            .resolution();
        let cols = (size.width as usize).saturating_sub(2 * MARGIN) / WIDTH;
        let rows = (size.height as usize).saturating_sub(2 * MARGIN) / ROW_HEIGHT;
        if rows == 0 || cols == 0 {
            return Err(Error::InvalidArgument);
        }
        LOG.set(Mutex::new(Log {
            lines: VecDeque::with_capacity(rows),
            cols,
            rows,
            escape: false,
            generation: 1,
        }))
        .map_err(|_| Error::InvalidContext)?;
        // The third word of the ELFv1 descriptor holds moldier's CellOS OPD.
        let handler = (system_event as *const ()).cast::<u64>().wrapping_add(2);
        let rc = unsafe { cellSysutilRegisterCallback(0, handler, ptr::null_mut()) };
        if rc != 0 {
            return Err(Error::Firmware(rc));
        }
        Ok(Self {
            context,
            swapchain,
            last_drawn: [0; 2],
        })
    }

    pub fn present(&mut self) -> Result<(), Error> {
        let back = self.swapchain.back_buffer().ok_or(Error::InvalidContext)?;
        let log = LOG
            .get()
            .ok_or(Error::InvalidContext)?
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.last_drawn[0] != log.generation {
            self.last_drawn[0] = log.generation;
            let lines = log.lines.clone();
            drop(log);
            draw(back, &lines);
        } else {
            drop(log);
        }
        // No CPU writes to this buffer until the following flip releases it.
        unsafe { self.swapchain.present(&mut self.context)? };
        self.swapchain.wait(&self.context, 30_000)?;
        self.last_drawn.swap(0, 1);
        Ok(())
    }

    pub fn exit_requested(&self) -> bool {
        unsafe { cellSysutilCheckCallback() };
        EXIT_REQUESTED.load(Ordering::Acquire)
    }
}

fn draw(back: &Framebuffer, lines: &VecDeque<String>) {
    let pitch = back.pitch() as usize / size_of::<u32>();
    let storage = back.storage();
    // Only the boot thread writes the unsubmitted, 64-byte-aligned back buffer.
    let pixels = unsafe {
        slice::from_raw_parts_mut(
            storage.address() as *mut u32,
            storage.size() as usize / size_of::<u32>(),
        )
    };
    pixels.fill(0);
    for (row, line) in lines.iter().enumerate() {
        let level = match line.split_ascii_whitespace().next() {
            Some("WARN") => [255, 193, 90],
            Some("ERROR") => [255, 105, 97],
            Some("INFO") => [105, 217, 163],
            _ => [227, 232, 239],
        };
        for (col, ch) in line.chars().enumerate() {
            if ch == ' ' {
                continue;
            }
            let Some(glyph) = get_raster(ch, FONT, HEIGHT) else {
                continue;
            };
            let [r, g, b] = if col < 5 { level } else { [227_u32, 232, 239] };
            let start = (MARGIN + row * ROW_HEIGHT) * pitch + MARGIN + col * WIDTH;
            for (y, scanline) in glyph.raster().iter().enumerate() {
                let offset = start + y * pitch;
                for (x, &alpha) in scanline.iter().enumerate() {
                    let a = u32::from(alpha);
                    pixels[offset + x] =
                        0xff00_0000 | (r * a / 255) << 16 | (g * a / 255) << 8 | (b * a / 255);
                }
            }
        }
    }
}
