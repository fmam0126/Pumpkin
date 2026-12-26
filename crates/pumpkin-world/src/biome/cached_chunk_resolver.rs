#[cfg(any(test, target_vendor = "ps3"))]
use std::sync::Arc;
use std::sync::PoisonError;

use dashmap::DashMap;
use pumpkin_util::math::{square_f64, vector2::Vector2};
use rustc_hash::FxBuildHasher;

use crate::chunk::ChunkData;
use crate::chunk::palette::SectionBiomePalette;
use crate::generation::biome::corner_offset;
use crate::level::SyncChunk;

const QUART_PER_SECTION: usize = 4;
const MARGIN: i32 = 1;
const SIZE: usize = 6;
const CELLS: usize = 5;

#[cfg(any(test, all(target_vendor = "ps3", feature = "ps3-terrain")))]
pub(crate) mod margin {
    use super::{ChunkData, MARGIN, PoisonError, QUART_PER_SECTION, SIZE};

    const NAMESPACE: &str = "pumpkin:optimization";
    const KEY: &str = "biome_margin_v1";
    const COLUMNS: usize = SIZE * SIZE - QUART_PER_SECTION * QUART_PER_SECTION;

    const fn border(x: usize, z: usize) -> bool {
        x == 0 || z == 0 || x == SIZE - 1 || z == SIZE - 1
    }

    // Capture the one-quart rim while all nine noise biome palettes are available.
    // The network thread may see only the center, especially after loading a save.
    pub fn store(
        neighbors: &crate::chunk_system::generation_cache::SurfaceBiomeNeighborhood,
        origin: [i32; 3],
        height: usize,
        data: &mut pumpkin_nbt::compound::NbtCompound,
    ) {
        use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};

        if let Some(NbtTag::Compound(cache)) = data.child_tags.get_mut(NAMESPACE) {
            cache.child_tags.remove(KEY);
        }
        if !neighbors.is_complete() || neighbors.single_biome().is_some() {
            return;
        }
        let mut bytes = Vec::with_capacity(COLUMNS * height);
        for x in 0..SIZE {
            for z in 0..SIZE {
                if !border(x, z) {
                    continue;
                }
                for dy in 0..height {
                    let Some(id) = neighbors.get_biome_id(
                        origin[0] + x as i32 - MARGIN,
                        origin[1] + dy as i32,
                        origin[2] + z as i32 - MARGIN,
                    ) else {
                        return;
                    };
                    if pumpkin_data::biome::Biome::from_id(id).is_none() {
                        return;
                    }
                    bytes.push(id as i8);
                }
            }
        }
        if let NbtTag::Compound(cache) = data
            .child_tags
            .entry(NAMESPACE.into())
            .or_insert_with(|| NbtTag::Compound(NbtCompound::default()))
        {
            let mut rim = NbtCompound::new();
            rim.put("origin", NbtTag::IntArray(origin.to_vec()));
            rim.put("columns", NbtTag::ByteArray(bytes.into_boxed_slice()));
            cache.put_compound(KEY, rim);
        }
    }

    pub(super) fn load(chunk: &ChunkData) -> Option<Box<[i8]>> {
        let data = chunk
            .custom_data
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let rim = data.get_compound(NAMESPACE)?.get_compound(KEY)?;
        if rim.get_int_array("origin")? != [chunk.x << 2, chunk.section.min_y >> 2, chunk.z << 2] {
            return None;
        }
        let bytes = rim.get_byte_array("columns")?;
        let expected = COLUMNS * chunk.section.count * QUART_PER_SECTION;
        (bytes.len() == expected
            && bytes
                .iter()
                .all(|&id| pumpkin_data::biome::Biome::from_id(id as u8).is_some()))
        .then(|| bytes.into())
    }
}

pub struct CachedChunkBiomeResolver {
    noise_biomes: Box<[u8]>,
    fiddle: Box<[[f64; 3]]>,
    y_size: usize,
    min_quart_x: i32,
    min_quart_y: i32,
    min_quart_z: i32,
}

#[cfg(any(test, target_vendor = "ps3"))]
pub(crate) struct PreparedBiomes {
    seed: i64,
    grid: Box<[u8]>,
    packets: Arc<[crate::chunk::palette::NetworkSerialization<u8>]>,
}

#[cfg(any(test, target_vendor = "ps3"))]
impl CachedChunkBiomeResolver {
    fn pack(&self) -> Arc<[crate::chunk::palette::NetworkSerialization<u8>]> {
        let count = (self.y_size - 2 * MARGIN as usize) / QUART_PER_SECTION;
        (0..count)
            .map(|index| self.fill_section(index).convert_network())
            .collect()
    }

    /// Shares one packed snapshot per chunk across workers and successive player sends.
    #[must_use]
    pub fn network_sections(
        chunk: &ChunkData,
        loaded: &DashMap<Vector2<i32>, SyncChunk, FxBuildHasher>,
        seed: i64,
    ) -> Arc<[crate::chunk::palette::NetworkSerialization<u8>]> {
        let grid = Self::read_grid(chunk, loaded);
        let cache = &chunk.section.prepared_biomes;
        // This includes all eight neighbors. A live edit or previously missing
        // palette invalidates the result even if the same chunk is still loaded.
        if let Some(ready) = cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            && ready.seed == seed
            && ready.grid == grid
        {
            return ready.packets.clone();
        }
        let resolver = Self::from_grid(chunk, grid, seed);
        let packets = resolver.pack();
        *cache.lock().unwrap_or_else(PoisonError::into_inner) = Some(PreparedBiomes {
            seed,
            grid: resolver.noise_biomes,
            packets: packets.clone(),
        });
        packets
    }
}

impl CachedChunkBiomeResolver {
    #[must_use]
    pub fn new(
        chunk: &ChunkData,
        loaded_chunks: &DashMap<Vector2<i32>, SyncChunk, FxBuildHasher>,
        biome_zoom_seed: i64,
    ) -> Self {
        Self::from_grid(
            chunk,
            Self::read_grid(chunk, loaded_chunks),
            biome_zoom_seed,
        )
    }

    // Prefer live neighbors, then the generation snapshot, then the center's edge.
    fn read_grid(
        chunk: &ChunkData,
        loaded_chunks: &DashMap<Vector2<i32>, SyncChunk, FxBuildHasher>,
    ) -> Box<[u8]> {
        let chunk_min_quart_x = chunk.x << 2;
        let chunk_min_quart_z = chunk.z << 2;
        let min_quart_x = chunk_min_quart_x - MARGIN;
        let min_quart_y = (chunk.section.min_y >> 2) - MARGIN;
        let min_quart_z = chunk_min_quart_z - MARGIN;
        let y_size = chunk.section.count * QUART_PER_SECTION + 2 * MARGIN as usize;
        let len = SIZE * y_size * SIZE;
        let mut noise_biomes = vec![0u8; len].into_boxed_slice();
        let own_pos = Vector2::new(chunk.x, chunk.z);
        #[cfg(any(test, all(target_vendor = "ps3", feature = "ps3-terrain")))]
        let margin = margin::load(chunk);
        #[cfg(any(test, all(target_vendor = "ps3", feature = "ps3-terrain")))]
        let mut columns = margin
            .as_deref()
            .unwrap_or_default()
            .chunks_exact((y_size - 2).max(1));

        for x in 0..SIZE {
            for z in 0..SIZE {
                let quart_x = min_quart_x + x as i32;
                let quart_z = min_quart_z + z as i32;
                let pos = Vector2::new(quart_x >> 2, quart_z >> 2);
                let neighbour = if pos == own_pos {
                    None
                } else {
                    loaded_chunks.get(&pos).map(|entry| entry.value().clone())
                };
                #[cfg(any(test, all(target_vendor = "ps3", feature = "ps3-terrain")))]
                if pos != own_pos
                    && let Some(column) = columns.next()
                    && neighbour.is_none()
                {
                    for y in 0..y_size {
                        let index = Self::index(x, y, z, y_size);
                        noise_biomes[index] =
                            column[y.saturating_sub(1).min(column.len() - 1)] as u8;
                    }
                    continue;
                }
                let (source, source_x, source_z) = neighbour.as_deref().map_or_else(
                    || {
                        (
                            chunk,
                            quart_x.clamp(chunk_min_quart_x, chunk_min_quart_x + 3),
                            quart_z.clamp(chunk_min_quart_z, chunk_min_quart_z + 3),
                        )
                    },
                    |neighbour| (neighbour, quart_x, quart_z),
                );

                let sections = source
                    .section
                    .biome_sections
                    .read()
                    .unwrap_or_else(PoisonError::into_inner);
                let source_min_quart_y = source.section.min_y >> 2;
                let source_max_rel_y = (sections.len() * QUART_PER_SECTION).max(1) as i32 - 1;
                for y in 0..y_size {
                    let index = Self::index(x, y, z, y_size);
                    let quart_y = min_quart_y + y as i32;
                    let rel_y = (quart_y - source_min_quart_y).clamp(0, source_max_rel_y);
                    noise_biomes[index] =
                        sections.get((rel_y >> 2) as usize).map_or(0, |section| {
                            section.get(
                                (source_x & 3) as usize,
                                (rel_y & 3) as usize,
                                (source_z & 3) as usize,
                            )
                        });
                }
            }
        }

        noise_biomes
    }

    fn from_grid(chunk: &ChunkData, noise_biomes: Box<[u8]>, seed: i64) -> Self {
        let min_quart_x = (chunk.x << 2) - MARGIN;
        let min_quart_y = (chunk.section.min_y >> 2) - MARGIN;
        let min_quart_z = (chunk.z << 2) - MARGIN;
        let y_size = chunk.section.count * QUART_PER_SECTION + 2 * MARGIN as usize;
        let mut fiddle = vec![[0.0; 3]; noise_biomes.len()].into_boxed_slice();
        for x in 0..SIZE {
            for z in 0..SIZE {
                for y in 0..y_size {
                    fiddle[Self::index(x, y, z, y_size)] = corner_offset(
                        seed,
                        min_quart_x + x as i32,
                        min_quart_y + y as i32,
                        min_quart_z + z as i32,
                    );
                }
            }
        }
        Self {
            noise_biomes,
            fiddle,
            y_size,
            min_quart_x,
            min_quart_y,
            min_quart_z,
        }
    }

    #[must_use]
    pub fn fill_sections(&self) -> Box<[SectionBiomePalette]> {
        let sections = (self.y_size - 2 * MARGIN as usize) / QUART_PER_SECTION;
        (0..sections)
            .map(|index| self.fill_section(index))
            .collect()
    }

    #[must_use]
    pub fn fill_section(&self, section_index: usize) -> SectionBiomePalette {
        let min_quart_y_in_section = section_index * QUART_PER_SECTION + MARGIN as usize;
        let noise_biome = self.noise_biome(1, min_quart_y_in_section, 1);
        if !self.has_several_possible_biomes(min_quart_y_in_section, noise_biome) {
            return SectionBiomePalette::Homogeneous(noise_biome);
        }

        let min_quart_y_below_section = min_quart_y_in_section - 1;
        let mut uniform_cells = [None; CELLS * CELLS * CELLS];
        for quart_x in 0..CELLS {
            for quart_y in 0..CELLS {
                for quart_z in 0..CELLS {
                    uniform_cells[(quart_x * CELLS + quart_y) * CELLS + quart_z] =
                        self.uniform_cell(quart_x, min_quart_y_below_section + quart_y, quart_z);
                }
            }
        }

        let min_x = (self.min_quart_x + MARGIN) << 2;
        let min_y = ((self.min_quart_y + MARGIN) << 2) + (section_index as i32) * 16;
        let min_z = (self.min_quart_z + MARGIN) << 2;
        // Block b of an axis lies in interpolation cell (b + 2) / 4, see
        // getInterpolationCellStart/End.
        SectionBiomePalette::from_fn(|x, y, z| {
            let cell = (((x + 2) >> 2) * CELLS + ((y + 2) >> 2)) * CELLS + ((z + 2) >> 2);
            uniform_cells[cell].unwrap_or_else(|| {
                self.get_biome(min_x + x as i32, min_y + y as i32, min_z + z as i32)
            })
        })
    }

    fn has_several_possible_biomes(&self, min_quart_y_in_section: usize, first: u8) -> bool {
        (0..SIZE).any(|x| {
            (0..SIZE).any(|z| {
                (0..SIZE).any(|y| self.noise_biome(x, min_quart_y_in_section + y - 1, z) != first)
            })
        })
    }

    fn uniform_cell(&self, quart_x: usize, quart_y: usize, quart_z: usize) -> Option<u8> {
        let first = self.noise_biome(quart_x, quart_y, quart_z);
        let uniform = (0..8).all(|corner| {
            self.noise_biome(
                quart_x + ((corner >> 2) & 1),
                quart_y + ((corner >> 1) & 1),
                quart_z + (corner & 1),
            ) == first
        });
        uniform.then_some(first)
    }

    fn get_biome(&self, x: i32, y: i32, z: i32) -> u8 {
        let abs_x = x - 2;
        let abs_y = y - 2;
        let abs_z = z - 2;
        let parent_x = ((abs_x >> 2) - self.min_quart_x) as usize;
        let parent_y = ((abs_y >> 2) - self.min_quart_y) as usize;
        let parent_z = ((abs_z >> 2) - self.min_quart_z) as usize;
        let fract_x = f64::from(abs_x & 3) / 4.0;
        let fract_y = f64::from(abs_y & 3) / 4.0;
        let fract_z = f64::from(abs_z & 3) / 4.0;

        let mut min_i = 0;
        let mut min_fiddled_distance = f64::INFINITY;
        for i in 0..8 {
            let x_even = (i & 4) == 0;
            let y_even = (i & 2) == 0;
            let z_even = (i & 1) == 0;
            let corner = Self::index(
                if x_even { parent_x } else { parent_x + 1 },
                if y_even { parent_y } else { parent_y + 1 },
                if z_even { parent_z } else { parent_z + 1 },
                self.y_size,
            );
            let fiddle = self.fiddle[corner];
            // Summed x, y, z here, unlike BiomeManager's z, y, x.
            let next = square_f64(if x_even { fract_x } else { fract_x - 1.0 } + fiddle[0])
                + square_f64(if y_even { fract_y } else { fract_y - 1.0 } + fiddle[1])
                + square_f64(if z_even { fract_z } else { fract_z - 1.0 } + fiddle[2]);
            if min_fiddled_distance > next {
                min_i = i;
                min_fiddled_distance = next;
            }
        }

        self.noise_biome(
            if (min_i & 4) == 0 {
                parent_x
            } else {
                parent_x + 1
            },
            if (min_i & 2) == 0 {
                parent_y
            } else {
                parent_y + 1
            },
            if (min_i & 1) == 0 {
                parent_z
            } else {
                parent_z + 1
            },
        )
    }

    fn noise_biome(&self, quart_x: usize, quart_y: usize, quart_z: usize) -> u8 {
        self.noise_biomes[Self::index(quart_x, quart_y, quart_z, self.y_size)]
    }

    const fn index(quart_x: usize, quart_y: usize, quart_z: usize, y_size: usize) -> usize {
        (quart_x * SIZE + quart_z) * y_size + quart_y
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::palette::BiomePalette;
    use crate::chunk_system::{Chunk, generation_cache::SurfaceBiomeNeighborhood};
    use pumpkin_data::biome::Biome;

    #[test]
    fn saved_biome_edges_match_live_neighbors_after_partial_unload()
    -> Result<(), Box<dyn std::error::Error>> {
        let pos = Vector2::new(-1, 0);
        let mut snapshot = SurfaceBiomeNeighborhood::new(pos.x, pos.y);
        let loaded = DashMap::default();
        for dx in -1..=1 {
            for dz in -1..=1 {
                let p = pos.add_raw(dx, dz);
                let chunk = ChunkData::empty_sync(p.x, p.y);
                let id = match (dx, dz) {
                    (0, 0) => Biome::PLAINS.id,
                    (1, 0) => Biome::DESERT.id,
                    _ => Biome::FOREST.id,
                };
                chunk.section.biome_sections.write().unwrap()[0] = BiomePalette::Homogeneous(id);
                assert!(snapshot.push_chunk(&Chunk::Level(chunk.clone())));
                loaded.insert(p, chunk);
            }
        }
        let chunk = loaded.remove(&pos).ok_or("missing center")?.1;
        let expected = CachedChunkBiomeResolver::new(&chunk, &loaded, 17);
        let bottom = chunk.section.min_y >> 2;
        margin::store(
            &snapshot,
            [pos.x << 2, bottom, pos.y << 2],
            chunk.section.count * QUART_PER_SECTION,
            &mut chunk.custom_data.lock().unwrap(),
        );
        let bytes = chunk.internal_to_pump_bytes()?;
        let saved = ChunkData::internal_from_pump_bytes(&bytes, pos)?;
        assert!(margin::load(&saved).is_some());
        margin::store(
            &SurfaceBiomeNeighborhood::new(pos.x, pos.y),
            [pos.x << 2, bottom, pos.y << 2],
            chunk.section.count * QUART_PER_SECTION,
            &mut chunk.custom_data.lock().unwrap(),
        );
        assert!(margin::load(&chunk).is_none());
        loaded.retain(|p, _| p.x < pos.x);
        let actual = CachedChunkBiomeResolver::new(&saved, &loaded, 17);
        assert_eq!(actual.noise_biomes, expected.noise_biomes);
        let first = CachedChunkBiomeResolver::network_sections(&saved, &loaded, 17);
        let second = CachedChunkBiomeResolver::network_sections(&saved, &loaded, 17);
        assert!(Arc::ptr_eq(&first, &second));
        let other_seed = CachedChunkBiomeResolver::network_sections(&saved, &loaded, 18);
        assert!(!Arc::ptr_eq(&first, &other_seed));
        let original = CachedChunkBiomeResolver::network_sections(&saved, &loaded, 17);
        let live = ChunkData::empty_sync(pos.x + 1, pos.y);
        live.section.biome_sections.write().unwrap()[0] =
            BiomePalette::Homogeneous(Biome::OCEAN.id);
        loaded.insert(pos.add_raw(1, 0), live);
        let changed = CachedChunkBiomeResolver::new(&saved, &loaded, 17);
        assert_eq!(changed.noise_biome(SIZE - 1, 1, 2), Biome::OCEAN.id);
        let packets = CachedChunkBiomeResolver::network_sections(&saved, &loaded, 17);
        assert!(!Arc::ptr_eq(&original, &packets));
        assert!(
            matches!(&packets[0].palette, crate::chunk::palette::NetworkPalette::Indirect(p)
            if p.contains(&Biome::OCEAN.id) && !p.contains(&Biome::DESERT.id))
        );
        Ok(())
    }
}
