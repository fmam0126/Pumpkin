//! One outstanding DMA job per raw SPE. Zero is reserved for orderly shutdown.

use ps3::spu::{RawSpu, mmio};
use std::{
    error::Error,
    sync::atomic::{Ordering, fence},
    time::{Duration, Instant},
};

const ADDRESSES: usize = 0x1000;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(100);
pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(2);
// Only determines when to retire a stuck worker. No generation thread waits for it.
#[cfg(feature = "density")]
pub const STALLED: Duration = Duration::from_millis(100);
#[cfg(not(feature = "density"))]
pub const JOB_TIMEOUT: Duration = Duration::from_millis(5);

pub struct Mailbox {
    spu: RawSpu,
    token: u32,
}

impl Mailbox {
    pub fn start(kernel: &[u8], input: u64, output: u64) -> Result<Self, Box<dyn Error>> {
        let message = |error: ps3::spu::SpuError| error.to_string();
        let spu = RawSpu::create().map_err(message)?;
        spu.write_ls(0, kernel).map_err(message)?;
        spu.write_ls_u32(ADDRESSES, input.try_into()?)
            .map_err(message)?;
        spu.write_ls_u32(ADDRESSES + 4, output.try_into()?)
            .map_err(message)?;
        spu.run(0);
        Ok(Self { spu, token: 0 })
    }

    fn try_send(&self, token: u32) -> bool {
        if (self.spu.read_mmio(mmio::SPU_MBOX_STAT) >> 8) & 0xff == 0 {
            return false;
        }
        self.spu.write_mmio(mmio::SPU_IN_MBOX, token);
        true
    }

    pub fn submit(&mut self, arg: u8) -> bool {
        let sequence = (self.token >> 8) % 0x00ff_ffff + 1;
        self.token = (sequence << 8) | u32::from(arg);
        // Order cached XDR accesses on both sides of the mailbox handoff.
        fence(Ordering::SeqCst);
        self.try_send(self.token)
    }

    pub fn try_collect(&self) -> Result<bool, &'static str> {
        let Some(reply) = self.spu.try_read_out_mbox() else {
            return Ok(false);
        };
        fence(Ordering::SeqCst);
        if reply != self.token {
            return Err("unexpected reply");
        }
        Ok(true)
    }

    pub fn collect(&self, timeout: Duration) -> Result<(), &'static str> {
        let start = Instant::now();
        while !self.try_collect()? {
            if start.elapsed() >= timeout {
                return Err("no reply");
            }
            std::hint::spin_loop();
        }
        Ok(())
    }

    pub fn shutdown(slot: &mut Option<Self>) {
        let Some(worker) = slot else { return };
        // RunCntl can block in RPCS3 while rdch is waiting for a job.
        if worker.spu.is_running() {
            worker.try_send(0);
            let start = Instant::now();
            while worker.spu.is_running() {
                if start.elapsed() >= SHUTDOWN_TIMEOUT {
                    // Keep the handle and static DMA storage intact until process exit.
                    tracing::warn!("SPE did not stop before shutdown");
                    return;
                }
                std::hint::spin_loop();
            }
        }
        *slot = None;
    }
}
