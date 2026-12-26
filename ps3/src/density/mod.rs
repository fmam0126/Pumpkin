//! Asynchronous Z-slab interpolation. The generation thread fills the other
//! cells before collecting any replies. Only it writes to Pumpkin's buffers.

use crate::layout::{
    CELL_XZ, CELL_Y, GRID_X, INPUT_FLOATS, MAX_CELLS_Y, OUTPUT_FLOATS, SQUEEZE, WIDTH,
};
use crate::mailbox::{Mailbox, STARTUP_TIMEOUT, stalled};
use ps3::spu::{self, DmaBuf};
use pumpkin_world::generation::noise::router::{
    chunk_density_function::spe::{Fill, INTERPOLATE},
    density_volume::DensityVolume,
};
use std::{
    cell::UnsafeCell,
    error::Error,
    fs::File,
    io::{ErrorKind, Read},
    sync::Mutex,
    time::Instant,
};

const KERNEL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/density.spu"));
const LANES: usize = 2;
const SLABS: usize = WIDTH / CELL_XZ;
const _: () = assert!(KERNEL.len() <= 0x1000 && LANES < SLABS);

struct Lane {
    mailbox: Option<Mailbox>,
    active: bool,
    checked: [bool; 2],
    verify: bool,
    late_since: Option<Instant>,
    input: DmaBuf<[f32; INPUT_FLOATS]>,
    output: DmaBuf<UnsafeCell<[f32; OUTPUT_FLOATS]>>,
}

// A disabled lane retains its buffers through process exit. In particular no
// outstanding DMA can target the stack or a returned density buffer.
static QUEUE: [Mutex<Lane>; LANES] = [const {
    Mutex::new(Lane {
        mailbox: None,
        active: false,
        checked: [false; 2],
        verify: false,
        late_since: None,
        input: DmaBuf::new([0.0; INPUT_FLOATS]),
        output: DmaBuf::new(UnsafeCell::new([0.0; OUTPUT_FLOATS])),
    })
}; LANES];

struct Totals {
    active: u32,
    completed: u64,
    ready: u64,
    checked: u64,
    used_values: u64,
    checked_values: u64,
    squeezed: u64,
    squeeze_checked: u64,
    late: u64,
    failures: u32,
}

static TOTALS: spin::Mutex<Totals> = spin::Mutex::new(Totals {
    active: 0,
    completed: 0,
    ready: 0,
    checked: 0,
    used_values: 0,
    checked_values: 0,
    squeezed: 0,
    squeeze_checked: 0,
    late: 0,
    failures: 0,
});

impl Lane {
    fn initialize(&mut self, verify: bool) -> Result<(), Box<dyn Error>> {
        self.mailbox = Some(Mailbox::start(
            KERNEL,
            self.input.ea(),
            self.output.ea_mut(),
        )?);
        // All values are in the same binade. A half-ULP vertical step
        // rounds the first odd significand up, then stays on that even value.
        let base = |x: usize, z: usize| (64.0_f32 + (2 * x + 4 * z) as f32).to_bits();
        for z in 0..2 {
            for x in 0..GRID_X {
                let i = (z * GRID_X + x) * 2;
                let bits = base(x * CELL_XZ, z * CELL_XZ);
                self.input[i] = f32::from_bits(bits + 1);
                self.input[i + 1] = f32::from_bits(bits + 5);
            }
        }
        let output = self.test_slab(1)?;
        for z in 0..CELL_XZ {
            for x in 0..WIDTH {
                for y in 0..CELL_Y {
                    let bits = base(x, z) + if y == 0 { 1 } else { 2 };
                    if output[(z * WIDTH + x) * CELL_Y + y].to_bits() != bits {
                        return Err("density rounding or layout check failed".into());
                    }
                }
            }
        }
        // Negative slopes in all three directions preserve -0.0 at the origin.
        self.input.fill(-1.0);
        self.input[0] = -0.0;
        if self.test_slab(1)?[0].to_bits() != (-0.0_f32).to_bits() {
            return Err("density signed zero check failed".into());
        }
        // Exercise the separate squeeze loop before the first terrain job.
        self.input.fill(2.0);
        let clamped = 0.5_f32 - 1.0 / 24.0;
        if self.test_slab(1 | SQUEEZE)?[..WIDTH * CELL_XZ * CELL_Y]
            .iter()
            .any(|value| value.to_bits() != clamped.to_bits())
        {
            return Err("density squeeze check failed".into());
        }
        self.verify = verify;
        self.active = true;
        Ok(())
    }

    fn test_slab(&mut self, command: u8) -> Result<&[f32; OUTPUT_FLOATS], &'static str> {
        let mailbox = self.mailbox.as_mut().ok_or("missing mailbox")?;
        if !mailbox.submit(command) {
            return Err("startup mailbox unavailable");
        }
        mailbox.collect(STARTUP_TIMEOUT)?;
        // SAFETY: the matching reply follows all DMA writes. The lane stays
        // exclusively borrowed until the comparison finishes.
        Ok(unsafe { &*self.output.get() })
    }

    fn poll(&self) -> Result<bool, &'static str> {
        self.mailbox
            .as_ref()
            .ok_or("missing mailbox")?
            .try_collect()
    }

    fn available(&mut self) -> bool {
        if !self.active {
            return false;
        }
        // A late job has already been recomputed. Drain its exact token before
        // either DMA buffer can be reused, even on a different Rayon thread.
        if let Some(since) = self.late_since {
            match self.poll() {
                Ok(true) => self.late_since = None,
                Ok(false) => {
                    if stalled(since, || self.checked.fill(false)) {
                        self.disable("stalled");
                    }
                    return false;
                }
                Err(reason) => self.disable(reason),
            }
        }
        self.active
    }

    fn disable(&mut self, reason: &str) {
        self.active = false;
        {
            let mut totals = TOTALS.lock();
            totals.active -= 1;
            totals.failures += 1;
        }
        tracing::warn!("SPE density {reason}, disabling worker");
    }

    fn submit(&mut self, cells: u8, corners: &[f32]) -> bool {
        self.input[..corners.len()].copy_from_slice(corners);
        if self.mailbox.as_mut().is_some_and(|m| m.submit(cells)) {
            true
        } else {
            self.disable("mailbox unavailable");
            false
        }
    }

    fn finish(
        &mut self,
        target: &mut [f32],
        first: Result<bool, &'static str>,
        check: bool,
        squeeze: bool,
    ) {
        match first.and_then(|done| if done { Ok(true) } else { self.poll() }) {
            Ok(true) => {}
            Ok(false) => {
                self.late_since = Some(Instant::now());
                TOTALS.lock().late += 1;
                return;
            }
            Err(reason) => {
                self.disable(reason);
                return;
            }
        }
        // SAFETY: the matching reply completed all PUTs. The lane lock
        // excludes another submit while we check or copy the slab.
        let output = unsafe { &*self.output.get() };
        let size = target.len();
        if check {
            if let Some(i) = target
                .iter()
                .zip(output)
                .position(|(a, b)| a.to_bits() != b.to_bits())
            {
                tracing::warn!(
                    "SPE density mismatch at {i}: PPU {:08x}, SPE {:08x}",
                    target[i].to_bits(),
                    output[i].to_bits()
                );
                self.disable("check failed");
                return;
            }
            self.checked[usize::from(squeeze)] = true;
        } else {
            target.copy_from_slice(&output[..size]);
        }
        let mut totals = TOTALS.lock();
        totals.completed += 1;
        totals.ready += u64::from(first == Ok(true));
        if check {
            totals.checked += 1;
            totals.checked_values += size as u64;
            if squeeze {
                totals.squeeze_checked += size as u64;
            }
        } else {
            totals.used_values += size as u64;
            if squeeze {
                totals.squeezed += size as u64;
            }
        }
    }
}

fn interpolate(
    volume: &DensityVolume,
    grid: &DensityVolume,
    corners: &[f32],
    buffer: &mut [f32],
    fill: &Fill<'_>,
    squeeze: bool,
) -> bool {
    let height = volume.size_y;
    if volume.size_x != WIDTH
        || volume.size_z != WIDTH
        || !volume.is_block_step()
        || !height.is_multiple_of(CELL_Y)
        || !(CELL_Y..=MAX_CELLS_Y * CELL_Y).contains(&height)
        || grid.size_x != GRID_X
        || grid.size_z != GRID_X
        || grid.size_y != height / CELL_Y + 1
        || grid.step_block_x != CELL_XZ as i32
        || grid.step_block_z != CELL_XZ as i32
        || grid.step_block_y != CELL_Y as i32
        || grid.min_block_x != volume.min_block_x
        || grid.min_block_y != volume.min_block_y
        || grid.min_block_z != volume.min_block_z
    {
        return false;
    }

    crate::platform::checkpoint();
    let plane = GRID_X * grid.size_y;
    let mut jobs = [const { None }; LANES];
    let mut pending = 0;
    for slot in &QUEUE {
        let Ok(mut lane) = slot.try_lock() else {
            continue;
        };
        if !lane.available() {
            continue;
        }
        let input = &corners[pending * plane..(pending + 2) * plane];
        // Stay clear of single-precision underflow/overflow in the conversions.
        // Real density values are well inside these bounds.
        if !input
            .iter()
            .all(|v| *v == 0.0 || (1e-20..=1e20).contains(&v.abs()))
        {
            break;
        }
        let command = (height / CELL_Y) as u8 | if squeeze { SQUEEZE } else { 0 };
        if lane.submit(command, input) {
            jobs[pending] = Some(lane);
            pending += 1;
        }
    }
    if pending == 0 {
        return false;
    }
    fill(buffer, pending..SLABS);
    // Let both SPEs run while the PPU computes any required references.
    // A missing reply still gets exactly one more poll, with no waiting.
    let mut replies = [(Ok(false), false); LANES];
    for (slab, lane) in jobs.iter().flatten().enumerate() {
        let first = lane.poll();
        let check = first != Ok(true) || lane.verify || !lane.checked[usize::from(squeeze)];
        if check {
            fill(buffer, slab..slab + 1);
        }
        replies[slab] = (first, check);
    }
    let size = WIDTH * CELL_XZ * height;
    for (slab, mut lane) in jobs.into_iter().flatten().enumerate() {
        let (first, check) = replies[slab];
        lane.finish(
            &mut buffer[slab * size..(slab + 1) * size],
            first,
            check,
            squeeze,
        );
    }
    true
}

struct Mode {
    count: usize,
    verify: bool,
    #[cfg(feature = "terrain")]
    extra: crate::terrain::Kernels,
}

fn mode() -> Result<Mode, Box<dyn Error>> {
    let mut text = String::new();
    match File::open("density-mode.txt") {
        Ok(file) => {
            file.take(16).read_to_string(&mut text)?;
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            text.push_str(if cfg!(feature = "terrain") {
                "verify"
            } else {
                "2"
            });
        }
        Err(e) => return Err(e.into()),
    }
    let name = text.trim();
    let count = match name {
        "0" => 0,
        "1" => 1,
        "2" | "verify" => LANES,
        #[cfg(feature = "terrain")]
        "noise" | "blocks" | "both" | "surface" | "five" | "profile" | "climate" | "light"
        | "pack" | "all" | "aquifer" | "six" => LANES,
        _ => return Err("invalid density-mode.txt".into()),
    };
    Ok(Mode {
        count,
        verify: name == "verify",
        #[cfg(feature = "terrain")]
        extra: crate::terrain::Kernels {
            noise: !matches!(name, "0" | "1" | "2" | "blocks"),
            blocks: !matches!(name, "0" | "1" | "2" | "noise"),
            surface: matches!(
                name,
                "surface" | "five" | "profile" | "all" | "verify" | "aquifer" | "six"
            ),
            caves: matches!(
                name,
                "surface" | "profile" | "all" | "verify" | "aquifer" | "six"
            ),
            managed: matches!(name, "six" | "verify"),
            profile: name == "profile",
            aquifer: matches!(name, "aquifer" | "verify"),
            climate: name == "climate",
            light: name == "light",
            pack: name == "pack",
        },
    })
}

fn initialize() -> Result<(), Box<dyn Error>> {
    let mode = mode()?;
    let count = mode.count;
    let verify = mode.verify;
    if count == 0 {
        tracing::info!("SPE density disabled for PPU control");
        return Ok(());
    }
    let requested = count as u32;
    #[cfg(feature = "terrain")]
    let requested = requested + mode.extra.count();
    spu::initialize(6, requested).map_err(|e| e.to_string())?;
    for slot in &QUEUE[..count] {
        let mut lane = slot.lock().unwrap_or_else(|e| e.into_inner());
        match lane.initialize(verify) {
            Ok(()) => TOTALS.lock().active += 1,
            Err(e) => {
                TOTALS.lock().failures += 1;
                tracing::warn!("SPE density lane unavailable ({e})");
            }
        }
    }
    let active = TOTALS.lock().active;
    if active == 0 {
        return Err("no usable lanes".into());
    }
    INTERPOLATE
        .set(interpolate)
        .map_err(|_| "already installed")?;
    tracing::info!("SPE density ready, {active} workers, verify all = {verify}");
    #[cfg(feature = "terrain")]
    mode.extra.start(verify);
    Ok(())
}

pub struct Session;

pub fn start() -> Session {
    #[cfg(feature = "terrain")]
    let _ = pumpkin_util::noise::perlin::spe::CHECKPOINT.set(crate::platform::checkpoint);
    if let Err(e) = initialize() {
        tracing::warn!("SPE density unavailable ({e}), using the PPU");
    }
    Session
}

impl Drop for Session {
    fn drop(&mut self) {
        #[cfg(feature = "terrain")]
        crate::terrain::shutdown();
        for slot in &QUEUE {
            let mut lane = slot.lock().unwrap_or_else(|e| e.into_inner());
            lane.active = false;
            Mailbox::shutdown(&mut lane.mailbox);
        }
    }
}

#[cfg(feature = "terrain")]
pub fn squeeze_counts() -> (u64, u64) {
    let totals = TOTALS.lock();
    (totals.squeezed, totals.squeeze_checked)
}

pub fn status() -> String {
    let Totals {
        active,
        completed,
        ready,
        checked,
        used_values,
        checked_values,
        late,
        failures,
        ..
    } = *TOTALS.lock();
    format!(
        "SPE  {active} workers | {completed} slabs {ready} ready {checked} checked\n\
         SPE  {used_values} used {checked_values} checked | {late} late {failures} failed\n"
    )
}
