//! One outstanding DMA job per SPE. Zero is reserved for orderly shutdown.

#[cfg(feature = "terrain")]
mod managed;

use ps3::spu::{RawSpu, mmio};
use std::{
    error::Error,
    sync::atomic::{Ordering, fence},
    time::{Duration, Instant},
};

const ADDRESSES: usize = 0x1000;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(100);
pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(not(feature = "density"))]
pub const JOB_TIMEOUT: Duration = Duration::from_millis(5);

// Called only after the PPU has replaced a late result and its exact token
// is still missing. Keep the DMA buffers reserved without blocking generation.
#[cfg(feature = "density")]
pub fn stalled(since: Instant, recheck: impl FnOnce()) -> bool {
    const RECHECK_AFTER: Duration = Duration::from_millis(100);
    const RETIRE_AFTER: Duration = Duration::from_secs(2);
    let elapsed = since.elapsed();
    if elapsed >= RECHECK_AFTER {
        recheck();
    }
    elapsed >= RETIRE_AFTER
}

enum Transport {
    Raw(RawSpu),
    #[cfg(feature = "terrain")]
    Managed(managed::Group),
}

pub struct Mailbox {
    spu: Transport,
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
        Ok(Self {
            spu: Transport::Raw(spu),
            token: 0,
        })
    }

    #[cfg(feature = "terrain")]
    pub fn start_managed(kernel: &[u8], input: u64, output: u64) -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            spu: Transport::Managed(managed::Group::start(kernel, input, output)?),
            token: 0,
        })
    }

    fn try_send(&self, token: u32) -> bool {
        match &self.spu {
            Transport::Raw(spu) => {
                if (spu.read_mmio(mmio::SPU_MBOX_STAT) >> 8) & 0xff == 0 {
                    return false;
                }
                spu.write_mmio(mmio::SPU_IN_MBOX, token);
                true
            }
            #[cfg(feature = "terrain")]
            Transport::Managed(group) => group.submit(token),
        }
    }

    pub fn submit(&mut self, arg: u8) -> bool {
        let sequence = (self.token >> 8) % 0x00ff_ffff + 1;
        self.token = (sequence << 8) | u32::from(arg);
        // Order cached XDR accesses on both sides of the mailbox handoff.
        fence(Ordering::SeqCst);
        self.try_send(self.token)
    }

    pub fn try_collect(&self) -> Result<bool, &'static str> {
        let reply = match &self.spu {
            Transport::Raw(spu) => spu.try_read_out_mbox(),
            #[cfg(feature = "terrain")]
            Transport::Managed(group) => group.reply(),
        };
        let Some(reply) = reply else {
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
            if timeout == STARTUP_TIMEOUT {
                std::thread::yield_now();
            } else {
                std::hint::spin_loop();
            }
        }
        Ok(())
    }

    pub fn shutdown(slot: &mut Option<Self>) {
        let Some(worker) = slot else { return };
        match &worker.spu {
            // RunCntl can block in RPCS3 while rdch is waiting for a job.
            Transport::Raw(spu) if spu.is_running() => {
                worker.try_send(0);
                let start = Instant::now();
                while spu.is_running() {
                    if start.elapsed() >= SHUTDOWN_TIMEOUT {
                        // Keep the handle and static DMA storage intact until process exit.
                        tracing::warn!("SPE did not stop before shutdown");
                        return;
                    }
                    std::hint::spin_loop();
                }
            }
            Transport::Raw(_) => {}
            #[cfg(feature = "terrain")]
            Transport::Managed(group) => group.shutdown(),
        }
        *slot = None;
    }
}
