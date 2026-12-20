use crate::layout::{GRID_X, MAX_CELLS_Y};

// The limit stack uses one page per octave. Layout offsets are in u32 words.
pub const OCTAVES: usize = 16;
pub const PAGE: usize = 1024;
pub const PERM: usize = 256;
pub const GRAD: usize = PERM;
pub const GRID: usize = GRID_X;
pub const PLANES: usize = 3;
pub const MAX_Y: usize = MAX_CELLS_Y + 1;
pub const X: usize = GRAD + PERM;
pub const Z: usize = X + GRID * 4;
pub const AMP: usize = Z + PLANES * 4;
pub const Y: usize = AMP + 4;
pub const NOISE_IN: usize = PAGE * OCTAVES;
pub const NOISE_OUT: usize = (GRID * PLANES * MAX_Y).next_multiple_of(4);
const _: () = assert!(Y + MAX_Y * 4 <= PAGE);
