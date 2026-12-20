//! Select default solid and guaranteed air IDs. Aquifer candidates are
//! marked for the original PPU sampler. The DMA buffer is reused in place.
use crate::{
    layout::WIDTH,
    terrain_layout::{
        BOUNDARY, CELLS, COLUMNS, FIELD_BITS, HEADER, LIQUID, MAX_HEIGHT, ROW_UNIT, SCAN, SOLID,
    },
};
use ps3_spu_asm::{AsmError, SpuAsm, channels, mfc, regs::*};

pub fn assemble() -> Result<Vec<u8>, AsmError> {
    const INPUT: usize = 0x2000;
    const DATA: usize = INPUT + HEADER * 4;
    const TRANSFERS: usize = 8;
    const _: () = assert!(DATA + CELLS * 4 <= 256 * 1024);
    const _: () = assert!(CELLS * 4 / TRANSFERS <= 16384);
    const _: () = assert!(MAX_HEIGHT / ROW_UNIT <= 255 && COLUMNS.is_multiple_of(TRANSFERS));

    let mut a = SpuAsm::new();
    let job = a.create_label();
    let stop = a.create_label();
    let get = a.create_label();
    let column = a.create_label();
    let row = a.create_label();
    let put = a.create_label();
    let indices = a.create_label();
    let scan = a.create_label();
    let reply = a.create_label();

    a.il(r0, 0)
        .il(r1, 1)
        .il(r2, mfc::GET_CMD as i16)
        .il(r3, mfc::PUT_CMD as i16);
    a.lqa(r4, 0x1000).rotqbyi(r5, r4, 4);
    a.ila(r6, INPUT as u32)
        .ila(r7, DATA as u32)
        .il(r8, (HEADER * 4) as i16);
    a.lqa(r20, indices)
        .il(r21, -1)
        .ilhu(r22, 0x8000)
        .li32(r23, 0x7f7f_ffff);

    a.bind_label(job)
        .rdch(r9, channels::SPU_RdInMbox)
        .brz(r9, stop);
    a.andi(r10, r9, (SCAN - 1) as i16)
        .andi(r15, r9, SCAN as i16)
        .brnz(r15, scan);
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

    a.lqd(r24, r6, 0).lqd(r25, r6, 16).lqd(r26, r6, 32);
    a.mov(r12, r7).il(r16, COLUMNS as i16);
    a.bind_label(column).mov(r17, r10).mov(r18, r20);
    a.bind_label(row).lqd(r30, r12, 0);
    // Signed word comparison implements density > 0 for both signs of
    // zero and subnormals. Return non-finite samples to the PPU.
    a.cgti(r31, r30, 0).andc(r32, r30, r22).clgt(r32, r32, r23);
    a.cgt(r33, r26, r18).selb(r34, r25, r21, r33);
    a.selb(r35, r34, r24, r31)
        .or(r35, r35, r32)
        .stqd(r35, r12, 0);
    a.ai(r18, r18, 4)
        .ai(r12, r12, 16)
        .ai(r17, r17, -1)
        .brnz(r17, row);
    a.ai(r16, r16, -1).brnz(r16, column);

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
    a.bind_label(stop).stop(0x2000).align_16();
    a.bind_label(indices);
    for y in 0..4 {
        a.emit_raw(y);
    }
    a.try_finish()
}

// One X strip, with 16 adjacent Z values at each Y. Keep all four groups
// of counters live across the row and reuse the input as the return buffer.
fn surface(a: &mut SpuAsm) {
    const HALF: usize = WIDTH * ROW_UNIT * 4 / 2;
    const _: () = assert!(WIDTH == 16 && HALF <= 511 && WIDTH * MAX_HEIGHT * 4 <= 32768);
    let up = a.create_label();
    let down = a.create_label();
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
        a.lqd(r30, r16, at).shli(r31, below, FIELD_BITS);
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
