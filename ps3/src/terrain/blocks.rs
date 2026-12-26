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
    table_resident: bool,
}

impl Input {
    fn prepare_table(&mut self) {
        if self.table_resident {
            return;
        }
        let lut = &mut self.words[STATE_OFFSET..STATE_OFFSET + STATE_BYTES / 4];
        for (i, word) in lut.iter_mut().enumerate() {
            *word = u32::from_be_bytes(std::array::from_fn(|j| {
                let Some((id, opacity)) = spe::state_with_opacity((4 * i + j) as u16) else {
                    return u8::MAX;
                };
                let state = id.to_state();
                let mut flags = if state.is_air() {
                    0
                } else if state.is_liquid() {
                    LIQUID
                } else {
                    SOLID
                };
                if surface_boundary(id) {
                    flags |= BOUNDARY;
                }
                ((flags as u8) << STATE_SHIFT) | (opacity & OPACITY_MASK)
            }));
        }
        self.table_resident = true;
    }
}

pub(super) static WORKER: Mutex<Worker<Input, CELLS>> = Mutex::new(Worker::new(
    &BLOCK_STATS,
    Input {
        header: [0; HEADER],
        words: [0; CELLS],
        table_resident: false,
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

pub(super) fn can_rank(height: usize, points: usize) -> bool {
    let vectors = COLUMNS + height / 4 + points;
    height.is_multiple_of(ROW_UNIT)
        && (ROW_UNIT..=MAX_HEIGHT).contains(&height)
        && vectors * 16 <= 16 * 1024
        && COLUMNS * height + vectors * 4 <= CELLS
        && WORKER.try_lock().is_ok_and(|mut worker| worker.available())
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
        crate::platform::checkpoint();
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
        // Zero disables the optional DMA, including tall worlds with a full input buffer.
        input.header[12] = 0;
        if let Some(grid) = &job.grid {
            let begin = start * WIDTH;
            // Send only this band's columns. Layer offsets and aquifer points are shared.
            let rest = &grid.data[WIDTH * WIDTH..];
            let size = COLUMNS + rest.len();
            debug_assert!(size * 16 <= 16 * 1024 && len + size * 4 <= CELLS);
            let target = &mut input.words[len..len + size * 4];
            target[..4 * COLUMNS].copy_from_slice(grid.data[begin..begin + COLUMNS].as_flattened());
            target[4 * COLUMNS..].copy_from_slice(rest.as_flattened());
            input.header[12..16].copy_from_slice(&[
                ((HEADER + len) * 4) as u32,
                (size * 16) as u32,
                grid.z_stride * 16,
                grid.x_stride * 16,
            ]);
            input.header[16..20].fill(grid.bottom as u32);
            input.header[20..24].fill(((COLUMNS + height / 4) * 16) as u32);
        }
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
        if !worker.finish_generation(|out, check| fill(start..end, Some((&out[..len], check)))) {
            drop(worker);
            fill(start..end, None);
        }
    }
}

/// Pack the top eight states per column.
pub(super) fn sky(chunk: &ProtoChunk, heights: &mut dyn FnMut()) -> Option<SkyColumns> {
    const _: () = assert!(SKY_LEVELS == spe::LEVELS);
    let mut eligible = [false; SKY_COLUMNS];
    let pending = WORKER.try_lock().ok().and_then(|mut worker| {
        if !worker.available() {
            return None;
        }
        let input = &mut worker.input;
        input.prepare_table();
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
        worker.submit_as(SKY, &SKY_STATS).then_some(worker)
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
    for x in (0..WIDTH as i32).step_by(2) {
        crate::platform::checkpoint();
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
        // Include the PPU's first visit at the exclusive top. The skipped
        // rows above this strip contain only air.
        let bottom = i32::from(chunk.bottom_y());
        let height = (0..WIDTH as i32)
            .map(|z| chunk.top_block_height_exclusive(x + 1, z) + 1 - bottom)
            .max()
            .unwrap_or_default()
            .clamp(1, height as i32) as usize;
        let height = height.next_multiple_of(ROW_UNIT);
        let len = WIDTH * height;
        worker.input.prepare_table();
        for (y, row) in worker.input.words[..len]
            .as_chunks_mut::<WIDTH>()
            .0
            .iter_mut()
            .enumerate()
        {
            for (z, word) in row.iter_mut().enumerate() {
                let id = chunk.get_block_state_raw(x + 1, y as i32, z as i32);
                *word = u32::from(id.as_u16());
            }
        }
        let sent = worker.submit_as(SCAN | (height / ROW_UNIT) as u8, &DEPTH_STATS);
        visit(chunk, x, None);
        if !sent
            || !worker.finish_generation(|out, check| {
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
