//! Assemble the two-column SIMD interpolator on the build host.

use crate::layout::{
    CELL_XZ, CELL_Y, GRID_X, INPUT_FLOATS, MAX_CELLS_Y, OUTPUT_FLOATS, SQUEEZE, WIDTH,
};
use ps3_spu_asm::{AsmError, Reg, SpuAsm, channels, mfc, regs::*};

// The SDK assembler lacks these conversions. FESD widens the even words
// and FRDS packs exactly representable doubles into the same words.
pub(crate) fn convert(a: &mut SpuAsm, opcode: u32, dst: Reg, src: Reg) {
    a.emit_raw((opcode << 21) | (u32::from(src.index()) << 7) | u32::from(dst.index()));
}

pub(crate) const FESD: u32 = 0x3b8;
pub(crate) const FRDS: u32 = 0x3b9;

// Keep a widened f32 in each lane. FRDS can truncate in RPCS3, so round
// the 29 excess fraction bits explicitly. Adding half minus one plus the
// retained low bit breaks ties to even. Carry only into the paired high word.
pub(crate) fn round(a: &mut SpuAsm, reg: Reg) {
    round_batch(a, &[(reg, r68, r69, r70)]);
}

// Schedule independent lanes together to hide carry and shuffle latency.
// Each tuple contains a value and three temporary registers.
pub(crate) fn round_batch(a: &mut SpuAsm, regs: &[(Reg, Reg, Reg, Reg)]) {
    for &(value, bit, _, _) in regs {
        a.rotmi(bit, value, -29);
    }
    for &(_, bit, _, _) in regs {
        a.and(bit, bit, r65);
    }
    for &(_, bit, _, _) in regs {
        a.a(bit, bit, r66);
    }
    for &(value, bit, sum, _) in regs {
        a.a(sum, value, bit);
    }
    for &(value, _, sum, carry) in regs {
        a.clgt(carry, value, sum);
    }
    for &(_, _, _, carry) in regs {
        a.rotqbyi(carry, carry, 4);
    }
    for &(_, _, sum, carry) in regs {
        a.sf(sum, carry, sum);
    }
    for &(value, _, sum, _) in regs {
        a.and(value, sum, r67);
    }
}

// Mirror Pumpkin's f32 start + delta * (end - start) without FMA or
// the SPU single-precision instructions' truncation.
pub(crate) fn lerp(a: &mut SpuAsm, dst: Reg, start: Reg, end: Reg, delta: Reg) {
    a.dfs(dst, end, start);
    round(a, dst);
    a.dfm(dst, dst, delta);
    round(a, dst);
    a.dfa(dst, start, dst);
    round(a, dst);
}

// Match UnaryOperation::Squeeze on the rounded interpolation result. The
// quotient by 24 is either exact or at least 1/6 of a binary32 ulp from
// a midpoint, so a binary64 reciprocal suffices before rounding to f32.
fn squeeze(a: &mut SpuAsm, value: Reg) {
    convert(a, FESD, value, value);
    a.dfm(r81, value, value);
    round(a, r81);
    a.dfm(r81, r81, value);
    round(a, r81);
    a.dfm(r81, r81, r73);
    round(a, r81);
    a.dfm(value, value, r17).dfs(value, value, r81);
    round(a, value);
    convert(a, FRDS, value, value);
}

pub fn assemble() -> Result<Vec<u8>, AsmError> {
    const INPUT: i16 = 0x2000;
    const OUTPUT: i16 = 0x4000;
    const _: () = assert!(INPUT as usize + INPUT_FLOATS * 4 <= OUTPUT as usize);
    const _: () = assert!(OUTPUT as usize + OUTPUT_FLOATS * 4 <= 256 * 1024);
    const _: () = assert!(WIDTH == 16 && CELL_XZ == 4 && CELL_Y == 8 && MAX_CELLS_Y <= 64);

    let mut a = SpuAsm::new();
    let job = a.create_label();
    let stop = a.create_label();
    let z = a.create_label();
    let x = a.create_label();
    let pair = a.create_label();
    let y = a.create_label();
    let advance = a.create_label();
    let squeeze_loop = a.create_label();
    let send = a.create_label();
    let put = a.create_label();

    // The first two words at 0x1000 hold the input and output addresses.
    a.il(r0, 0).il(r1, 1).ilhu(r71, 0x8000);
    a.il(r2, mfc::GET_CMD as i16).il(r3, mfc::PUT_CMD as i16);
    a.lqa(r4, 0x1000).rotqbyi(r5, r4, 4);
    a.il(r6, INPUT)
        .il(r7, OUTPUT)
        .il(r8, (INPUT_FLOATS * 4) as i16);

    let coefficients = [
        (r16, [0.25_f64, 0.25]),
        (r17, [0.5, 0.5]),
        (r18, [0.0, 0.25]),
        (r19, [0.125, 0.125]),
        (r73, [1.0 / 24.0; 2]),
    ];
    let shuffles = [
        // Two scalar corner samples into the even words for FESD.
        (r20, [0x00010203, 0, 0x10111213, 0]),
        // Broadcast each endpoint of the X interpolation.
        (r21, [0x00010203, 0x04050607, 0x00010203, 0x04050607]),
        (r22, [0x08090a0b, 0x0c0d0e0f, 0x08090a0b, 0x0c0d0e0f]),
        // Transpose four FRDS pairs into contiguous Y runs.
        (r23, [0x00010203, 0x10111213, 0x08090a0b, 0x18191a1b]),
        (r24, [0x00010203, 0x04050607, 0x10111213, 0x14151617]),
        (r25, [0x08090a0b, 0x0c0d0e0f, 0x18191a1b, 0x1c1d1e1f]),
        (r65, [0, 1, 0, 1]),
        (r66, [0, 0x0fff_ffff, 0, 0x0fff_ffff]),
        (r67, [u32::MAX, 0xe000_0000, u32::MAX, 0xe000_0000]),
    ];
    let coeff_labels = coefficients.map(|(reg, _)| {
        let label = a.create_label();
        a.lqa(reg, label);
        label
    });
    let mask_labels = shuffles.map(|(reg, _)| {
        let label = a.create_label();
        a.lqa(reg, label);
        label
    });

    // The high bit of the command requests the final density transform.
    a.bind_label(job)
        .rdch(r9, channels::SPU_RdInMbox)
        .brz(r9, stop);
    a.mfc_dma(r6, r0, r4, r8, r0, r2);
    a.andi(r10, r9, (SQUEEZE - 1) as i16).ai(r61, r10, 1);
    a.shli(r11, r61, 2).mpyi(r12, r11, GRID_X as i16);
    a.shli(r13, r10, 5).shli(r14, r13, 3);
    a.mov(r32, r7).mov(r26, r0).il(r27, CELL_XZ as i16);
    a.mfc_wait_tag(r1, r15);

    // Four Z planes, four X cells in each, two adjacent X columns per lane pair.
    a.bind_label(z)
        .mov(r29, r6)
        .il(r28, (WIDTH / CELL_XZ) as i16);
    a.bind_label(x).mov(r30, r18).il(r31, 2);
    a.bind_label(pair).a(r33, r32, r13).mov(r60, r61);
    a.mov(r34, r29).a(r35, r29, r11);
    a.a(r36, r34, r12).a(r37, r35, r12);

    // Corner columns are Y-contiguous and may begin mid-quadword.
    a.bind_label(y);
    for (addr, value) in [(r34, r38), (r35, r39), (r36, r40), (r37, r41)] {
        a.lqd(value, addr, 0)
            .rotqby(value, value, addr)
            .ai(addr, addr, 4);
    }
    a.shufb(r42, r38, r39, r20).shufb(r43, r40, r41, r20);
    convert(&mut a, FESD, r42, r42);
    convert(&mut a, FESD, r43, r43);
    lerp(&mut a, r45, r42, r43, r26);
    a.shufb(r46, r45, r45, r21).shufb(r47, r45, r45, r22);
    lerp(&mut a, r48, r46, r47, r30);
    a.ceq(r44, r60, r61).brnz(r44, advance);

    // Vertical interpolation uses repeated rounded additions just like fill_cell.
    a.dfs(r50, r48, r49);
    round(&mut a, r50);
    a.dfm(r50, r50, r19);
    a.dfm(r51, r50, r0).dfa(r51, r49, r51);
    for offset in [0, 16] {
        for dst in [r52, r53, r54, r55] {
            convert(&mut a, FRDS, dst, r51);
            if offset == 0 && dst == r52 {
                // Only the initial sum can preserve a negative zero. Later
                // exact cancellations yield +0. RPCS3 Accurate XFloat can
                // pack -0 as -2, and SELB can lose its sign as well.
                a.ceq(r72, r51, r71)
                    .andc(dst, dst, r72)
                    .and(r72, r72, r71)
                    .or(dst, dst, r72);
            }
            if offset != 16 || dst != r55 {
                a.dfa(r51, r51, r50);
                round(&mut a, r51);
            }
        }
        a.shufb(r56, r52, r53, r23).shufb(r57, r54, r55, r23);
        a.shufb(r58, r56, r57, r24).shufb(r59, r56, r57, r25);
        a.stqd(r58, r32, offset).stqd(r59, r33, offset);
    }
    a.ai(r32, r32, 32).ai(r33, r33, 32);
    a.bind_label(advance)
        .mov(r49, r48)
        .ai(r60, r60, -1)
        .brnz(r60, y);
    a.mov(r32, r33)
        .dfa(r30, r30, r17)
        .ai(r31, r31, -1)
        .brnz(r31, pair);
    a.a(r29, r29, r11).ai(r28, r28, -1).brnz(r28, x);
    a.dfa(r26, r26, r16).ai(r27, r27, -1).brnz(r27, z);

    // Process the resident slab before its PUT. Limit the magnitude using
    // integer comparisons so both signed zeros and the exact endpoints survive.
    a.andi(r75, r9, SQUEEZE as i16).brz(r75, send);
    a.ilhu(r76, 0x3f80).mov(r77, r7).rotmi(r78, r14, -1);
    a.bind_label(squeeze_loop).lqd(r79, r77, 0);
    a.andc(r80, r79, r71).clgt(r80, r80, r76);
    a.and(r81, r79, r71)
        .or(r81, r81, r76)
        .selb(r79, r79, r81, r80);
    a.rotqbyi(r80, r79, 4);
    squeeze(&mut a, r79);
    squeeze(&mut a, r80);
    a.shufb(r79, r79, r80, r23).stqd(r79, r77, 0);
    a.ai(r77, r77, 16).ai(r78, r78, -1).brnz(r78, squeeze_loop);

    // Eight columns per PUT, at most 16 KiB. Echo only after all writes finish.
    a.bind_label(send)
        .mov(r62, r7)
        .mov(r63, r5)
        .il(r64, 8)
        .sync();
    a.bind_label(put).mfc_dma(r62, r0, r63, r14, r0, r3);
    a.a(r62, r62, r14)
        .a(r63, r63, r14)
        .ai(r64, r64, -1)
        .brnz(r64, put);
    a.mfc_wait_tag(r1, r15)
        .wrch(channels::SPU_WrOutMbox, r9)
        .br(job);
    a.bind_label(stop).stop(0x2000).align_16();

    for (label, (_, pair)) in coeff_labels.into_iter().zip(coefficients) {
        a.bind_label(label);
        for value in pair {
            let bits = value.to_bits();
            a.emit_raw((bits >> 32) as u32).emit_raw(bits as u32);
        }
    }
    for (label, (_, mask)) in mask_labels.into_iter().zip(shuffles) {
        a.bind_label(label);
        for word in mask {
            a.emit_raw(word);
        }
    }
    a.try_finish()
}
