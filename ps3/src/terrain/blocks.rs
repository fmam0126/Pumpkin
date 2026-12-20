use super::{BLOCK_STATS, DEPTH_STATS, PACK_STATS, SKY_STATS, Worker, layout::*};
use crate::layout::WIDTH;
use pumpkin_world::{
    chunk::palette::{BlockPalette, spe::reference},
    generation::noise::spe::{BlockJob, DEPTH_BITS, Place, VisitStrip},
    generation::proto_chunk::{ProtoChunk, surface_boundary},
    lighting::spe::{self, SkyColumns},
};
use std::sync::Mutex;

#[repr(C)]
pub(super) struct Input {
    header: [u32; HEADER],
    words: [u32; CELLS],
    opacity_resident: bool,
}

pub(super) static WORKER: Mutex<Worker<Input, CELLS>> = Mutex::new(Worker::new(
    &BLOCK_STATS,
    Input {
        header: [0; HEADER],
        words: [0; CELLS],
        opacity_resident: false,
    },
));

pub(super) fn pack(indices: &[u8], bits: u8) -> Option<Box<[i64]>> {
    if indices.len() != BlockPalette::VOLUME || !(4..=8).contains(&bits) {
        return None;
    }
    let mut worker = WORKER.try_lock().ok()?;
    if !worker.available() {
        return None;
    }
    let per_word = 64 / usize::from(bits);
    let prefix = per_word * PACK_WORDS;
    let (begin, end) = indices.split_at(prefix);
    let input = &mut worker.input;
    input.header[..4].fill(per_word as u32);
    input.header[4..8].fill(u32::from(bits));
    // Byte selection for unaligned loads and high/low word interleaving.
    input.header[8..20].copy_from_slice(&[
        0x00010203, 0x04050607, 0x08090a0b, 0x0c0d0e0f, 0x00010203, 0x10111213, 0x04050607,
        0x14151617, 0x08090a0b, 0x18191a1b, 0x0c0d0e0f, 0x1c1d1e1f,
    ]);
    for (dst, bytes) in input.words.iter_mut().zip(begin.as_chunks::<4>().0) {
        *dst = u32::from_be_bytes(*bytes);
    }
    let meter = &PACK_STATS[usize::from(bits - 4)];
    if !worker.submit_as(PACK, meter) {
        return None;
    }
    let mut words = vec![0; indices.len().div_ceil(per_word)].into_boxed_slice();
    let (first, last) = words.split_at_mut(PACK_WORDS);
    reference(end, bits, last);
    if !worker.finish(|out, check| {
        if check {
            reference(begin, bits, first);
        }
        for (dst, &[high, low]) in first.iter_mut().zip(out.as_chunks::<2>().0) {
            let word = (i64::from(high) << 32) | i64::from(low);
            if check {
                if word != *dst {
                    return None;
                }
            } else {
                *dst = word;
            }
        }
        Some(1)
    }) {
        reference(begin, bits, first);
    }
    Some(words)
}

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

/// Pack the top eight states per column. The initial job also uploads a
/// read-only table indexed by the full 16-bit block state ID.
pub(super) fn sky(chunk: &ProtoChunk, heights: &mut dyn FnMut()) -> Option<SkyColumns> {
    const _: () = assert!(SKY_LEVELS == spe::LEVELS);
    let mut eligible = [false; SKY_COLUMNS];
    let pending = WORKER.try_lock().ok().and_then(|mut worker| {
        if !worker.available() {
            return None;
        }
        let input = &mut worker.input;
        let command = if input.opacity_resident {
            SKY
        } else {
            let lut = &mut input.words[SKY_INPUT..SKY_INPUT + OPACITY_BYTES / 4];
            for (i, word) in lut.iter_mut().enumerate() {
                *word =
                    u32::from_be_bytes(std::array::from_fn(|j| spe::opacity((4 * i + j) as u16)));
            }
            input.opacity_resident = true;
            SKY_UPLOAD
        };
        for (i, valid) in eligible.iter_mut().enumerate() {
            let x = (i % WIDTH) as i32;
            let z = (i / WIDTH) as i32;
            let top = chunk.top_block_height_exclusive(x, z) - i32::from(chunk.bottom_y());
            *valid = (SKY_LEVELS as i32..=i32::from(chunk.height())).contains(&top);
            for depth in 0..SKY_LEVELS {
                let raw = if *valid {
                    chunk
                        .get_block_state_raw(x, top - 1 - depth as i32, z)
                        .as_u16()
                } else {
                    u16::MAX
                };
                input.words[depth * SKY_COLUMNS + i] = u32::from(raw);
            }
        }
        worker.submit_as(command, &SKY_STATS).then_some(worker)
    });
    heights();
    let mut worker = pending?;
    let mut columns = [spe::UNRESOLVED; SKY_COLUMNS];
    let mut apply = false;
    worker.finish(|data, check| {
        let mut count = 0;
        for (i, &word) in data[..SKY_COLUMNS].iter().enumerate() {
            if !eligible[i] || word == spe::UNRESOLVED {
                continue;
            }
            if word & 15 != 0
                || (check
                    && !spe::matches_column(chunk, (i % WIDTH) as i32, (i / WIDTH) as i32, word))
            {
                return None;
            }
            columns[i] = word;
            count += 1;
        }
        apply = !check;
        Some(count)
    });
    apply.then_some(columns)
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
