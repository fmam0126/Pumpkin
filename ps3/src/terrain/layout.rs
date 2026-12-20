use crate::layout::{CELL_Y, GRID_X, MAX_CELLS_Y, WIDTH};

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

// Four Z planes per batch. The first DMA reads the 128-byte parameter header.
pub const BLOCK_PLANES: usize = 4;
pub const COLUMNS: usize = BLOCK_PLANES * WIDTH;
pub const MAX_HEIGHT: usize = MAX_CELLS_Y * CELL_Y;
pub const ROW_UNIT: usize = CELL_Y;
pub const HEADER: usize = 32;
pub const CELLS: usize = COLUMNS * MAX_HEIGHT;
