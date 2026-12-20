use super::{BLOCK_STATS, DEPTH_STATS, Worker, layout::*};
use crate::layout::WIDTH;
use pumpkin_world::{
    generation::noise::spe::{BlockJob, DEPTH_BITS, Place, VisitStrip},
    generation::proto_chunk::{ProtoChunk, surface_boundary},
};
use std::sync::Mutex;

#[repr(C)]
pub(super) struct Input {
    header: [u32; HEADER],
    words: [u32; CELLS],
}

pub(super) static WORKER: Mutex<Worker<Input, CELLS>> = Mutex::new(Worker::new(
    &BLOCK_STATS,
    Input {
        header: [0; HEADER],
        words: [0; CELLS],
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
        for (word, value) in input
            .words
            .iter_mut()
            .zip(&job.density[offset..offset + len])
        {
            *word = value.to_bits();
        }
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

pub(super) fn scan(chunk: &mut ProtoChunk, visit: &mut VisitStrip<'_>) {
    const _: () = assert!(FIELD_BITS as u32 == DEPTH_BITS && WIDTH.is_multiple_of(2));
    let height = usize::from(chunk.height());
    let len = WIDTH * height;
    for x in (0..WIDTH as i32).step_by(2) {
        let job = WORKER.try_lock().ok().and_then(|mut worker| {
            ((ROW_UNIT..=MAX_HEIGHT).contains(&height)
                && height.is_multiple_of(ROW_UNIT)
                && worker.available())
            .then_some(worker)
        });
        let Some(mut worker) = job else {
            visit(chunk, x, None);
            visit(chunk, x + 1, None);
            continue;
        };
        for (y, row) in worker.input.words[..len]
            .as_chunks_mut::<WIDTH>()
            .0
            .iter_mut()
            .enumerate()
        {
            for (z, word) in row.iter_mut().enumerate() {
                let id = chunk.get_block_state_raw(x + 1, y as i32, z as i32);
                let state = id.to_state();
                *word = if state.is_air() {
                    0
                } else if state.is_liquid() {
                    LIQUID
                } else {
                    SOLID
                };
                if surface_boundary(id) {
                    *word |= BOUNDARY;
                }
            }
        }
        let sent = worker.submit_as(SCAN | (height / ROW_UNIT) as u8, &DEPTH_STATS);
        visit(chunk, x, None);
        if !sent
            || !worker.finish(|out, check| {
                let words = &out[..len];
                if !check
                    && words.iter().any(|&word| {
                        const MASK: u32 = (1 << DEPTH_BITS) - 1;
                        word != 0
                            && (!(1..=height as u32).contains(&(word & MASK))
                                || (word >> DEPTH_BITS) & MASK > height as u32
                                || word >> (2 * DEPTH_BITS) > height as u32)
                    })
                {
                    visit(chunk, x + 1, None);
                    return None;
                }
                visit(chunk, x + 1, Some((words, check))).then_some(WIDTH)
            })
        {
            drop(worker);
            visit(chunk, x + 1, None);
        }
    }
}
