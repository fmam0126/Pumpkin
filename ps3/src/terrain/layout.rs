use crate::layout::{CELL_Y, GRID_X, MAX_CELLS_Y, WIDTH};

// The first half holds coordinates, the second holds resident lookup tables.
// Each half has one page per octave. Layout offsets are in u32 words.
pub const OCTAVES: usize = 16;
pub const PAGE: usize = 512;
pub const PERM: usize = 256;
pub const GRAD: usize = PERM;
pub const GRID: usize = GRID_X;
pub const MAX_Y: usize = MAX_CELLS_Y + 1;
pub const REFRESH: u8 = 0x80;
pub const X: usize = 0;
pub const Z: usize = X + WIDTH * 4;
pub const AMP: usize = Z + WIDTH * 4;
pub const Y: usize = AMP + 4;
pub const TABLES: usize = PAGE * OCTAVES;
pub const NOISE_IN: usize = TABLES * 2;
pub const NOISE_OUT: usize = (GRID * GRID * MAX_Y).next_multiple_of(4);
const _: () = assert!(NOISE_OUT * 4 <= 16384);
const _: () = assert!(Y + MAX_Y * 4 <= PAGE);
const _: () = assert!(GRAD + PERM == PAGE && MAX_Y < REFRESH as usize);

// Ordinary Perlin uses one or two coordinate transfers. The first quadword
// gives the layer count, local table address, rows with height, and columns.
pub const WIDE_GRID: u8 = REFRESH - 1;
pub const ROW_BITS: i8 = 8;
pub const FLAT_PAGE: usize = Y + 4;
pub const FLAT_LAYERS: usize = 20;
pub const FLAT_CACHE: usize = 0x20000;
// The surface stack is permanent. Cave fields and the separate climate
// experiment use the remaining local store in mutually exclusive modes.
pub const SHORT_STACK: usize = 8;
pub const CACHE_PAGES: usize = (256 * 1024 - FLAT_CACHE) / (PAGE * 4);
const _: () = assert!((4 + FLAT_PAGE * FLAT_LAYERS) * 4 <= 16384);
const _: () = assert!(MAX_Y < WIDE_GRID as usize && 3 * SHORT_STACK + FLAT_LAYERS <= CACHE_PAGES);
const _: () = assert!(4 + (Y + MAX_Y * 4) * FLAT_LAYERS <= TABLES);

// Four Z planes per batch. The first DMA reads the 128-byte parameter header.
pub const BLOCK_PLANES: usize = 4;
pub const COLUMNS: usize = BLOCK_PLANES * WIDTH;
pub const MAX_HEIGHT: usize = MAX_CELLS_Y * CELL_Y;
pub const ROW_UNIT: usize = CELL_Y;
pub const HEADER: usize = 32;
pub const CELLS: usize = COLUMNS * MAX_HEIGHT;

// Low seven bits carry height in ROW_UNITs. The high bit selects a surface strip.
pub const SCAN: u8 = 0x80;
pub const FIELD_BITS: i8 = 10;
pub const SOLID: u32 = 2;
pub const LIQUID: u32 = 1;
pub const BOUNDARY: u32 = 4;
const _: () = assert!(MAX_HEIGHT < 1 << FIELD_BITS && MAX_HEIGHT / ROW_UNIT < SCAN as usize);

pub const SKY: u8 = SCAN - 2;
pub const PACK: u8 = SKY - 1;
// A prefix of complete Java longs, leaving the tail and its padding to the PPU.
pub const PACK_WORDS: usize = 192;
const _: () = assert!(MAX_HEIGHT / ROW_UNIT < PACK as usize && PACK_WORDS.is_multiple_of(16));
pub const SKY_COLUMNS: usize = WIDTH * WIDTH;
pub const SKY_LEVELS: usize = 8;
pub const SKY_INPUT: usize = SKY_LEVELS * SKY_COLUMNS;
// One byte per state. Three surface flags above five bits of opacity
// (0..15, or 31 when face shapes must be examined on the PPU).
pub const STATE_SHIFT: i8 = 5;
pub const OPACITY_MASK: u8 = (1 << STATE_SHIFT) - 1;
pub const STATE_BYTES: usize = u16::MAX as usize + 1;
pub const STATE_OFFSET: usize = WIDTH * MAX_HEIGHT;
const _: () = assert!(SKY_INPUT <= STATE_OFFSET && STATE_OFFSET + STATE_BYTES / 4 <= CELLS);
