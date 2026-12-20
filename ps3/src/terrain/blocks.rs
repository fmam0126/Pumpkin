use super::{BLOCK_STATS, Worker, layout::*};
use crate::layout::WIDTH;
use pumpkin_world::generation::noise::spe::{BlockJob, Place};
use std::sync::Mutex;

#[repr(C)]
pub(super) struct Input {
    header: [u32; HEADER],
    density: [f32; CELLS],
}

pub(super) static WORKER: Mutex<Worker<Input, CELLS>> = Mutex::new(Worker::new(
    &BLOCK_STATS,
    Input {
        header: [0; HEADER],
        density: [0.0; CELLS],
    },
));

pub(super) fn place(job: &BlockJob<'_>, fill: &mut Place<'_>) {
    // The caller has already placed plane zero to populate the aquifer
    // cache. Each of the three remaining groups starts with one PPU plane.
    let height = job.height;
    const GROUP: usize = BLOCK_PLANES + 1;
    const _: () = assert!((WIDTH - 1).is_multiple_of(GROUP));
    if !height.is_multiple_of(ROW_UNIT)
        || !(ROW_UNIT..=MAX_HEIGHT).contains(&height)
        || job.planes != WIDTH
        || job.density.len() != WIDTH * WIDTH * height
    {
        fill(1..job.planes, None);
        return;
    }
    let len = COLUMNS * height;
    for first in (1..WIDTH).step_by(GROUP) {
        let end = first + GROUP;
        let start = first + 1;
        let offset = start * WIDTH * height;
        let Ok(mut worker) = WORKER.try_lock() else {
            fill(first..end, None);
            continue;
        };
        if !worker.available() {
            drop(worker);
            fill(first..end, None);
            continue;
        }
        let input = &mut worker.input;
        input.header[..4].fill(job.default_id);
        input.header[4..8].fill(job.air_id);
        input.header[8..12].fill(job.air_from as u32);
        input.density[..len].copy_from_slice(&job.density[offset..offset + len]);
        if !worker.submit((height / ROW_UNIT) as u8) {
            drop(worker);
            fill(first..end, None);
            continue;
        }
        fill(first..start, None);
        if !worker.finish(|out, check| fill(start..end, Some((&out[..len], check)))) {
            drop(worker);
            fill(start..end, None);
        }
    }
}
