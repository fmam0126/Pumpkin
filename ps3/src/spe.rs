//! One raw SPE packs indexed Java block sections. At most one transfer is in flight.

use ps3::spu::{self, DmaBuf, RawSpu, mmio, spu_program};
use pumpkin_world::chunk::palette::{
    BlockPalette,
    spe::{PACK_4BIT, PackedSection},
};
use std::{
    error::Error,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering, fence},
    },
    time::{Duration, Instant},
};

// The local-store layout and transfer sizes below are fixed by this kernel.
const _: () = assert!(BlockPalette::VOLUME == 4096 && size_of::<PackedSection>() == 2048);
const ADDRESSES: usize = 0x1000;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(2);
const JOB_TIMEOUT: Duration = Duration::from_millis(5);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(100);

const KERNEL: &[u8] = &spu_program! {
    lqa     r3, 0x1000;             // PPU input/output addresses
    rotqbyi r4, r3, 4;
    il      r5, 0;                  // high address and DMA tag
    il      r6, 1;                  // tag mask
    il      r7, 0x40;               // GET
    il      r8, 0x20;               // PUT
    il      r9, 0x2000;             // local input
    il      r10, 0x3000;            // local output
    il      r11, 4096;
    il      r12, 2048;
    lqa     r13, order;

job:
    rdch    r14, SPU_RdInMbox;
    brz     r14, shutdown;
    mfc_dma r9, r5, r3, r11, r5, r7;
    mfc_wait_tag r6, r15;
    mov     r16, r9;
    mov     r17, r10;
    il      r18, 128;              // 32 indices per iteration

pack:
    lqd     r19, 0(r16);
    lqd     r20, 16(r16);
    ai      r16, r16, 32;
    ai      r18, r18, -1;
    // Each byte is 0..15, so the word shifts cannot carry between bytes.
    shli    r21, r19, 4;
    shli    r22, r20, 4;
    rotqbyi r21, r21, 1;
    rotqbyi r22, r22, 1;
    or      r19, r19, r21;
    or      r20, r20, r22;
    shufb   r23, r19, r20, r13;
    stqd    r23, 0(r17);
    ai      r17, r17, 16;
    brnz    r18, pack;

    sync;
    mfc_dma r10, r5, r4, r12, r5, r8;
    mfc_wait_tag r6, r15;
    wrch    SPU_WrOutMbox, r14;
    br      job;

shutdown:
    stop    0x2000;

    // Take even bytes in reverse order per big-endian long, lowest nibble first.
    align_16;
order:
    emit_raw 0x0e0c0a08;
    emit_raw 0x06040200;
    emit_raw 0x1e1c1a18;
    emit_raw 0x16141210;
};

struct Worker {
    spu: Option<RawSpu>,
    token: u32,
    input: DmaBuf<[u8; BlockPalette::VOLUME]>,
    output: DmaBuf<PackedSection>,
}

// DMA never points into a chunk, a packet, or the stack. Even after a timeout
// these buffers stay mapped and are never reused by another job.
static WORKER: Mutex<Worker> = Mutex::new(Worker {
    spu: None,
    token: 0,
    input: DmaBuf::new([0; BlockPalette::VOLUME]),
    output: DmaBuf::new([0; BlockPalette::VOLUME / 16]),
});
static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct Totals {
    jobs: u32,
    elapsed: Duration,
    fallbacks: u32,
}

// The display can copy a consistent sample without contending for the worker.
static TOTALS: spin::Mutex<Totals> = spin::Mutex::new(Totals {
    jobs: 0,
    elapsed: Duration::ZERO,
    fallbacks: 0,
});

fn try_send(spu: &RawSpu, token: u32) -> bool {
    if (spu.read_mmio(mmio::SPU_MBOX_STAT) >> 8) & 0xff == 0 {
        return false;
    }
    spu.write_mmio(mmio::SPU_IN_MBOX, token);
    true
}

impl Worker {
    fn initialize(&mut self) -> Result<(), Box<dyn Error>> {
        // Count eligible PPU fallbacks even if the SPE fails its startup checks.
        PACK_4BIT
            .set(pack)
            .map_err(|_| "encoder already installed")?;
        let message = |error: spu::SpuError| error.to_string();
        spu::initialize(6, 1).map_err(message)?;
        let spu = RawSpu::create().map_err(message)?;
        spu.write_ls(0, KERNEL).map_err(message)?;
        spu.write_ls_u32(ADDRESSES, self.input.ea().try_into()?)
            .map_err(message)?;
        spu.write_ls_u32(ADDRESSES + 4, self.output.ea_mut().try_into()?)
            .map_err(message)?;
        spu.run(0);
        self.spu = Some(spu);

        // Two complementary patterns exercise every nibble and catch stale DMA.
        for mask in [0, -1] {
            let words: PackedSection =
                std::array::from_fn(|i| 0x0123_4567_89ab_cdef ^ i as i64 ^ mask);
            let indices: [u8; BlockPalette::VOLUME] =
                std::array::from_fn(|i| ((words[i / 16] >> (4 * (i % 16))) & 15) as u8);
            let result = self
                .dispatch(&indices, STARTUP_TIMEOUT)
                .ok_or("no response")?;
            if *result != words {
                return Err("incorrect packed data".into());
            }
        }
        Ok(())
    }

    fn dispatch(&mut self, indices: &[u8], timeout: Duration) -> Option<Box<PackedSection>> {
        let spu = self.spu.as_ref()?;
        self.input.copy_from_slice(indices);
        self.token = self.token.wrapping_add(1).max(1);
        // Order cached XDR accesses on both sides of the mailbox handoff.
        fence(Ordering::SeqCst);
        if !try_send(spu, self.token) {
            return None;
        }
        let start = Instant::now();
        loop {
            if let Some(reply) = spu.try_read_out_mbox() {
                if reply != self.token {
                    return None;
                }
                fence(Ordering::SeqCst);
                return Some(Box::new(self.output.read_volatile()));
            }
            if start.elapsed() >= timeout {
                return None;
            }
            std::hint::spin_loop();
        }
    }
}

fn pack(indices: &[u8]) -> Option<Box<PackedSection>> {
    if let Ok(mut worker) = WORKER.try_lock()
        && ACTIVE.load(Ordering::Relaxed)
    {
        let start = Instant::now();
        if let Some(result) = worker.dispatch(indices, JOB_TIMEOUT) {
            let elapsed = start.elapsed();
            let mut totals = TOTALS.lock();
            totals.jobs += 1;
            totals.elapsed += elapsed;
            return Some(result);
        }
        ACTIVE.store(false, Ordering::Relaxed);
        drop(worker);
        tracing::warn!("SPE did not complete a section, using the PPU");
    }
    TOTALS.lock().fallbacks += 1;
    None
}

pub struct Session;

pub fn start() -> Session {
    let mut worker = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    match worker.initialize() {
        Ok(()) => {
            ACTIVE.store(true, Ordering::Relaxed);
            tracing::info!("SPE passed both 4-bit palette checks");
        }
        Err(error) => {
            tracing::warn!("SPE unavailable ({error}), using the PPU");
        }
    }
    Session
}

impl Drop for Session {
    fn drop(&mut self) {
        let mut worker = WORKER.lock().unwrap_or_else(|e| e.into_inner());
        ACTIVE.store(false, Ordering::Relaxed);
        let Some(spu) = &worker.spu else { return };
        // Stopping via RunCntl can block in RPCS3 while the SPE waits on rdch.
        // Wake it with a reserved token and let the kernel stop itself.
        if spu.is_running() {
            try_send(spu, 0);
            let start = Instant::now();
            while spu.is_running() {
                if start.elapsed() >= SHUTDOWN_TIMEOUT {
                    // Leave the handle and DMA storage intact until process exit.
                    tracing::warn!("SPE did not stop before shutdown");
                    return;
                }
                std::hint::spin_loop();
            }
        }
        worker.spu = None;
    }
}

pub fn status() -> String {
    let state = if ACTIVE.load(Ordering::Relaxed) {
        "on"
    } else {
        "off"
    };
    let Totals {
        jobs,
        elapsed,
        fallbacks,
    } = *TOTALS.lock();
    let us = elapsed.checked_div(jobs).unwrap_or_default().as_micros();
    format!("SPE  {state} | {jobs} sections avg {us} us | {fallbacks} fallbacks\n")
}
