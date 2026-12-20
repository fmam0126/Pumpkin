//! Simple, independent columns of the initial skylight pass.

use super::provider::{LightProvider, SkyLightProvider};
use super::{occlusion, opacity_of};
use crate::generation::{noise::spe::SIDE, proto_chunk::ProtoChunk};
use pumpkin_data::{BlockDirection, BlockStateId};
use std::sync::OnceLock;

// Eight light levels from the top down, most significant nibble first.
// A complete result ends in zero. Longer columns stay with the PPU.
pub type SkyColumns = [u32; SIDE * SIDE];
pub const LEVELS: usize = u32::BITS as usize / 4;
pub const UNRESOLVED: u32 = u32::MAX;
type ScanSky = fn(&ProtoChunk, &mut dyn FnMut()) -> Option<SkyColumns>;

/// Call the height collector once while the worker scans the center chunk.
pub static SCAN_SKY: OnceLock<ScanSky> = OnceLock::new();

/// The resident SPE table uses a sentinel for shape-dependent opacity.
#[must_use]
pub fn state_with_opacity(raw: u16) -> Option<(BlockStateId, u8)> {
    let id = BlockStateId::new(raw)?;
    let opacity = if occlusion::uses_shape_for_light_occlusion(id.to_state()) {
        u8::MAX
    } else {
        opacity_of(id)
    };
    Some((id, opacity))
}

pub(super) fn apply_column(
    chunk: &mut ProtoChunk,
    columns: &SkyColumns,
    x: usize,
    z: usize,
    top: i32,
) -> bool {
    let mut packed = columns[z * SIDE + x];
    if packed == UNRESOLVED {
        return false;
    }
    let bottom = i32::from(chunk.bottom_y());
    for y in (top + 1 - LEVELS as i32..=top).rev() {
        let light = (packed >> 28) as u8;
        let rel = (y - bottom) as usize;
        if let Some(section) = chunk.light.sky_light.get_mut(rel >> 4) {
            section.set(x, (y & 15) as usize, z, light);
        }
        if light == 0 {
            break;
        }
        packed <<= 4;
    }
    true
}

#[must_use]
pub fn matches_column(chunk: &ProtoChunk, x: i32, z: i32, mut levels: u32) -> bool {
    let top = chunk.top_block_height_exclusive(x, z) - i32::from(chunk.bottom_y());
    if !(LEVELS as i32..=i32::from(chunk.height())).contains(&top) {
        return false;
    }
    let mut above = BlockStateId::AIR;
    let mut light = 15;
    for y in (top - LEVELS as i32..top).rev() {
        let state = chunk.get_block_state_raw(x, y, z);
        light = SkyLightProvider::raised_level(0, light, above, BlockDirection::Down, || state)
            .unwrap_or(0);
        if levels >> 28 != u32::from(light) {
            return false;
        }
        levels <<= 4;
        if light == 0 {
            return levels == 0;
        }
        above = state;
    }
    false
}
