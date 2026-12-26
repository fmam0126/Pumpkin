//! Optional PS3 generation kernels. All callbacks finish on the generation thread.

use super::{
    BlockStateSampler, ChunkNoiseGenerator, aquifer_sampler::AquiferSampler,
    perlin::DoublePerlinNoiseSampler, router::density_volume::DensityBuffer,
};
use crate::generation::proto_chunk::ProtoChunk;
use pumpkin_data::{Block, BlockState, BlockStateId, chunk::DoublePerlinNoiseParameters as Params};
pub(crate) use pumpkin_util::noise::perlin::spe::checkpoint;
use pumpkin_util::noise::{
    perlin::{NoiseStack, SmearedPerlinNoise},
    volume::DensityVolume,
};
use std::{
    ops::Range,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

pub struct BlendedField<'a> {
    pub stack: &'a NoiseStack<SmearedPerlinNoise>,
    pub xz_scale: f64,
    pub y_scale: f64,
}

type SampleNoise = fn(&DensityVolume, [BlendedField<'_>; 3], [&mut [f32]; 3]);

/// Evaluate the two limits and the main field. The PPU still blends them in order.
pub static SAMPLE_NOISE: OnceLock<SampleNoise> = OnceLock::new();

pub struct CaveGrid<'a> {
    pub sampler: &'a DoublePerlinNoiseSampler,
    pub volume: &'a DensityVolume,
    pub xz_scale: f64,
    pub y_scale: f64,
    pub field: usize,
    pub ore: bool,
    pub first_page: usize,
    pub pages: usize,
}

type SampleCaves = fn(&CaveGrid<'_>, &mut [f32]) -> bool;
pub static SAMPLE_CAVES: OnceLock<SampleCaves> = OnceLock::new();

type SampleBranches = fn(&[CaveGrid<'_>], &mut [DensityBuffer]) -> bool;
/// Batch only the cave fields requested by this interval selector.
pub static SAMPLE_BRANCHES: OnceLock<SampleBranches> = OnceLock::new();

// Each nonzero octave contributes one layer from each half of NormalNoise.
// Different scales of the same field share permutations, never coordinates.
const CAVE_PAGES: [Option<(usize, usize, usize, bool)>; Params::COUNT] = {
    let caves = [
        Params::CAVE_CHEESE,
        Params::CAVE_ENTRANCE,
        Params::CAVE_LAYER,
        Params::SPAGHETTI_2D,
        Params::SPAGHETTI_2D_MODULATOR,
        Params::SPAGHETTI_2D_THICKNESS,
        Params::SPAGHETTI_3D_1,
        Params::SPAGHETTI_3D_2,
        Params::SPAGHETTI_3D_RARITY,
        Params::SPAGHETTI_3D_THICKNESS,
        Params::SPAGHETTI_ROUGHNESS,
        Params::SPAGHETTI_ROUGHNESS_MODULATOR,
        Params::PILLAR,
        Params::PILLAR_RARENESS,
        Params::PILLAR_THICKNESS,
        Params::NOODLE,
        Params::NOODLE_RIDGE_A,
        Params::NOODLE_RIDGE_B,
        Params::NOODLE_THICKNESS,
    ];
    let veins = [
        Params::ORE_VEININESS,
        Params::ORE_VEIN_A,
        Params::ORE_VEIN_B,
    ];
    let mut slots = [None; Params::COUNT];
    let mut first = 0;
    let mut i = 0;
    while i < caves.len() + veins.len() {
        let ore = i >= caves.len();
        let params = if ore {
            &veins[i - caves.len()]
        } else {
            &caves[i]
        };
        let mut pages = 0;
        let mut octave = 0;
        while octave < params.amplitudes.len() {
            if params.amplitudes[octave] != 0.0 {
                pages += 2;
            }
            octave += 1;
        }
        slots[params.id] = Some((i, first, pages, ore));
        first += pages;
        i += 1;
    }
    slots
};

pub(crate) fn cave_grid<'a>(
    data: &pumpkin_data::noise_router::NoiseData,
    sampler: &'a DoublePerlinNoiseSampler,
    volume: &'a DensityVolume,
) -> Option<CaveGrid<'a>> {
    let (field, first_page, pages, ore) = CAVE_PAGES[data.noise_id.id]?;
    Some(CaveGrid {
        sampler,
        volume,
        xz_scale: data.xz_scale,
        y_scale: data.y_scale,
        field,
        ore,
        first_page,
        pages,
    })
}

pub const SIDE: usize = super::CHUNK_DIM as usize;
pub type SurfaceNoise = [f32; SIDE * SIDE];
type SampleSurface = fn(&DoublePerlinNoiseSampler, i32, i32) -> Option<SurfaceNoise>;

/// Column inputs only. Randomness and material evaluation remain in their original order.
pub static SAMPLE_SURFACE: OnceLock<SampleSurface> = OnceLock::new();

#[derive(Clone, Copy)]
pub enum ClimateField {
    Temperature,
    Humidity,
    Continentalness,
}

pub struct ClimateBatch<'a> {
    pub field: ClimateField,
    pub sampler: &'a DoublePerlinNoiseSampler,
    pub x: [f64; SIDE],
    pub z: [f64; SIDE],
}

type SampleClimate = fn(ClimateBatch<'_>, &mut [f32]) -> bool;
pub static SAMPLE_CLIMATE: OnceLock<SampleClimate> = OnceLock::new();

pub const DEPTH_BITS: u32 = 10;
pub type VisitStrip<'a> = dyn FnMut(&mut ProtoChunk, i32, Option<(&[u32], bool)>) -> bool + 'a;
type ScanSurface = fn(&mut ProtoChunk, &mut VisitStrip<'_>);

/// One strip spans every Z at a single X. Zero marks air or liquid.
pub static SCAN_SURFACE: OnceLock<ScanSurface> = OnceLock::new();

pub(crate) fn depth_at(
    words: &[u32],
    local_z: i32,
    y: i32,
    bottom: i32,
    unbounded: i32,
) -> Option<(i32, i32, i32)> {
    const MASK: u32 = (1 << DEPTH_BITS) - 1;
    let packed = *words.get((y - bottom) as usize * SIDE + local_z as usize)?;
    if packed == 0 {
        return None;
    }
    let above = (packed & MASK) as i32;
    let below = ((packed >> DEPTH_BITS) & MASK) as i32;
    let fluid = (packed >> (2 * DEPTH_BITS)) as i32;
    Some((
        above,
        if below == 0 { y - unbounded + 1 } else { below },
        if fluid == 0 { i32::MIN } else { bottom + fluid },
    ))
}

/// One vector per column, then four Y offsets per vector, then the jittered points.
pub struct AquiferGrid {
    pub data: Vec<[u32; 4]>,
    pub x_stride: u32,
    pub z_stride: u32,
    pub bottom: i32,
}

/// Check worker availability and DMA capacity before constructing a grid.
pub static RANK_AQUIFER: OnceLock<fn(usize, usize) -> bool> = OnceLock::new();
pub static RANK_USED: AtomicU64 = AtomicU64::new(0);
pub static RANK_TESTED: AtomicU64 = AtomicU64::new(0);

const ORDER_TAG: u32 = 1 << 16;

#[inline]
fn point_order(word: u32) -> [usize; 4] {
    std::array::from_fn(|i| ((word >> (i * 4)) & 15) as usize)
}

fn valid_order(sampler: &ChunkNoiseGenerator<'_>, index: usize, id: u32, check: bool) -> bool {
    let indices = point_order(id);
    let seen = indices.iter().fold(0u16, |bits, &i| bits | 1 << i);
    if seen >= 1 << 12 || seen.count_ones() != 4 {
        return false;
    }
    if !check {
        return true;
    }
    let [BlockStateSampler::Aquifer(AquiferSampler::Aquifer(aquifer))] =
        &*sampler.state_sampler.samplers
    else {
        return false;
    };
    let volume = sampler.volume();
    let col = index / volume.size_y;
    let pos = pumpkin_util::math::vector3::Vector3::new(
        volume.block_x(col % volume.size_x),
        volume.block_y(index % volume.size_y),
        volume.block_z(col / volume.size_x),
    );
    aquifer.check_order(&pos, indices)
}

pub struct BlockJob<'a> {
    pub grid: Option<AquiferGrid>,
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
pub static PROFILE_PLACEMENT: OnceLock<()> = OnceLock::new();

pub(crate) struct Decisions<'a> {
    ids: &'a [u32],
    start: usize,
    verify: bool,
    check_order: bool,
    mismatch: bool,
}

impl Decisions<'_> {
    #[inline]
    pub(crate) fn select(
        &mut self,
        index: usize,
        default: &'static BlockState,
        sample: impl FnOnce(Option<[usize; 4]>) -> &'static BlockState,
    ) -> &'static BlockState {
        let id = self.ids[index - self.start];
        if id & !0xffff == ORDER_TAG {
            return sample((!self.check_order).then(|| point_order(id)));
        }
        if id == u32::MAX {
            return sample(None);
        }
        let selected = if id == u32::from(BlockStateId::AIR.as_u16()) {
            Block::AIR.default_state
        } else {
            default
        };
        if self.verify {
            let expected = sample(None);
            self.mismatch |= expected.id != selected.id;
            expected
        } else {
            selected
        }
    }
}

// With only the aquifer, positive density always gives the default block.
// The profiler still needs to observe the original sampler calls.
#[inline]
pub(crate) fn can_skip_solid_sample(sampler: &ChunkNoiseGenerator<'_>) -> bool {
    sampler.state_sampler.profile.is_none()
        && matches!(
            &*sampler.state_sampler.samplers,
            [BlockStateSampler::Aquifer(_)]
        )
}

#[inline]
pub(crate) fn column_height(
    density: &[f32],
    volume: &DensityVolume,
    [x, z]: [usize; 2],
    air_from: usize,
) -> usize {
    checkpoint();
    // Only the air above the last positive density can be skipped.
    // Keep floating terrain and the entire aquifer interval.
    let start = volume.index_unchecked(x, 0, z);
    density[start + air_from..start + volume.size_y]
        .iter()
        .rposition(|&d| d > 0.0)
        .map_or(air_from, |dy| air_from + dy + 1)
}

pub(crate) fn place_blocks<'a>(
    sampler: &mut ChunkNoiseGenerator<'a>,
    density: &[f32],
    default: &'static BlockState,
    mut place: impl FnMut(&mut ChunkNoiseGenerator<'a>, Range<usize>, Option<&mut Decisions<'_>>, usize),
) {
    if PROFILE_PLACEMENT.get().is_some() {
        sampler.state_sampler.profile = Some(Default::default());
    }
    let volume = *sampler.volume();
    let Some(run) = PLACE_BLOCKS.get().filter(|_| {
        volume.is_block_step()
            && volume.size_x == super::CHUNK_DIM as usize
            && volume.size_z == super::CHUNK_DIM as usize
    }) else {
        return place(sampler, 0..volume.size_z, None, volume.size_y);
    };

    // Let the first plane establish the height estimate at the usual point.
    // With no estimate yet the SPE can still place ordinary solid blocks.
    place(sampler, 0..1, None, volume.size_y);
    let [BlockStateSampler::Aquifer(aquifer)] = &*sampler.state_sampler.samplers else {
        return place(sampler, 1..volume.size_z, None, volume.size_y);
    };
    let air_from = aquifer.air_from().map_or(volume.size_y, |y| {
        y.saturating_sub(volume.min_block_y)
            .clamp(0, volume.size_y as i32) as usize
    });
    let job = BlockJob {
        grid: match aquifer {
            AquiferSampler::Aquifer(aquifer) => aquifer.spe_grid(&volume),
            _ => None,
        },
        density,
        height: volume.size_y,
        planes: volume.size_z,
        default_id: u32::from(default.id.as_u16()),
        air_id: u32::from(BlockStateId::AIR.as_u16()),
        air_from,
    };
    run(&job, &mut |planes, data| {
        let Some((ids, verify)) = data else {
            place(sampler, planes, None, air_from);
            return Some(0);
        };
        // World writes update heightmaps and emitters. Check the entire band
        // before the first write so no part of a malformed reply is committed.
        let mut count = 0;
        let start = planes.start * volume.size_x * volume.size_y;
        let mut ranked = 0;
        let check = verify || (job.grid.is_some() && RANK_TESTED.load(Ordering::Relaxed) == 0);
        for (i, &id) in ids.iter().enumerate() {
            if id & !0xffff == ORDER_TAG {
                if job.grid.is_none() || !valid_order(sampler, i + start, id, check) {
                    place(sampler, planes, None, volume.size_y);
                    return None;
                }
                ranked += 1;
                continue;
            }
            if id == u32::MAX {
                continue;
            }
            if id != job.default_id && id != job.air_id {
                place(sampler, planes, None, volume.size_y);
                return None;
            }
            count += 1;
        }
        let mut band = Decisions {
            ids,
            start,
            verify,
            check_order: check,
            mismatch: false,
        };
        place(
            sampler,
            planes,
            Some(&mut band),
            if verify { volume.size_y } else { air_from },
        );
        if band.mismatch {
            return None;
        }
        if ranked != 0 {
            let meter = if check { &RANK_TESTED } else { &RANK_USED };
            meter.fetch_add(ranked, Ordering::Relaxed);
        }
        Some(count)
    });
}
