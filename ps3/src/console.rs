//! The boot thread owns GCM. Server workers only append text to the console.

use noto_sans_mono_bitmap::{FontWeight, RasterHeight, get_raster, get_raster_width};
use ps3::{
    rsx::{Context, Error, FlipMode, Framebuffer, Swapchain, video},
    sys::{SYS_MEMORY_PAGE_SIZE_1M, sys_memory_allocate, syscalls},
};
use pumpkin_util::ps3_metrics::{Sample, take_sample};
use std::{
    collections::VecDeque,
    ffi::c_void,
    fmt::Write as _,
    io::{self, Write},
    ptr, slice,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const FONT: FontWeight = FontWeight::Regular;
const HEIGHT: RasterHeight = RasterHeight::Size20;
const WIDTH: usize = get_raster_width(FONT, HEIGHT);
// Preserve two log lines below the terrain counters at 480p.
const ROW_HEIGHT: usize = HEIGHT.val() + if cfg!(feature = "terrain") { 2 } else { 3 };
const WIDE_COLUMNS: usize = 96;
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
    cols: usize,
    status: String,
    status_buffers_left: u8,
}

fn status_rows(cols: usize) -> usize {
    // In SD modes the two pairs on each timing row need separate lines.
    let timings = if cols < WIDE_COLUMNS { 6 } else { 3 };
    3 + timings
        + cfg!(any(feature = "spe", feature = "density")) as usize
        + cfg!(feature = "density") as usize
        + (6 + 4 * usize::from(cols >= WIDE_COLUMNS)) * cfg!(feature = "terrain") as usize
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
        let header = status_rows(cols);
        if rows <= header || cols == 0 {
            return Err(Error::InvalidArgument);
        }
        LOG.set(Mutex::new(Log {
            lines: VecDeque::with_capacity(rows - header),
            cols,
            rows: rows - header,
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
            cols,
            status: String::new(),
            status_buffers_left: 0,
        })
    }

    pub fn present(&mut self) -> Result<(), Error> {
        if let Some(mut sample) = take_sample() {
            let percentiles = sample.percentiles();
            self.status = format_status(&sample, self.cols, percentiles.map(|(_, p99)| p99));
            #[cfg(any(feature = "spe", feature = "density"))]
            self.status.push_str(&crate::spe::status());
            #[cfg(feature = "terrain")]
            crate::terrain::write_status(&mut self.status, &sample);
            write_tick_profile(&mut self.status, &sample, percentiles);
            syscalls::sys_tty_write(&self.status);
            self.status_buffers_left = 2;
        }
        let back = self.swapchain.back_buffer().ok_or(Error::InvalidContext)?;
        let log = LOG
            .get()
            .ok_or(Error::InvalidContext)?
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let lines = (self.last_drawn[0] != log.generation).then(|| log.lines.clone());
        self.last_drawn[0] = log.generation;
        drop(log);
        if lines.is_some() || self.status_buffers_left > 0 {
            draw(back, self.cols, &self.status, lines.as_ref());
            self.status_buffers_left = self.status_buffers_left.saturating_sub(1);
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

fn write_tick_profile(text: &mut String, sample: &Sample, percentiles: Option<(u32, u32)>) {
    let _ = write!(
        text,
        "PPU  >50 ms {} >100 ms {}",
        sample.over_50_ms, sample.over_100_ms
    );
    if let Some((p95, p99)) = percentiles {
        let _ = write!(text, " p95 {p95} p99 {p99} us");
    }
    text.push('\n');
    let p = &sample.peak_world;
    let _ = writeln!(
        text,
        "PHASE peak us poi {} packets {} active {} environment {} light {} chunks {} players {} entities {} tracking {} be {} notify {}",
        p.poi.as_micros(),
        p.packets.as_micros(),
        p.activation.as_micros(),
        p.environment.as_micros(),
        p.lighting.as_micros(),
        p.chunks.as_micros(),
        p.players.as_micros(),
        p.entities.as_micros(),
        p.tracking.as_micros(),
        p.block_entities.as_micros(),
        p.notify.as_micros(),
    );
}

fn format_status(sample: &Sample, cols: usize, p99_us: Option<u32>) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    let ms = |time: Duration| time.as_secs_f64() * 1000.0;
    let g = &sample.generation;
    let heap = ps3::get_heap_stats();
    // The SDK wrapper allocates the two-word output buffer on the stack.
    let free = unsafe { syscalls::sys_memory_get_user_memory_size() }
        .map(|(_, bytes)| format!("{:.1} MiB", f64::from(bytes) / MIB))
        .unwrap_or_else(|_| "n/a".into());
    let mut timings = match sample.avg_tick() {
        Some(avg) => format!("avg {:.1} max {:.1} ms", ms(avg), ms(sample.max_tick)),
        None => "no completed ticks".into(),
    };
    if cols >= WIDE_COLUMNS
        && let Some(p99) = p99_us
    {
        let _ = write!(
            timings,
            " p99 {:.1} ms | {} over 50 ms",
            f64::from(p99) / 1000.0,
            sample.over_50_ms
        );
    }
    let (gen_split, dens_split) = if cols < WIDE_COLUMNS {
        ("\nGEN  jobs/ms  ", "\nDENS jobs/ms  ")
    } else {
        ("  ", "  ")
    };
    format!(
        "TICK {}/{:.2}s {:.2} TPS {timings}\n\
         MEM  heap {:.1}/{:.1} MiB | free {free}\n\
         GEN  {} stages {:.1} ms | ENC {} chunks {:.1} ms\n\
         GEN  jobs/ms  structs {}  biomes {}{gen_split}noise {}  surface {}\n\
         GEN  jobs/ms  carvers {}  features {}{gen_split}light {}  other {}\n\
         DENS jobs/ms  final {}  veins {}{dens_split}interp {}  blocks {}\n",
        sample.ticks,
        sample.elapsed.as_secs_f64(),
        sample.tps(),
        heap.active_bytes as f64 / MIB,
        heap.claimed_bytes as f64 / MIB,
        g.total.count,
        ms(g.total.elapsed),
        sample.chunks,
        ms(sample.encoding_time),
        g.structures,
        g.biomes,
        g.noise,
        g.surface,
        g.carvers,
        g.features,
        g.lighting,
        g.other,
        g.density,
        g.veins,
        g.interpolation,
        g.placement,
    )
}

fn draw(back: &Framebuffer, cols: usize, status: &str, lines: Option<&VecDeque<String>>) {
    let pitch = back.pitch() as usize / size_of::<u32>();
    let storage = back.storage();
    // Only the boot thread writes the unsubmitted, 64-byte-aligned back buffer.
    let pixels = unsafe {
        slice::from_raw_parts_mut(
            storage.address() as *mut u32,
            storage.size() as usize / size_of::<u32>(),
        )
    };
    // A new sample alone only needs to clear and repaint the header rows.
    let rows = status_rows(cols);
    let clear = if lines.is_some() {
        pixels.len()
    } else {
        (MARGIN + rows * ROW_HEIGHT) * pitch
    };
    pixels[..clear].fill(0);
    let header = status.lines().chain(std::iter::repeat("")).take(rows);
    let body = lines.into_iter().flatten().map(String::as_str);
    for (row, line) in header.chain(body).enumerate() {
        let level = match line.split_ascii_whitespace().next() {
            Some("TICK" | "MEM" | "GEN" | "DENS" | "SPE" | "PPU" | "SAVE") => [109, 200, 255],
            Some("WARN") => [255, 193, 90],
            Some("ERROR") => [255, 105, 97],
            Some("INFO") => [105, 217, 163],
            _ => [227, 232, 239],
        };
        for (col, ch) in line.chars().take(cols).enumerate() {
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
