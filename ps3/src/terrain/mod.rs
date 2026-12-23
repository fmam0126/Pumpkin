//! The terrain build adds independent raw SPUs to the two density workers.

mod blocks;
mod layout;
mod noise;

use crate::mailbox::{Mailbox, STALLED};
use ps3::spu::DmaBuf;
use pumpkin_util::ps3_metrics::{PlacementProbe, PlacementProfile};
use pumpkin_world::chunk::palette::spe::PACK_INDEXED;
use pumpkin_world::generation::noise::spe::{
    PLACE_BLOCKS, PROFILE_PLACEMENT, RANK_AQUIFER, RANK_TESTED, RANK_USED, SAMPLE_CAVES,
    SAMPLE_CLIMATE, SAMPLE_NOISE, SAMPLE_SURFACE, SCAN_SURFACE,
};
use pumpkin_world::lighting::spe::SCAN_SKY;
use std::{cell::UnsafeCell, fmt::Write, sync::Mutex, time::Instant};

const NOISE_WORKERS: usize = 2;
const NOISE_CODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/noise.spu"));
const BLOCK_CODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/blocks.spu"));
const _: () = assert!(NOISE_CODE.len() <= 0x1000 && BLOCK_CODE.len() <= 0x1000);

pub struct Kernels {
    pub noise: bool,
    pub blocks: bool,
    pub aquifer: bool,
    pub surface: bool,
    pub caves: bool,
    pub profile: bool,
    pub climate: bool,
    pub light: bool,
    pub pack: bool,
}

impl Kernels {
    pub fn count(&self) -> u32 {
        u32::from(self.noise) * NOISE_WORKERS as u32 + u32::from(self.blocks)
    }

    pub fn start(&self, verify: bool) {
        if self.profile {
            let _ = PROFILE_PLACEMENT.set(());
            tracing::info!("PPU block placement profiling enabled");
        }
        if self.noise {
            for slot in &NOISE {
                let mut worker = slot.lock().unwrap_or_else(|e| e.into_inner());
                worker.start(NOISE_CODE, verify);
            }
            if NOISE_STATS.totals.lock().active > 0 {
                let _ = SAMPLE_NOISE.set(noise::sample);
                if self.surface {
                    let _ = SAMPLE_SURFACE.set(noise::surface);
                }
                if self.caves {
                    let _ = SAMPLE_CAVES.set(noise::caves);
                } else if self.climate {
                    let _ = SAMPLE_CLIMATE.set(noise::climate);
                }
            }
        }
        if self.blocks {
            let mut worker = blocks::WORKER.lock().unwrap_or_else(|e| e.into_inner());
            worker.start(BLOCK_CODE, verify);
            if worker.active {
                let _ = PLACE_BLOCKS.set(blocks::place);
                if self.aquifer {
                    let _ = RANK_AQUIFER.set(blocks::can_rank);
                }
                if self.surface {
                    let _ = SCAN_SURFACE.set(blocks::scan);
                }
                if self.light {
                    let _ = SCAN_SKY.set(blocks::sky);
                }
                if self.pack {
                    let _ = PACK_INDEXED.set(blocks::pack);
                }
            }
        }
        tracing::info!(
            "SPE terrain ready, noise {}, blocks {}, verify all = {verify}",
            NOISE_STATS.totals.lock().active,
            BLOCK_STATS.totals.lock().active,
        );
    }
}

#[derive(Clone, Copy)]
struct Totals {
    active: u32,
    used: u64,
    checked: u64,
    sent: u64,
    late: u32,
    failed: u32,
    hits: u64,
    uploads: u64,
}

struct Meter {
    name: &'static str,
    bit: u64,
    totals: spin::Mutex<Totals>,
}

impl Meter {
    const fn new(name: &'static str, index: usize) -> Self {
        Self {
            name,
            bit: 1 << index,
            totals: spin::Mutex::new(Totals {
                active: 0,
                used: 0,
                checked: 0,
                sent: 0,
                late: 0,
                failed: 0,
                hits: 0,
                uploads: 0,
            }),
        }
    }

    fn write(&self, text: &mut String) {
        let Totals {
            active,
            used,
            checked,
            late,
            failed,
            ..
        } = *self.totals.lock();
        let _ = write!(text, "SPE  {}", self.name);
        if self.bit == NOISE_STATS.bit || self.bit == BLOCK_STATS.bit {
            let _ = write!(text, " {active}");
        }
        let _ = writeln!(
            text,
            " | {used} used {checked} chk {late} late {failed} fail"
        );
    }
}

static NOISE_STATS: Meter = Meter::new("noise", 0);
static BLOCK_STATS: Meter = Meter::new("blocks", 1);
static SURFACE_STATS: Meter = Meter::new("surface", 2);
static DEPTH_STATS: Meter = Meter::new("depth", 3);
static TEMP_STATS: Meter = Meter::new("temp", 4);
static HUMID_STATS: Meter = Meter::new("humidity", 5);
static LAND_STATS: Meter = Meter::new("land", 6);
static SKY_STATS: Meter = Meter::new("sky", 7);
// A separate first-result check per cave field, including after a late upload.
static CAVE_STATS: Meter = Meter::new("caves", 13);
static PACK_STATS: [Meter; 5] = [
    Meter::new("pack4", 8),
    Meter::new("pack5", 9),
    Meter::new("pack6", 10),
    Meter::new("pack7", 11),
    Meter::new("pack8", 12),
];

pub fn write_status(text: &mut String, profile: &PlacementProfile) {
    NOISE_STATS.write(text);
    BLOCK_STATS.write(text);
    let surface = *SURFACE_STATS.totals.lock();
    let depth = *DEPTH_STATS.totals.lock();
    let climate = [&TEMP_STATS, &HUMID_STATS, &LAND_STATS].map(|m| *m.totals.lock());
    let _ = writeln!(
        text,
        "SPE  surf {}/{} depth {}/{} | {} late {} fail",
        surface.used,
        surface.checked,
        depth.used,
        depth.checked,
        surface.late + depth.late,
        surface.failed + depth.failed
    );
    if SAMPLE_CLIMATE.get().is_some() {
        let _ = writeln!(
            text,
            "SPE  climate {}/{} used/chk | {} late {} fail",
            climate.iter().map(|t| t.used).sum::<u64>(),
            climate.iter().map(|t| t.checked).sum::<u64>(),
            climate.iter().map(|t| t.late).sum::<u32>(),
            climate.iter().map(|t| t.failed).sum::<u32>()
        );
    } else {
        CAVE_STATS.write(text);
    }
    let noise = *NOISE_STATS.totals.lock();
    let caves = *CAVE_STATS.totals.lock();
    if PROFILE_PLACEMENT.get().is_some() {
        let ns = |p: &PlacementProbe| {
            p.timed
                .elapsed
                .as_nanos()
                .checked_div(u128::from(p.timed.count))
                .unwrap_or_default()
        };
        let _ = writeln!(
            text,
            "PPU  ns/sample solid {} aquifer {} write {}",
            ns(&profile.solid),
            ns(&profile.aquifer),
            ns(&profile.writes)
        );
    } else if SCAN_SKY.get().is_some() || PACK_INDEXED.get().is_some() {
        let sky = *SKY_STATS.totals.lock();
        let pack = PACK_STATS.each_ref().map(|m| *m.totals.lock());
        let _ = writeln!(
            text,
            "SPE  sky {}/{} pack {}/{} | {} late {} fail",
            sky.used,
            sky.checked,
            pack.iter().map(|t| t.used).sum::<u64>(),
            pack.iter().map(|t| t.checked).sum::<u64>(),
            pack.iter().map(|t| t.late).sum::<u32>() + sky.late,
            pack.iter().map(|t| t.failed).sum::<u32>() + sky.failed
        );
    } else {
        // A timely reply can still arrive after the PPU computed some planes.
        let share = |t: &Totals| (t.used * 100).checked_div(t.sent).unwrap_or_default();
        if RANK_AQUIFER.get().is_some() {
            use std::sync::atomic::Ordering;
            let _ = write!(
                text,
                "SPE  aquifer {} used {} chk",
                RANK_USED.load(Ordering::Relaxed),
                RANK_TESTED.load(Ordering::Relaxed)
            );
        } else {
            text.push_str("SPE  samples used/sent");
        }
        let _ = writeln!(text, " | limit {}% caves {}%", share(&noise), share(&caves));
    }
    let _ = writeln!(
        text,
        "SPE  tables hits/uploads | limit {}/{} flat {}/{} caves {}/{}",
        noise.hits,
        noise.uploads,
        surface.hits + climate.iter().map(|t| t.hits).sum::<u64>(),
        surface.uploads + climate.iter().map(|t| t.uploads).sum::<u64>(),
        caves.hits,
        caves.uploads
    );
    // The framebuffer draws the reserved header rows. The TTY also gets
    // individual counts, including on displays with only 18 text rows.
    if PROFILE_PLACEMENT.get().is_some() {
        let _ = writeln!(
            text,
            "PPU  calls/samples solid {}/{} aquifer {}/{} write {}/{}",
            profile.solid.calls,
            profile.solid.timed.count,
            profile.aquifer.calls,
            profile.aquifer.timed.count,
            profile.writes.calls,
            profile.writes.timed.count
        );
    }
    SURFACE_STATS.write(text);
    DEPTH_STATS.write(text);
    TEMP_STATS.write(text);
    HUMID_STATS.write(text);
    LAND_STATS.write(text);
    SKY_STATS.write(text);
    for meter in &PACK_STATS {
        meter.write(text);
    }
}

type NoiseWorker = Worker<noise::Input, { layout::NOISE_OUT }>;
static NOISE: [Mutex<NoiseWorker>; NOISE_WORKERS] =
    [const { Mutex::new(Worker::new(&NOISE_STATS, noise::Input::EMPTY)) }; NOISE_WORKERS];

pub fn shutdown() {
    blocks::WORKER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .shutdown();
    for slot in &NOISE {
        slot.lock().unwrap_or_else(|e| e.into_inner()).shutdown();
    }
}

// Storage is static even if a command times out. No worker ever has direct
// access to a chunk, a returned pool buffer or a generation thread's stack.
struct Worker<T, const N: usize> {
    primary: &'static Meter,
    meter: &'static Meter,
    mailbox: Option<Mailbox>,
    active: bool,
    verify: bool,
    checked: u64,
    check_bit: u64,
    pending: Option<Instant>,
    input: DmaBuf<T>,
    output: DmaBuf<UnsafeCell<[u32; N]>>,
}

impl<T, const N: usize> Worker<T, N> {
    const fn new(meter: &'static Meter, input: T) -> Self {
        Self {
            primary: meter,
            meter,
            mailbox: None,
            active: false,
            verify: false,
            checked: 0,
            check_bit: 0,
            pending: None,
            input: DmaBuf::new(input),
            output: DmaBuf::new(UnsafeCell::new([0; N])),
        }
    }

    fn start(&mut self, code: &[u8], verify: bool) {
        match Mailbox::start(code, self.input.ea(), self.output.ea_mut()) {
            Ok(mailbox) => {
                self.mailbox = Some(mailbox);
                self.active = true;
                self.verify = verify;
                self.meter.totals.lock().active += 1;
            }
            Err(e) => {
                self.meter.totals.lock().failed += 1;
                tracing::warn!("SPE {} unavailable ({e})", self.meter.name);
            }
        }
    }

    fn shutdown(&mut self) {
        self.active = false;
        Mailbox::shutdown(&mut self.mailbox);
    }

    fn disable(&mut self, reason: &str) {
        self.active = false;
        self.primary.totals.lock().active -= 1;
        self.meter.totals.lock().failed += 1;
        tracing::warn!("SPE {} disabled ({reason})", self.meter.name);
    }

    fn poll(&mut self) -> bool {
        // A limit job may already have collected its reply between PPU planes.
        if !self.active || self.pending.is_none() {
            return self.active;
        }
        match self
            .mailbox
            .as_ref()
            .ok_or("missing mailbox")
            .and_then(Mailbox::try_collect)
        {
            Ok(true) => {
                self.pending = None;
                true
            }
            Ok(false) => false,
            Err(reason) => {
                self.disable(reason);
                false
            }
        }
    }

    fn available(&mut self) -> bool {
        if !self.active {
            return false;
        }
        // A previous late reply is discarded. Its buffer cannot be reused
        // until the SPE has completed the PUT and echoed that exact token.
        if let Some(started) = self.pending
            && !self.poll()
        {
            if self.active && started.elapsed() >= STALLED {
                self.disable("stalled");
            }
            return false;
        }
        true
    }

    fn submit(&mut self, arg: u8) -> bool {
        self.submit_as(arg, self.primary)
    }

    fn submit_noise(
        &mut self,
        arg: u8,
        meter: &'static Meter,
        field: usize,
        samples: usize,
    ) -> bool {
        if !self.submit_as(arg, meter) {
            return false;
        }
        self.check_bit <<= field;
        let mut totals = meter.totals.lock();
        totals.sent += samples as u64;
        if arg & layout::REFRESH != 0 {
            // A new permutation set needs its own first usable comparison.
            self.checked &= !self.check_bit;
            totals.uploads += 1;
        } else {
            totals.hits += 1;
        }
        true
    }

    fn submit_as(&mut self, arg: u8, meter: &'static Meter) -> bool {
        self.meter = meter;
        self.check_bit = meter.bit;
        if self.mailbox.as_mut().is_some_and(|m| m.submit(arg)) {
            self.pending = Some(Instant::now());
            return true;
        }
        self.disable("submission failed");
        false
    }

    // False means the caller must compute this band. On a mismatch the
    // checking callback has already computed and retained the PPU values.
    fn finish(&mut self, apply: impl FnOnce(&[u32; N], bool) -> Option<usize>) -> bool {
        if !self.poll() {
            if self.active {
                self.meter.totals.lock().late += 1;
            }
            return false;
        }
        let check = self.verify || self.checked & self.check_bit == 0;
        // SAFETY: the matching token follows all PUTs. The worker lock
        // prevents another command until this callback has returned.
        let output = unsafe { &*self.output.get() };
        let Some(n) = apply(output, check) else {
            self.disable("result mismatch");
            return true;
        };
        if check {
            if n > 0 {
                self.checked |= self.check_bit;
            }
            self.meter.totals.lock().checked += n as u64;
        } else {
            self.meter.totals.lock().used += n as u64;
        }
        true
    }
}
