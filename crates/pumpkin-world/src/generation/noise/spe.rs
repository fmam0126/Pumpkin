//! Optional PS3 generation kernels. All callbacks finish on the generation thread.

use super::{BlockStateSampler, ChunkNoiseGenerator};
use pumpkin_data::{Block, BlockState, BlockStateId};
use pumpkin_util::noise::{
    perlin::{NoiseStack, SmearedPerlinNoise},
    volume::DensityVolume,
};
use std::{ops::Range, sync::OnceLock};

pub struct LimitFields<'a> {
    pub stacks: [&'a NoiseStack<SmearedPerlinNoise>; 2],
    pub volume: &'a DensityVolume,
    pub xz_scale: f64,
    pub y_scale: f64,
}

type SampleNoise = fn(&LimitFields<'_>, [&mut [f32]; 2], &mut dyn FnMut());

/// Evaluate both limit fields and invoke the PPU's main field sampler exactly once.
pub static SAMPLE_NOISE: OnceLock<SampleNoise> = OnceLock::new();

pub struct BlockJob<'a> {
    pub density: &'a [f32],
    pub height: usize,
    pub planes: usize,
    pub default_id: u32,
    pub air_id: u32,
    pub air_from: usize,
}

pub type Place<'a> = dyn FnMut(Range<usize>, Option<(&[u32], bool)>) -> Option<usize> + 'a;
type PlaceBlocks = fn(&BlockJob<'_>, &mut Place<'_>);

/// The PS3 runtime passes bands to the PPU in the original generation order.
pub static PLACE_BLOCKS: OnceLock<PlaceBlocks> = OnceLock::new();

pub(crate) struct Decisions<'a> {
    ids: &'a [u32],
    start: usize,
    verify: bool,
    mismatch: bool,
}

impl Decisions<'_> {
    #[inline]
    pub(crate) fn select(
        &mut self,
        index: usize,
        default: &'static BlockState,
        sample: impl FnOnce() -> &'static BlockState,
    ) -> &'static BlockState {
        let id = self.ids[index - self.start];
        if id == u32::MAX {
            return sample();
        }
        let selected = if id == u32::from(BlockStateId::AIR.as_u16()) {
            Block::AIR.default_state
        } else {
            default
        };
        if self.verify {
            let expected = sample();
            self.mismatch |= expected.id != selected.id;
            expected
        } else {
            selected
        }
    }
}

pub(crate) fn place_blocks<'a>(
    sampler: &mut ChunkNoiseGenerator<'a>,
    density: &[f32],
    default: &'static BlockState,
    mut place: impl FnMut(&mut ChunkNoiseGenerator<'a>, Range<usize>, Option<&mut Decisions<'_>>),
) {
    let volume = *sampler.volume();
    let Some(run) = PLACE_BLOCKS.get().filter(|_| {
        volume.is_block_step()
            && volume.size_x == super::CHUNK_DIM as usize
            && volume.size_z == super::CHUNK_DIM as usize
    }) else {
        return place(sampler, 0..volume.size_z, None);
    };

    // Let the first plane establish the height estimate at the usual point.
    // With no estimate yet the SPE can still place ordinary solid blocks.
    place(sampler, 0..1, None);
    let [BlockStateSampler::Aquifer(aquifer)] = &*sampler.state_sampler.samplers else {
        return place(sampler, 1..volume.size_z, None);
    };
    let air_from = aquifer.air_from().map_or(volume.size_y, |y| {
        y.saturating_sub(volume.min_block_y)
            .clamp(0, volume.size_y as i32) as usize
    });
    let job = BlockJob {
        density,
        height: volume.size_y,
        planes: volume.size_z,
        default_id: u32::from(default.id.as_u16()),
        air_id: u32::from(BlockStateId::AIR.as_u16()),
        air_from,
    };
    run(&job, &mut |planes, data| {
        let Some((ids, verify)) = data else {
            place(sampler, planes, None);
            return Some(0);
        };
        // World writes update heightmaps and emitters. Check the entire band
        // before the first write so no part of a malformed reply is committed.
        let mut count = 0;
        for &id in ids {
            if id == u32::MAX {
                continue;
            }
            if id != job.default_id && id != job.air_id {
                place(sampler, planes, None);
                return None;
            }
            count += 1;
        }
        let mut band = Decisions {
            ids,
            start: planes.start * volume.size_x * volume.size_y,
            verify,
            mismatch: false,
        };
        place(sampler, planes, Some(&mut band));
        (!band.mismatch).then_some(count)
    });
}
