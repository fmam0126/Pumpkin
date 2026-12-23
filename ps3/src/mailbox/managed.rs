//! LV2 allows five raw SPEs. The additional cave worker runs in a normal
//! one-thread group and publishes its token by DMA after the result PUT.

use super::{ADDRESSES, STARTUP_TIMEOUT};
use ps3::{
    spu::DmaBuf,
    sys::{error::CELL_OK, syscalls::raw},
};
use std::{
    error::Error,
    sync::atomic::{AtomicU32, Ordering, fence},
    time::Instant,
};

const PRIORITY: i32 = 100;
// The only managed worker lives for the server session. Even if LV2 cannot
// stop it at shutdown the completion word and both data buffers stay mapped.
static REPLY: DmaBuf<AtomicU32> = DmaBuf::new(AtomicU32::new(0));

pub(super) struct Group {
    group: u32,
    thread: u32,
}

impl Group {
    pub fn start(kernel: &[u8], input: u64, output: u64) -> Result<Self, Box<dyn Error>> {
        // On the Slim, LV2 left the loader in local store when the COPY
        // source was on the PPU stack. Keep it in aligned heap memory.
        let mut bytes = Box::new(DmaBuf::new([0u8; ADDRESSES + 128]));
        bytes[..kernel.len()].copy_from_slice(kernel);
        for (word, ea) in
            bytes[ADDRESSES..]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip([input, output, REPLY.ea()])
        {
            word.copy_from_slice(&u32::try_from(ea)?.to_be_bytes());
        }
        let segment = raw::SysSpuSegment {
            kind: raw::SYS_SPU_SEGMENT_TYPE_COPY,
            local_storage_addr: 0,
            size: bytes.len() as i32,
            source: raw::SysSpuSegmentSource {
                address: bytes.ea().try_into()?,
            },
        };
        let image = raw::SysSpuImage {
            kind: raw::SYS_SPU_IMAGE_TYPE_USER,
            entry_point: 0,
            segments_addr: (&raw const segment as usize).try_into()?,
            segment_count: 1,
        };
        let group_attr = raw::SysSpuThreadGroupAttribute {
            name_len: 0,
            name_addr: 0,
            kind: raw::SYS_SPU_THREAD_GROUP_TYPE_NORMAL,
            memory_container: 0,
        };
        let thread_attr = raw::SysSpuThreadAttribute {
            name_addr: 0,
            name_len: 0,
            option: raw::SYS_SPU_THREAD_OPTION_NONE,
        };
        let mut worker = Self {
            group: 0,
            thread: 0,
        };
        REPLY.store(0, Ordering::Relaxed);
        // SAFETY: The COPY segment and its backing memory stay live through
        // the startup handshake. This group is never restarted.
        unsafe {
            let rc = raw::sys_spu_thread_group_create(&mut worker.group, 1, PRIORITY, &group_attr);
            if rc != CELL_OK {
                return Err(format!("group create {rc:#x}").into());
            }
            let rc = raw::sys_spu_thread_initialize(
                &mut worker.thread,
                worker.group,
                0,
                &image,
                &thread_attr,
                &raw::SysSpuThreadArgument::default(),
            );
            if rc != CELL_OK {
                worker.destroy();
                return Err(format!("thread init {rc:#x}").into());
            }
            let rc = raw::sys_spu_thread_group_start(worker.group);
            if rc != CELL_OK {
                worker.destroy();
                return Err(format!("group start {rc:#x}").into());
            }
        }
        let start = Instant::now();
        loop {
            if let Some(token) = worker.reply() {
                if token == 1 {
                    return Ok(worker);
                }
                worker.shutdown();
                return Err("unexpected managed worker handshake".into());
            }
            if start.elapsed() >= STARTUP_TIMEOUT {
                worker.shutdown();
                return Err("no managed worker handshake".into());
            }
            std::thread::yield_now();
        }
    }

    pub fn submit(&self, token: u32) -> bool {
        // The previous token must have been collected before a new request.
        REPLY.store(0, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        unsafe { raw::sys_spu_thread_write_spu_mb(self.thread, token) == CELL_OK }
    }

    pub fn reply(&self) -> Option<u32> {
        let word = REPLY.load(Ordering::Acquire);
        (word != 0).then_some(word)
    }

    fn destroy(&self) {
        let rc = unsafe { raw::sys_spu_thread_group_destroy(self.group) };
        if rc != CELL_OK {
            tracing::warn!("SPE cave group destroy failed ({rc:#x})");
        }
    }

    pub fn shutdown(&self) {
        let rc = unsafe { raw::sys_spu_thread_group_terminate(self.group, 0) };
        if rc != CELL_OK {
            tracing::warn!("SPE cave group stop failed ({rc:#x})");
        }
        self.destroy();
    }
}
