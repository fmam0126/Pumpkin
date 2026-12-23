// Kernel shape. Other volumes, including partial boundary cells, stay on the PPU.
pub const WIDTH: usize = 16;
pub const CELL_XZ: usize = 4;
pub const CELL_Y: usize = 8;
pub const MAX_CELLS_Y: usize = 64;
pub const SQUEEZE: u8 = 0x80;
const _: () = assert!(MAX_CELLS_Y < SQUEEZE as usize);
pub const GRID_X: usize = WIDTH / CELL_XZ + 1;
pub const INPUT_FLOATS: usize = (2 * GRID_X * (MAX_CELLS_Y + 1)).next_multiple_of(4);
pub const OUTPUT_FLOATS: usize = WIDTH * CELL_XZ * CELL_Y * MAX_CELLS_Y;
