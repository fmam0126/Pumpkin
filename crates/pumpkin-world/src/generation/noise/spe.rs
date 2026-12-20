use pumpkin_util::noise::{
    perlin::{NoiseStack, SmearedPerlinNoise},
    volume::DensityVolume,
};
use std::sync::OnceLock;

pub struct LimitFields<'a> {
    pub stacks: [&'a NoiseStack<SmearedPerlinNoise>; 2],
    pub volume: &'a DensityVolume,
    pub xz_scale: f64,
    pub y_scale: f64,
}

type SampleNoise = fn(&LimitFields<'_>, [&mut [f32]; 2], &mut dyn FnMut());

/// Evaluate both limit fields and invoke the PPU's main field sampler exactly once.
pub static SAMPLE_NOISE: OnceLock<SampleNoise> = OnceLock::new();
