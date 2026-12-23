//! Select guaranteed solid and air IDs, optionally ranking nearby aquifer
//! points for the PPU. The DMA buffer is reused in place.
use crate::{
    layout::WIDTH,
    terrain_layout::{
        BOUNDARY, CELLS, COLUMNS, FIELD_BITS, HEADER, LIQUID, MAX_HEIGHT, OPACITY_MASK, PACK,
        PACK_WORDS, ROW_UNIT, SCAN, SKY, SKY_COLUMNS, SKY_INPUT, SKY_LEVELS, SOLID, STATE_BYTES,
        STATE_OFFSET, STATE_SHIFT,
    },
};
use ps3_spu_asm::{AsmError, SpuAsm, channels, mfc, regs::*};

const STATES: usize = 256 * 1024 - STATE_BYTES;

pub fn assemble() -> Result<Vec<u8>, AsmError> {
    const INPUT: usize = 0x2000;
    const DATA: usize = INPUT + HEADER * 4;
    const TRANSFERS: usize = 8;
    const _: () = assert!(DATA + CELLS * 4 <= STATES);
    const _: () = assert!(CELLS * 4 / TRANSFERS <= 16384);
    const _: () = assert!(MAX_HEIGHT / ROW_UNIT <= 255 && COLUMNS.is_multiple_of(TRANSFERS));

    let mut a = SpuAsm::new();
    let job = a.create_label();
    let stop = a.create_label();
    let get = a.create_label();
    let put = a.create_label();
    let indices = a.create_label();
    let scan = a.create_label();
    let sky = a.create_label();
    let pack = a.create_label();
    let reply = a.create_label();

    a.il(r0, 0)
        .il(r1, 1)
        .il(r2, mfc::GET_CMD as i16)
        .il(r3, mfc::PUT_CMD as i16);
    a.lqa(r4, 0x1000).rotqbyi(r5, r4, 4);
    a.ila(r6, INPUT as u32)
        .ila(r7, DATA as u32)
        .il(r8, (HEADER * 4) as i16);
    a.il(r100, 0)
        .lqa(r20, indices)
        .il(r21, -1)
        .ilhu(r22, 0x8000)
        .li32(r23, 0x7f7f_ffff);

    a.bind_label(job)
        .rdch(r9, channels::SPU_RdInMbox)
        .brz(r9, stop);
    a.andi(r10, r9, (SCAN - 1) as i16)
        .andi(r15, r9, SCAN as i16)
        .brnz(r15, scan);
    a.cgti(r15, r10, SKY as i16 - 1).brnz(r15, sky);
    a.ceqi(r15, r10, PACK as i16).brnz(r15, pack);
    a.mfc_dma(r6, r0, r4, r8, r0, r2);
    a.mpyi(r11, r10, (ROW_UNIT * COLUMNS * 4 / TRANSFERS) as i16);
    a.mpyi(r10, r10, (ROW_UNIT / 4) as i16);
    a.mov(r12, r7).a(r13, r4, r8).il(r14, TRANSFERS as i16);
    a.bind_label(get).mfc_dma(r12, r0, r13, r11, r0, r2);
    a.a(r12, r12, r11)
        .a(r13, r13, r11)
        .ai(r14, r14, -1)
        .brnz(r14, get);
    a.mfc_wait_tag(r1, r15);

    let no_grid = a.create_label();
    // Use a separate page beyond the largest density band. The opacity table stays resident.
    const GRID: usize = 0x28000;
    const _: () = assert!(DATA + CELLS * 4 <= GRID && GRID + 16384 <= STATES);
    // Byte offset and size in main memory, then Z and X strides in local storage.
    a.lqd(r40, r6, 48).brz(r40, no_grid);
    a.ila(r41, GRID as u32).a(r42, r4, r40).rotqbyi(r43, r40, 4);
    a.mfc_dma(r41, r0, r42, r43, r0, r2);
    // Keep all five strides and pointers live across the column loop.
    a.rotqbyi(r43, r40, 8)
        .rotqbyi(r44, r40, 12)
        .a(r45, r43, r44);
    a.mov(r46, r41).ila(r47, (GRID + COLUMNS * 16) as u32);
    a.lqd(r48, r6, 80).a(r48, r48, r41).lqd(r49, r6, 64);
    a.li32(r50, 0x00010203)
        .li32(r51, 0x04050607)
        .li32(r52, 0x08090a0b);
    a.ilhu(r53, 1);
    a.mfc_wait_tag(r1, r15);
    a.bind_label(no_grid);
    a.lqd(r24, r6, 0).lqd(r25, r6, 16).lqd(r26, r6, 32);
    a.mov(r12, r7).il(r16, COLUMNS as i16);
    // Select the loop once per band so ordinary placement has no extra per-row branch.
    let ranked = a.create_label();
    let send = a.create_label();
    a.brnz(r40, ranked);
    place_columns(&mut a, false);
    a.br(send).bind_label(ranked);
    place_columns(&mut a, true);
    a.bind_label(send);

    a.mov(r12, r7).mov(r13, r5).il(r14, TRANSFERS as i16).sync();
    a.bind_label(put).mfc_dma(r12, r0, r13, r11, r0, r3);
    a.a(r12, r12, r11)
        .a(r13, r13, r11)
        .ai(r14, r14, -1)
        .brnz(r14, put);
    a.bind_label(reply)
        .mfc_wait_tag(r1, r15)
        .wrch(channels::SPU_WrOutMbox, r9)
        .br(job);

    a.bind_label(scan);
    surface(&mut a);
    a.br(reply);
    a.bind_label(sky);
    skylight(&mut a);
    a.br(reply);
    a.bind_label(pack);
    pack_indices(&mut a);
    a.br(reply);
    a.bind_label(stop).stop(0x2000).align_16();
    a.bind_label(indices);
    for y in 0..4 {
        a.emit_raw(y);
    }
    a.try_finish()
}

// Each lane accumulates one Java long in two registers. The source starts
// need not be quadword aligned, e.g. a five-bit long consumes 12 indices.
fn pack_indices(a: &mut SpuAsm) {
    let group = a.create_label();
    let digit = a.create_label();
    a.il(r11, (HEADER * 4 + PACK_WORDS * 16) as i16)
        .mfc_dma(r6, r0, r4, r11, r0, r2);
    a.li32(r50, 0x8080_8000)
        .li32(r51, 0x8080_8010)
        .fsmbi(r52, 0x0f0f)
        .selb(r50, r50, r51, r52);
    a.li32(r53, 0x0303_0303).fsmbi(r54, 0x00ff);
    a.mov(r12, r7).mov(r13, r7).il(r14, (PACK_WORDS / 4) as i16);
    a.mfc_wait_tag(r1, r15);
    a.lqd(r24, r6, 0).lqd(r25, r6, 16).ai(r26, r25, -32);
    a.lqd(r60, r6, 32).lqd(r61, r6, 48).lqd(r62, r6, 64);
    a.ai(r55, r24, -1).a(r55, r55, r50);
    a.bind_label(group);
    for reg in [r30, r31, r32, r33] {
        a.lqd(r34, r12, 0).lqd(r35, r12, 16);
        a.andi(r36, r12, 15)
            .shufb(r36, r36, r36, r53)
            .a(r36, r36, r60);
        a.shufb(reg, r34, r35, r36).a(r12, r12, r24);
    }
    a.mov(r37, r55).mov(r38, r24).il(r39, 0).il(r40, 0);
    a.bind_label(digit);
    a.shufb(r41, r30, r31, r37)
        .shufb(r42, r32, r33, r37)
        .selb(r41, r41, r42, r54);
    a.rotm(r43, r40, r26).shl(r39, r39, r25).or(r39, r39, r43);
    a.shl(r40, r40, r25).or(r40, r40, r41);
    a.ai(r37, r37, -1).ai(r38, r38, -1).brnz(r38, digit);
    a.shufb(r41, r39, r40, r61).shufb(r42, r39, r40, r62);
    a.stqd(r41, r13, 0).stqd(r42, r13, 16);
    a.ai(r13, r13, 32).ai(r14, r14, -1).brnz(r14, group);
    a.il(r11, (PACK_WORDS * 8) as i16)
        .sync()
        .mfc_dma(r7, r0, r5, r11, r0, r3);
}

// The first surface or light job also uploads the immutable state table.
// Both callers wait for its tag along with the column data before lookup.
fn state_table(a: &mut SpuAsm) {
    const _: () = assert!(STATE_BYTES == 4 * 16384);
    let resident = a.create_label();
    a.ila(r24, STATES as u32).brnz(r100, resident);
    a.ila(r12, ((HEADER + STATE_OFFSET) * 4) as u32)
        .a(r12, r12, r4);
    a.mov(r13, r24).il(r14, 16384);
    for _ in 0..4 {
        a.mfc_dma(r13, r0, r12, r14, r0, r2)
            .a(r13, r13, r14)
            .a(r12, r12, r14);
    }
    a.il(r100, 1).bind_label(resident);
    // Build [0,0,0,id0, 0,0,0,id1, ...] from the preferred bytes.
    a.li32(r50, 0x8080_8000).li32(r51, 0x8080_8010);
    a.fsmbi(r52, 0x0f0f).selb(r50, r50, r51, r52);
    a.fsmbi(r37, 0x00ff);
}

// Gather four packed property bytes for state IDs in r30 into r35.
fn gather_states(a: &mut SpuAsm) {
    for reg in [r31, r32, r33, r34] {
        a.lqx(reg, r24, r30)
            .rotqby(reg, reg, r30)
            .rotqbyi(r30, r30, 4);
    }
    a.shufb(r35, r31, r32, r50).shufb(r36, r33, r34, r50);
    a.selb(r35, r35, r36, r37);
}

fn skylight(a: &mut SpuAsm) {
    const _: () = assert!(SKY_LEVELS == 8);
    let group = a.create_label();
    let level = a.create_label();
    state_table(a);
    a.a(r12, r4, r8).il(r11, (SKY_INPUT * 4) as i16);
    a.mfc_dma(r7, r0, r12, r11, r0, r2);
    a.il(r53, 15).il(r54, 1).il(r55, (SKY_COLUMNS * 4) as i16);
    a.il(r16, (SKY_COLUMNS / 4) as i16)
        .mov(r17, r7)
        .mov(r18, r7);
    a.mfc_wait_tag(r1, r15);
    a.bind_label(group)
        .mov(r25, r53)
        .il(r26, 0)
        .il(r27, 0)
        .il(r28, SKY_LEVELS as i16)
        .mov(r29, r17);
    a.bind_label(level).lqd(r30, r29, 0);
    gather_states(a);
    a.andi(r35, r35, OPACITY_MASK as i16);
    // Shapes and any column that still has light after eight steps need
    // the PPU's full descent. Nothing below the first zero is observable.
    a.cgti(r38, r35, 15)
        .cgti(r39, r25, 0)
        .and(r38, r38, r39)
        .or(r27, r27, r38);
    a.ceqi(r40, r35, 0).ceqi(r41, r25, 15).andc(r40, r40, r41);
    a.selb(r35, r35, r54, r40)
        .sf(r42, r35, r25)
        .cgti(r43, r42, 0)
        .and(r25, r42, r43);
    a.shli(r26, r26, 4).or(r26, r26, r25);
    a.a(r29, r29, r55).ai(r28, r28, -1).brnz(r28, level);
    a.cgti(r39, r25, 0)
        .or(r26, r26, r39)
        .or(r26, r26, r27)
        .stqd(r26, r18, 0);
    a.ai(r17, r17, 16)
        .ai(r18, r18, 16)
        .ai(r16, r16, -1)
        .brnz(r16, group);
    a.sync().mfc_dma(r7, r0, r5, r55, r0, r3);
}

// One X strip, with 16 adjacent Z values at each Y. Keep all four groups
// of counters live across the row and reuse the input as the return buffer.
fn surface(a: &mut SpuAsm) {
    const HALF: usize = WIDTH * ROW_UNIT * 4 / 2;
    const _: () = assert!(WIDTH == 16 && HALF <= 511 && WIDTH * MAX_HEIGHT * 4 <= 32768);
    let up = a.create_label();
    let down = a.create_label();
    state_table(a);
    a.mpyi(r11, r10, HALF as i16)
        .mpyi(r10, r10, ROW_UNIT as i16);
    // Mailbox reads populate only the preferred word. All four lanes use Y.
    a.li32(r15, 0x0001_0203).shufb(r10, r10, r10, r15);
    a.a(r12, r4, r8).a(r13, r12, r11).a(r14, r7, r11);
    a.mfc_dma(r7, r0, r12, r11, r0, r2)
        .mfc_dma(r14, r0, r13, r11, r0, r2);
    a.mov(r16, r7).mov(r17, r10).il(r18, 1);
    for reg in [r40, r41, r42, r43, r44, r45, r46, r47] {
        a.il(reg, 0);
    }
    a.mfc_wait_tag(r1, r15);
    // Zero below means no boundary before the bottom of the world. The
    // PPU expands it using Pumpkin's WAY_BELOW_MIN_Y sentinel.
    a.bind_label(up);
    for (at, below) in [(0, r40), (16, r41), (32, r42), (48, r43)] {
        a.lqd(r30, r16, at);
        gather_states(a);
        a.rotmi(r30, r35, -STATE_SHIFT).shli(r31, below, FIELD_BITS);
        a.or(r31, r31, r30).stqd(r31, r16, at);
        a.cgti(r32, below, 0).sf(below, r32, below);
        a.andi(r33, r30, BOUNDARY as i16).cgti(r33, r33, 0);
        a.selb(below, below, r18, r33);
    }
    a.ai(r16, r16, 64).ai(r17, r17, -1).brnz(r17, up);
    for reg in [r40, r41, r42, r43] {
        a.il(reg, 0);
    }
    a.bind_label(down).ai(r16, r16, -64);
    for (at, above, fluid) in [
        (0, r40, r44),
        (16, r41, r45),
        (32, r42, r46),
        (48, r43, r47),
    ] {
        a.lqd(r30, r16, at).andi(r31, r30, (BOUNDARY - 1) as i16);
        a.ceqi(r32, r31, 0)
            .ceqi(r33, r31, LIQUID as i16)
            .ceqi(r34, r31, SOLID as i16);
        a.andc(above, above, r32).sf(above, r34, above);
        a.andc(fluid, fluid, r32)
            .ceqi(r35, fluid, 0)
            .and(r35, r35, r33);
        a.selb(fluid, fluid, r10, r35);
        a.andi(r36, r30, -(BOUNDARY as i16)).or(r36, r36, above);
        a.shli(r37, fluid, FIELD_BITS * 2).or(r36, r36, r37);
        a.and(r36, r36, r34).stqd(r36, r16, at);
    }
    a.ai(r10, r10, -1).brnz(r10, down);
    a.a(r13, r5, r11)
        .sync()
        .mfc_dma(r7, r0, r5, r11, r0, r3)
        .mfc_dma(r14, r0, r13, r11, r0, r3);
}

fn place_columns(a: &mut SpuAsm, ranked: bool) {
    let column = a.create_label();
    let row = a.create_label();
    a.bind_label(column).mov(r17, r10).mov(r18, r20);
    if ranked {
        a.lqd(r54, r46, 0).ai(r46, r46, 16);
        a.shufb(r55, r54, r54, r50).shufb(r56, r54, r54, r51);
        a.rotqbyi(r57, r54, 8).a(r57, r57, r48);
    }
    a.bind_label(row).lqd(r30, r12, 0);
    // Signed word comparison implements density > 0 for both signs of
    // zero and subnormals. Return non-finite samples to the PPU.
    a.cgti(r31, r30, 0).andc(r32, r30, r22).clgt(r32, r32, r23);
    a.cgt(r33, r26, r18).selb(r34, r25, r21, r33);
    a.selb(r35, r34, r24, r31).or(r35, r35, r32);
    if ranked {
        rank_fluid(a);
    }
    a.stqd(r35, r12, 0);
    a.ai(r18, r18, 4)
        .ai(r12, r12, 16)
        .ai(r17, r17, -1)
        .brnz(r17, row);
    a.ai(r16, r16, -1).brnz(r16, column);
}

fn rank_fluid(a: &mut SpuAsm) {
    let skip = a.create_label();
    let layer = a.create_label();
    // Skip quads containing only definite stone or air.
    a.ceqi(r58, r35, -1).andc(r58, r58, r32);
    a.rotqbyi(r59, r58, 4)
        .or(r59, r59, r58)
        .rotqbyi(r60, r59, 8)
        .or(r60, r60, r59)
        .brz(r60, skip);
    // Accept only lanes using the first Y lane's layer. Others keep the PPU sentinel.
    a.shli(r60, r18, 2)
        .lqx(r61, r47, r60)
        .ceqi(r62, r61, -1)
        .brnz(r62, skip)
        .shufb(r62, r61, r61, r50)
        .ceq(r63, r61, r62)
        .and(r58, r58, r63);
    a.a(r64, r57, r61).ai(r64, r64, 32).a(r65, r49, r18);
    a.il(r66, 3).il(r67, 0);
    for r in [r70, r71, r72, r73] {
        a.ilhu(r, 0x7fff);
    }
    a.bind_label(layer);
    // Match random_positions_for_pos from the top layer down. A 4-bit index
    // below the distance preserves the original stable order for equal distances.
    for offset in [r45, r44, r43, r0] {
        a.lqx(r74, r64, offset);
        a.shufb(r75, r74, r74, r50)
            .shufb(r76, r74, r74, r51)
            .shufb(r77, r74, r74, r52);
        a.sf(r75, r55, r75).sf(r76, r65, r76).sf(r77, r56, r77);
        a.mpy(r78, r75, r75)
            .mpya(r78, r76, r76, r78)
            .mpya(r78, r77, r77, r78);
        a.shli(r78, r78, 4).or(r78, r78, r67).ai(r67, r67, 1);
        // Insert into the four smallest keys, carrying each displaced key forward.
        let (mut x, mut y) = (r78, r79);
        for (idx, c) in [r70, r71, r72, r73].into_iter().enumerate() {
            a.cgt(r80, c, x);
            if idx != 3 {
                a.selb(y, x, c, r80);
            }
            a.selb(c, c, x, r80);
            std::mem::swap(&mut x, &mut y);
        }
    }
    a.ai(r64, r64, -16).ai(r66, r66, -1).brnz(r66, layer);
    // High halfword 1 marks an order. The low four nibbles select sample points.
    a.mov(r78, r53);
    for (i, c) in [r70, r71, r72, r73].into_iter().enumerate() {
        a.andi(r79, c, 15)
            .shli(r79, r79, (i * 4) as i8)
            .or(r78, r78, r79);
    }
    a.selb(r35, r35, r78, r58);
    a.bind_label(skip);
}
