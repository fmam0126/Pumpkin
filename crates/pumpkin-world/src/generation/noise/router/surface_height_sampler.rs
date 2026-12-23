use pumpkin_data::noise_router::WrapperType;
use pumpkin_util::math::vector3::Vector3;
use rustc_hash::FxHashMap;
#[cfg(any(test, all(target_vendor = "ps3", feature = "ps3-terrain")))]
use std::sync::atomic::{AtomicI64, Ordering};

use crate::generation::{biome_coords, generator::VanillaGenerator, positions::chunk_pos};

use super::{
    chunk_density_function::{Cache, ChunkSpecificNoiseFunctionComponent},
    chunk_noise_router::ChunkNoiseFunctionComponent,
    density_function::{NoiseFunctionComponentRange, PassThrough},
    proto_noise_router::{
        BEARDIFIER_ZERO_CONSTANT, ProtoNoiseFunctionComponent, ProtoSurfaceEstimator,
    },
};

pub struct SurfaceHeightSamplerBuilderOptions {
    // Minimum y level to check
    minimum_y: i32,
    // Maximum y level to check
    maximum_y: i32,
    y_level_step_count: usize,
}

impl SurfaceHeightSamplerBuilderOptions {
    #[must_use]
    pub const fn new(minimum_y: i32, maximum_y: i32, y_level_step_count: usize) -> Self {
        Self {
            minimum_y,
            maximum_y,
            y_level_step_count,
        }
    }
}

/// Direct-mapped cache of the generator's preliminary heights, before structure blending.
#[cfg(any(test, all(target_vendor = "ps3", feature = "ps3-terrain")))]
pub(crate) struct HeightCache(Box<[AtomicI64]>);

#[cfg(any(test, all(target_vendor = "ps3", feature = "ps3-terrain")))]
impl HeightCache {
    // A 16 by 16 chunk window, one slot per biome column, costs 32 KiB per generator.
    const SIDE: usize = 64;

    pub(crate) fn new() -> Self {
        Self((0..Self::SIDE.pow(2)).map(|_| AtomicI64::new(0)).collect())
    }

    fn estimate(&self, x: i32, z: i32, compute: impl FnOnce() -> i32) -> i32 {
        use crate::generation::positions::block_pos;
        let index = |pos| biome_coords::from_block(pos) as usize % Self::SIDE;
        let slot = &self.0[index(x) * Self::SIDE + index(z)];
        // Key and result are one atomic value. Racing replacements can only cause misses.
        let value = slot.load(Ordering::Relaxed);
        if value != 0 && block_pos::unpack_x(value) == x && block_pos::unpack_z(value) == z {
            return block_pos::unpack_y(value);
        }
        let y = compute();
        let packed = block_pos::packed(i64::from(x), i64::from(y), i64::from(z));
        if block_pos::unpack_x(packed) == x
            && block_pos::unpack_z(packed) == z
            && block_pos::unpack_y(packed) == y
        {
            slot.store(packed, Ordering::Relaxed);
        }
        y
    }
}

pub struct SurfaceHeightEstimateSampler<'a> {
    minimum_y: i32,
    maximum_y: i32,
    y_level_step_count: usize,

    base: &'a ProtoSurfaceEstimator,
    component_stack: Option<Box<[ChunkNoiseFunctionComponent<'a>]>>,
    #[cfg(all(target_vendor = "ps3", feature = "ps3-terrain"))]
    nearby: Option<&'a HeightCache>,

    // TODO: Can this be a flat map? I think the aquifer sampler samples outside of the chunk
    cache: FxHashMap<u64, i32>,
}

impl<'a> SurfaceHeightEstimateSampler<'a> {
    pub(crate) fn for_generator(
        generator: &'a VanillaGenerator,
        cache: FxHashMap<u64, i32>,
    ) -> Self {
        let shape = &generator.settings.shape;
        let options = SurfaceHeightSamplerBuilderOptions::new(
            i32::from(shape.min_y),
            shape.max_y() as i32,
            shape.vertical_cell_block_count() as usize,
        );
        let sampler =
            Self::generate_with_cache(&generator.base_router.surface_estimator, &options, cache);
        #[cfg(all(target_vendor = "ps3", feature = "ps3-terrain"))]
        let sampler = Self {
            nearby: Some(&generator.terrain_cache.heights),
            ..sampler
        };
        sampler
    }

    pub fn estimate_height(&mut self, block_x: i32, block_z: i32) -> i32 {
        let biome_aligned_x = biome_coords::to_block(biome_coords::from_block(block_x));
        let biome_aligned_z = biome_coords::to_block(biome_coords::from_block(block_z));

        #[cfg(all(target_vendor = "ps3", feature = "ps3-terrain"))]
        if let Some(nearby) = self.nearby {
            return nearby.estimate(biome_aligned_x, biome_aligned_z, || {
                self.calculate_height_estimate(biome_aligned_x, biome_aligned_z)
            });
        }

        let packed_column = chunk_pos::packed(biome_aligned_x as u64, biome_aligned_z as u64);
        if let Some(&estimate) = self.cache.get(&packed_column) {
            return estimate;
        }

        let estimate = self.calculate_height_estimate(biome_aligned_x, biome_aligned_z);
        self.cache.insert(packed_column, estimate);
        estimate
    }

    fn calculate_height_estimate(&mut self, aligned_x: i32, aligned_z: i32) -> i32 {
        let pos = Vector3::new(aligned_x, 0, aligned_z);
        let base = self.base;
        let component_stack = self
            .component_stack
            .get_or_insert_with(|| Self::build_component_stack(base));

        // If the top-most component is FindTopSurface, we want to perform a precise search
        // rather than the coarse cell-stepping search it does internally.
        if let Some(ChunkNoiseFunctionComponent::Dependent(
            crate::generation::noise::router::proto_noise_router::DependentProtoNoiseFunctionComponent::FindTopSurface(fts),
        )) = component_stack.last()
        {
            let upper_bound_index = fts.upper_bound_index();
            let density_index = fts.density_index();
            let cell_height = fts.cell_height();
            let upper = ChunkNoiseFunctionComponent::sample_from_stack(
                &mut component_stack[..=upper_bound_index],
                &pos,
            );

            // First find the coarse cell that contains the surface
            let mut y = (upper / cell_height as f32).floor() as i32 * cell_height;
            while y >= self.minimum_y {
                let density = ChunkNoiseFunctionComponent::sample_from_stack(
                    &mut component_stack[..=density_index],
                    &Vector3::new(aligned_x, y, aligned_z),
                );
                if density > 0.0 {
                    return y;
                }
                y -= cell_height;
            }

            return self.minimum_y;
        }

        let surface_y = ChunkNoiseFunctionComponent::sample_from_stack(component_stack, &pos);
        surface_y.floor() as i32
    }

    #[must_use]
    pub fn generate(
        base: &'a ProtoSurfaceEstimator,
        build_options: &SurfaceHeightSamplerBuilderOptions,
    ) -> Self {
        Self::generate_with_cache(base, build_options, FxHashMap::default())
    }

    #[must_use]
    pub const fn generate_with_cache(
        base: &'a ProtoSurfaceEstimator,
        build_options: &SurfaceHeightSamplerBuilderOptions,
        cache: FxHashMap<u64, i32>,
    ) -> Self {
        Self {
            base,
            component_stack: None,
            #[cfg(all(target_vendor = "ps3", feature = "ps3-terrain"))]
            nearby: None,

            maximum_y: build_options.maximum_y,
            minimum_y: build_options.minimum_y,
            y_level_step_count: build_options.y_level_step_count,

            cache,
        }
    }

    fn build_component_stack(
        base: &'a ProtoSurfaceEstimator,
    ) -> Box<[ChunkNoiseFunctionComponent<'a>]> {
        let mut component_stack =
            Vec::<ChunkNoiseFunctionComponent>::with_capacity(base.full_component_stack.len());
        for base_component in &base.full_component_stack {
            let chunk_component = match base_component {
                ProtoNoiseFunctionComponent::Dependent(dependent) => {
                    ChunkNoiseFunctionComponent::Dependent(dependent)
                }
                ProtoNoiseFunctionComponent::Independent(independent) => {
                    ChunkNoiseFunctionComponent::Independent(independent)
                }
                ProtoNoiseFunctionComponent::PassThrough(pass_through) => {
                    ChunkNoiseFunctionComponent::PassThrough(pass_through.clone())
                }
                ProtoNoiseFunctionComponent::Beardifier(_) => {
                    ChunkNoiseFunctionComponent::Independent(&BEARDIFIER_ZERO_CONSTANT)
                }
                ProtoNoiseFunctionComponent::Wrapper(wrapper) => {
                    //NOTE: Due to our previous invariant with the proto-function, it is guaranteed
                    // that the wrapped function is already on the stack
                    let min_value = component_stack[wrapper.input_index].min();
                    let max_value = component_stack[wrapper.input_index].max();

                    match wrapper.wrapper_type {
                        WrapperType::Cache => ChunkNoiseFunctionComponent::Chunk(
                            ChunkSpecificNoiseFunctionComponent::Cache(Cache::new(
                                wrapper.input_index,
                                min_value,
                                max_value,
                            )),
                        ),
                        WrapperType::Interpolated { .. } => {
                            ChunkNoiseFunctionComponent::PassThrough(PassThrough::new(
                                wrapper.input_index,
                                min_value,
                                max_value,
                            ))
                        }
                    }
                }
            };
            component_stack.push(chunk_component);
        }

        component_stack.into_boxed_slice()
    }

    #[must_use]
    pub fn into_cache(self) -> FxHashMap<u64, i32> {
        self.cache
    }
}

#[test]
fn preliminary_heights_do_not_alias_wrapped_columns() {
    let cache = HeightCache::new();
    assert_eq!(cache.estimate(0, 0, || -64), -64);
    assert_eq!(cache.estimate(-4, 0, || -32), -32);
    assert_eq!(cache.estimate(-4, 0, || 8), -32);
    assert_eq!(cache.estimate(252, 0, || 90), 90);
    assert_eq!(cache.estimate(-4, 0, || -32), -32);
    // Positions outside the packed range must not overwrite an in-range neighbor.
    assert_eq!(cache.estimate((1 << 26) - 4, 0, || 100), 100);
    assert_eq!(cache.estimate(-4, 0, || 8), -32);
}
