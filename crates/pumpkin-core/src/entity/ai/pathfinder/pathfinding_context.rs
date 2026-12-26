use pumpkin_data::{
    Block, BlockState, BlockStateId,
    block_properties::OakDoorLikeProperties,
    fluid::Fluid,
    tag::{self, Taggable},
};
use pumpkin_util::math::{boundingbox::BoundingBox, position::BlockPos, vector3::Vector3};

use crate::{
    entity::ai::pathfinder::{
        node::{Coordinate, PathComputationType, PathType},
        path_type_cache::PathTypeCache,
    },
    world::World,
};

use rustc_hash::FxHashMap;
use std::sync::Arc;

#[cfg(any(test, target_vendor = "ps3"))]
const STATE_SLOTS: usize = 64;

pub struct PathfindingContext {
    #[cfg(any(test, target_vendor = "ps3"))]
    state_types: Box<[Option<(BlockStateId, PathType)>]>,
    #[cfg(any(test, target_vendor = "ps3"))]
    floors: Vec<Option<(BlockPos, bool, f64)>>,
    path_type_cache: Option<PathTypeCache>,
    mob_position: Vector3<i32>,
    world: Arc<World>,
    collision_cache: FxHashMap<[u64; 6], bool>,
}

impl PathfindingContext {
    #[must_use]
    pub fn new(mob_position: Vector3<i32>, world: Arc<World>) -> Self {
        Self::with_cache(mob_position, world, PathTypeCache::new())
    }

    #[must_use]
    pub fn with_cache(mob_position: Vector3<i32>, world: Arc<World>, cache: PathTypeCache) -> Self {
        Self {
            #[cfg(any(test, target_vendor = "ps3"))]
            state_types: vec![None; STATE_SLOTS].into_boxed_slice(),
            #[cfg(any(test, target_vendor = "ps3"))]
            floors: Vec::new(),
            path_type_cache: Some(cache),
            mob_position,
            world,
            collision_cache: FxHashMap::default(),
        }
    }

    #[must_use]
    pub const fn mob_position(&self) -> Vector3<i32> {
        self.mob_position
    }

    #[must_use]
    pub const fn world(&self) -> &Arc<World> {
        &self.world
    }

    #[must_use]
    pub fn min_y(&self) -> i32 {
        self.world.get_bottom_y()
    }

    #[must_use]
    pub fn sea_level(&self) -> i32 {
        self.world.sea_level
    }

    pub fn get_path_type_from_state(&mut self, pos: Vector3<i32>) -> PathType {
        if let Some(ref cache) = self.path_type_cache
            && let Some(pt) = cache.get(pos)
        {
            return pt;
        }

        #[cfg(any(test, target_vendor = "ps3"))]
        let pt = self.cached_state_type(pos);
        #[cfg(not(any(test, target_vendor = "ps3")))]
        let pt = self.compute_path_type_from_state(pos);

        if let Some(ref mut cache) = self.path_type_cache {
            cache.insert(pos, pt);
        }

        pt
    }

    // Only the raw classification depends solely on the state. Neighbor danger
    // and mob-specific door and rail checks still run at their own coordinates.
    #[cfg(any(test, target_vendor = "ps3"))]
    fn cached_state_type(&mut self, pos: Vector3<i32>) -> PathType {
        let id = self.world.get_block_state_id(&pos.as_blockpos());
        let slot = usize::from(id.as_u16()) % STATE_SLOTS;
        if let Some((key, kind)) = self.state_types[slot]
            && key == id
        {
            return kind;
        }

        let kind = self.path_type_for_state(id);
        self.state_types[slot] = Some((id, kind));
        kind
    }

    #[must_use]
    pub fn compute_path_type_from_state(&self, pos: Vector3<i32>) -> PathType {
        self.path_type_for_state(self.world.get_block_state_id(&pos.as_blockpos()))
    }

    fn path_type_for_state(&self, state_id: BlockStateId) -> PathType {
        let (block, state) = BlockState::from_id_with_block(state_id);

        if state.is_air() {
            return PathType::Open;
        }

        if block.has_tag(&tag::Block::MINECRAFT_TRAPDOORS)
            || block.id == Block::LILY_PAD.id
            || block.id == Block::BIG_DRIPLEAF.id
        {
            return PathType::Trapdoor;
        }

        if block.id == Block::POWDER_SNOW.id {
            return PathType::PowderSnow;
        }

        if block.id == Block::CACTUS.id || block.id == Block::SWEET_BERRY_BUSH.id {
            return PathType::DamageOther;
        }

        if block.id == Block::HONEY_BLOCK.id {
            return PathType::StickyHoney;
        }

        if block.id == Block::COCOA.id {
            return PathType::Cocoa;
        }

        if block.id == Block::WITHER_ROSE.id || block.id == Block::POINTED_DRIPSTONE.id {
            return PathType::DamageCautious;
        }

        let fluid = Fluid::from_state_id(state_id);
        if fluid.is_some_and(|f| f.has_tag(&tag::Fluid::MINECRAFT_LAVA)) {
            return PathType::Lava;
        }

        if block.id == Block::FIRE.id
            || block.id == Block::SOUL_FIRE.id
            || block.id == Block::MAGMA_BLOCK.id
            || block.id == Block::CAMPFIRE.id
            || block.id == Block::SOUL_CAMPFIRE.id
            || block.id == Block::LAVA_CAULDRON.id
        {
            return PathType::DamageFire;
        }

        if block.has_tag(&tag::Block::MINECRAFT_DOORS) {
            // An open door still has a collision shape.
            if OakDoorLikeProperties::from_state_id(state_id).open {
                return PathType::DoorOpen;
            }

            return if block.id == Block::IRON_DOOR.id {
                PathType::DoorIronClosed
            } else {
                PathType::DoorWoodClosed
            };
        }

        if block.has_tag(&tag::Block::MINECRAFT_RAILS) {
            return PathType::Rail;
        }

        if block.has_tag(&tag::Block::MINECRAFT_LEAVES) {
            return PathType::Leaves;
        }

        if block.has_tag(&tag::Block::MINECRAFT_FENCES)
            || block.has_tag(&tag::Block::MINECRAFT_WALLS)
        {
            return PathType::Fence;
        }

        if block.has_tag(&tag::Block::MINECRAFT_FENCE_GATES) {
            return if state.collision_shapes.is_empty() {
                if fluid.is_some_and(|f| f.has_tag(&tag::Fluid::MINECRAFT_WATER)) {
                    PathType::Water
                } else {
                    PathType::Open
                }
            } else {
                PathType::Fence
            };
        }

        if !self
            .world
            .block_registry
            .is_pathfindable(block, state, PathComputationType::Land)
        {
            return PathType::Blocked;
        }

        if fluid.is_some_and(|f| f.has_tag(&tag::Fluid::MINECRAFT_WATER)) {
            return PathType::Water;
        }

        PathType::Open
    }

    pub fn get_land_node_type(&mut self, pos: Vector3<i32>) -> PathType {
        let raw_type = self.get_path_type_from_state(pos);

        if raw_type == PathType::Open && pos.y > self.min_y() {
            let below_type = self.get_path_type_from_state(Vector3::new(pos.x, pos.y - 1, pos.z));
            return match below_type {
                PathType::Open | PathType::Water | PathType::Lava | PathType::Walkable => {
                    PathType::Open
                }
                PathType::DamageFire => PathType::DamageFire,
                PathType::DamageOther => PathType::DamageOther,
                PathType::StickyHoney => PathType::StickyHoney,
                PathType::PowderSnow => PathType::DangerPowderSnow,
                PathType::DamageCautious => PathType::DamageCautious,
                PathType::Trapdoor => PathType::DangerTrapdoor,
                _ => self.get_node_type_from_neighbors(pos, PathType::Walkable),
            };
        }

        raw_type
    }

    pub fn get_node_type_from_neighbors(
        &mut self,
        pos: Vector3<i32>,
        fallback: PathType,
    ) -> PathType {
        for dy in -1..=1i32 {
            for dx in -1..=1i32 {
                for dz in -1..=1i32 {
                    if dx == 0 && dz == 0 {
                        continue;
                    }

                    let neighbor_type = self.get_path_type_from_state(Vector3::new(
                        pos.x + dx,
                        pos.y + dy,
                        pos.z + dz,
                    ));

                    if neighbor_type == PathType::DamageOther {
                        return PathType::DangerOther;
                    }
                    if neighbor_type == PathType::DamageFire || neighbor_type == PathType::Lava {
                        return PathType::DangerFire;
                    }
                    if neighbor_type == PathType::Water {
                        return PathType::WaterBorder;
                    }
                    if neighbor_type == PathType::DamageCautious {
                        return PathType::DamageCautious;
                    }
                }
            }
        }

        fallback
    }

    #[must_use]
    pub fn get_floor_level(&self, pos: &BlockPos) -> f64 {
        self.walk_floor(pos, false)
    }

    pub(super) fn walk_floor(&self, pos: &BlockPos, floats: bool) -> f64 {
        self.loaded_floor(pos, floats)
            .unwrap_or_else(|| f64::from(pos.down().0.y))
    }

    fn loaded_floor(&self, pos: &BlockPos, floats: bool) -> Option<f64> {
        if floats && self.is_water(pos) {
            return Some(f64::from(pos.0.y) + 0.5);
        }
        let target = pos.down();
        let state = BlockState::from_id(self.world.get_block_state_id_if_loaded(&target)?);
        let max_y = state
            .get_block_collision_shapes_at(&target)
            .map(|s| s.max.y)
            .fold(0.0f64, f64::max);
        Some(f64::from(target.0.y) + max_y)
    }

    #[cfg(any(test, target_vendor = "ps3"))]
    pub(super) fn cached_walk_floor(&mut self, pos: &BlockPos, floats: bool) -> f64 {
        // Nearby searches revisit the same 8 x 8 columns at several heights.
        // Keep one entry per slot for this search only. Unloaded air is transient.
        const WIDTH: usize = 8;
        const HEIGHT: usize = 4;
        let x = pos.0.x as usize % WIDTH;
        let z = pos.0.z as usize % WIDTH;
        let slot = (x * WIDTH + z) * HEIGHT + pos.0.y as usize % HEIGHT;
        if self.floors.is_empty() {
            self.floors.resize(WIDTH * WIDTH * HEIGHT, None);
        }
        if let Some((key, water, y)) = self.floors[slot]
            && key == *pos
            && water == floats
        {
            return y;
        }
        let Some(y) = self.loaded_floor(pos, floats) else {
            return f64::from(pos.down().0.y);
        };
        self.floors[slot] = Some((*pos, floats, y));
        y
    }

    pub fn has_collision(&mut self, bb: &BoundingBox) -> bool {
        let key = [
            bb.min.x.to_bits(),
            bb.min.y.to_bits(),
            bb.min.z.to_bits(),
            bb.max.x.to_bits(),
            bb.max.y.to_bits(),
            bb.max.z.to_bits(),
        ];

        if let Some(&cached) = self.collision_cache.get(&key) {
            return cached;
        }

        // Expand min Y downward so 1.5-block colliders (fences, walls) below min.y are tested.
        let min = BlockPos::floored_v(bb.min.add_raw(0.0, -0.50001, 0.0));
        let max = bb.max_block_pos();
        let mut collided = false;

        for pos in BlockPos::iterate(min, max) {
            let state = self.world.get_block_state(&pos);
            if state.is_air() {
                continue;
            }
            for shape in state.get_block_collision_shapes_at(&pos) {
                let world_shape = shape.at_pos(pos);
                if world_shape.intersects(bb) {
                    collided = true;
                    break;
                }
            }
            if collided {
                break;
            }
        }

        self.collision_cache.insert(key, collided);
        collided
    }

    #[must_use]
    pub fn is_water(&self, pos: &BlockPos) -> bool {
        self.world
            .get_fluid(pos)
            .has_tag(&tag::Fluid::MINECRAFT_WATER)
    }

    #[must_use]
    pub fn is_air(&self, pos: &BlockPos) -> bool {
        self.world.get_block_state(pos).is_air()
    }

    #[must_use]
    pub fn get_block_state(&self, pos: &BlockPos) -> &'static BlockState {
        self.world.get_block_state(pos)
    }

    #[must_use]
    pub fn is_pathfindable(&self, pos: &BlockPos, computation_type: PathComputationType) -> bool {
        let (block, state) = self.world.get_block_and_state(pos);
        self.world
            .block_registry
            .is_pathfindable(block, state, computation_type)
    }

    pub fn clear_caches(&mut self) {
        if let Some(ref mut cache) = self.path_type_cache {
            cache.clear();
        }
        self.collision_cache.clear();
        #[cfg(any(test, target_vendor = "ps3"))]
        {
            self.state_types.fill(None);
            self.floors.clear();
        }
    }
}
