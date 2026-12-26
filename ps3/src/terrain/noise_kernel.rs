//! Limit fields and ordinary Perlin batches share the same corner and rounding code.
//! The lanes evaluate the near and far Z corners of one point.
use crate::{
    kernel::{FESD, FRDS, convert, lerp, round, round_batch},
    terrain_layout::{
        AMP, COORD_SHIFT, FLAT_CACHE, FLAT_PAGE, GRAD, GRID, LAYER_COUNT, MAX_Y, NOISE_IN,
        NOISE_OUT, PAGE, REFRESH, ROW_BITS, TABLES, X, Y, Z,
    },
};
use ps3_spu_asm::{AsmError, Reg, SpuAsm, channels, mfc, regs::*};

// Each entry supplies a destination, a table index and a scratch register.
fn lookup(a: &mut SpuAsm, table: Reg, entries: &[(Reg, Reg, Reg)]) {
    for &(_, index, offset) in entries {
        a.andi(offset, index, 255);
    }
    for &(_, _, offset) in entries {
        a.shli(offset, offset, 2);
    }
    for &(dst, _, offset) in entries {
        a.lqx(dst, table, offset);
    }
    for &(dst, _, offset) in entries {
        a.rotqby(dst, dst, offset);
    }
}

fn alpha(a: &mut SpuAsm, dst: Reg, axis: Reg) {
    a.shufb(dst, axis, axis, r79);
    convert(a, FESD, dst, dst);
}

fn publish(a: &mut SpuAsm, value: Reg) {
    a.stqd(value, r96, 0)
        .sync()
        .mfc_dma(r96, r0, r95, r97, r0, r3)
        .mfc_wait_tag(r1, r15);
}

pub fn assemble(managed: bool) -> Result<Vec<u8>, AsmError> {
    const INPUT: u32 = 0x2000;
    const SUM: u32 = INPUT + (NOISE_IN * 4) as u32;
    const OUTPUT: u32 = SUM + (NOISE_OUT * 16) as u32;
    const _: () = assert!(NOISE_IN * 4 == 65536 && OUTPUT as usize + NOISE_OUT * 4 <= FLAT_CACHE);

    let mut a = SpuAsm::new();
    let job = a.create_label();
    let stop = a.create_label();
    let cached = a.create_label();
    let normal = a.create_label();
    let last = a.create_label();
    let upload = a.create_label();
    let evaluate = a.create_label();
    let octave = a.create_label();
    let z = a.create_label();
    let x = a.create_label();
    let y = a.create_label();
    let pack = a.create_label();

    a.il(r0, 0)
        .il(r1, 1)
        .il(r2, mfc::GET_CMD as i16)
        .il(r3, mfc::PUT_CMD as i16);
    a.lqa(r4, 0x1000).rotqbyi(r5, r4, 4);
    if managed {
        a.rotqbyi(r95, r4, 8).ila(r96, 0x1010).il(r97, 4);
        publish(&mut a, r1);
    }
    a.ila(r6, INPUT).ila(r7, SUM).il(r8, 16384);
    a.il(r92, (PAGE * 4) as i16).il(r14, (GRAD * 4) as i16);
    a.ilhu(r71, 0x8000).ila(r72, OUTPUT);
    let masks = [
        // Masks consumed by the same binary32 rounding code as the interpolator.
        (r65, [0, 1, 0, 1]),
        (r66, [0, 0x0fff_ffff, 0, 0x0fff_ffff]),
        (r67, [u32::MAX, 0xe000_0000, u32::MAX, 0xe000_0000]),
        (r79, [0x0c0d0e0f; 4]),
        // X and Y displacements, then both Z displacements for each XY corner.
        (r80, [0x04050607, 0x08090a0b, 0x14151617, 0x18191a1b]),
        (r81, [0x00010203, 0x08090a0b, 0x14151617, 0x18191a1b]),
        (r82, [0x04050607, 0x08090a0b, 0x14151617, 0x18191a1b]),
        (r83, [0x00010203, 0x0c0d0e0f, 0x14151617, 0x18191a1b]),
        (r84, [0x04050607, 0x0c0d0e0f, 0x14151617, 0x18191a1b]),
        (r85, [0, 0x01010101, 0x02020202, 0x03030303]),
        (r86, [0x00010203; 4]),
        (r87, [0x00010203, 0x10111213, 0, 0]),
        (r88, [0x00010203, 0x04050607, 0x10111213, 0x14151617]),
    ];
    let labels = masks.map(|(reg, _)| {
        let label = a.create_label();
        a.lqa(reg, label);
        label
    });

    a.bind_label(job)
        .rdch(r9, channels::SPU_RdInMbox)
        .brz(r9, stop);
    a.mov(r12, r6).mov(r13, r4);
    a.andi(r10, r9, (REFRESH - 1) as i16)
        .cgti(r15, r10, MAX_Y as i16)
        .brnz(r15, normal);
    a.mfc_dma(r6, r0, r4, r8, r0, r2);
    for transfer in 1..(NOISE_IN * 4 / 16384) {
        if transfer == TABLES * 4 / 16384 {
            a.andi(r15, r9, REFRESH as i16).brz(r15, cached);
        }
        a.a(r12, r12, r8)
            .a(r13, r13, r8)
            .mfc_dma(r12, r0, r13, r8, r0, r2);
    }
    a.bind_label(cached).ila(r29, INPUT + (TABLES * 4) as u32);
    a.mov(r11, r92)
        .il(r90, GRID as i16)
        .il(r91, GRID as i16)
        .mov(r19, r6);
    a.mfc_wait_tag(r1, r15)
        .lqd(r89, r6, (LAYER_COUNT * 4) as i16)
        .br(evaluate);

    // Normal-noise tables have their own local-store range. A surface job
    // can never evict the limit tables, even if the reply is late.
    a.bind_label(normal)
        .ai(r15, r10, -(MAX_Y as i16))
        .shli(r15, r15, COORD_SHIFT)
        .cgt(r21, r15, r8)
        .brz(r21, last);
    a.mfc_dma(r12, r0, r13, r8, r0, r2)
        .a(r12, r6, r8)
        .a(r13, r4, r8)
        .sf(r15, r8, r15);
    a.bind_label(last)
        .mfc_dma(r12, r0, r13, r15, r0, r2)
        .mfc_wait_tag(r1, r15);
    a.lqd(r89, r6, 0)
        .rotqbyi(r29, r89, 4)
        .rotqbyi(r90, r89, 8)
        .rotqbyi(r91, r89, 12);
    // High bits hold the number of extra Y quadwords after the first.
    a.rotmi(r10, r90, -ROW_BITS)
        .andi(r90, r90, (1 << ROW_BITS) - 1)
        .shli(r11, r10, 4)
        .il(r15, (FLAT_PAGE * 4) as i16)
        .a(r11, r11, r15)
        .ai(r10, r10, 1)
        .ai(r19, r6, 16);
    a.andi(r15, r9, REFRESH as i16).brz(r15, evaluate);
    a.ila(r13, (NOISE_IN * 4) as u32).a(r13, r4, r13);
    a.mov(r12, r29).mov(r15, r89);
    a.bind_label(upload)
        .mfc_dma(r12, r0, r13, r92, r0, r2)
        .a(r12, r12, r92)
        .a(r13, r13, r92)
        .ai(r15, r15, -1)
        .brnz(r15, upload);
    a.mfc_wait_tag(r1, r15);
    // A single X per row is a list of shifted (X,Z) pairs. Advance
    // both axes together, unlike the Cartesian grid used for terrain.
    a.bind_label(evaluate).mov(r34, r89).ceqi(r94, r91, 1);
    a.mpy(r73, r90, r91).mpy(r73, r73, r10);
    a.bind_label(octave)
        .mov(r35, r7)
        .mov(r16, r19)
        .mov(r31, r90);
    a.lqd(r23, r19, (AMP * 4) as i16);
    convert(&mut a, FESD, r23, r23);
    a.a(r27, r29, r14).ceq(r63, r34, r89);
    a.bind_label(z).lqd(r22, r16, (Z * 4) as i16);
    alpha(&mut a, r26, r22);
    a.selb(r17, r19, r16, r94).mov(r32, r91);
    a.bind_label(x).lqd(r20, r17, (X * 4) as i16);
    alpha(&mut a, r24, r20);
    a.rotmi(r28, r20, -8).mov(r18, r19).mov(r33, r10);
    a.bind_label(y).lqd(r21, r18, (Y * 4) as i16);
    alpha(&mut a, r25, r21);
    a.a(r37, r28, r21).a(r38, r20, r21);
    lookup(&mut a, r29, &[(r39, r37, r41), (r40, r38, r42)]);
    a.shufb(r44, r20, r21, r80);

    // Each gradient has two signed unit components. Select those terms from
    // [x, y, z, z-1] and its negation, avoiding all multiplies by 0 or ±1.
    // Four independent corners share the displacement vectors. Group the
    // loads, conversions and sums to overlap their instruction latencies.
    let corners = [
        (r52, r81, r98, r99, r100),
        (r53, r82, r101, r102, r103),
        (r54, r83, r104, r105, r106),
        (r55, r84, r107, r108, r109),
    ];
    a.rotmi(r52, r39, -8).rotmi(r53, r40, -8);
    a.a(r54, r39, r22).a(r55, r40, r22);
    a.a(r52, r52, r22).a(r53, r53, r22);
    for (_, mask, _, pos, _) in corners {
        a.shufb(pos, r44, r22, mask);
    }
    lookup(
        &mut a,
        r27,
        &corners.map(|(dst, _, off, _, _)| (dst, dst, off)),
    );
    for (_, _, _, pos, neg) in corners {
        a.xor(neg, pos, r71);
    }
    for (dst, _, _, _, _) in corners {
        a.shufb(dst, dst, dst, r85);
    }
    for (dst, _, _, _, _) in corners {
        a.or(dst, dst, r86);
    }
    for (dst, _, terms, pos, neg) in corners {
        a.shufb(terms, pos, neg, dst);
    }
    for (_, _, terms, _, neg) in corners {
        a.rotqbyi(neg, terms, 4);
    }
    for (_, _, terms, _, _) in corners {
        convert(&mut a, FESD, terms, terms);
    }
    for (_, _, _, _, neg) in corners {
        convert(&mut a, FESD, neg, neg);
    }
    for (dst, _, terms, _, neg) in corners {
        a.dfa(dst, terms, neg);
    }
    round_batch(&mut a, &corners.map(|(dst, _, a, b, c)| (dst, a, b, c)));

    let x_pair = [(r56, r98, r99, r100), (r57, r101, r102, r103)];
    a.dfs(r56, r53, r52).dfs(r57, r55, r54);
    round_batch(&mut a, &x_pair);
    a.dfm(r56, r56, r24).dfm(r57, r57, r24);
    round_batch(&mut a, &x_pair);
    a.dfa(r56, r52, r56).dfa(r57, r54, r57);
    round_batch(&mut a, &x_pair);
    lerp(&mut a, r58, r56, r57, r25);
    a.rotqbyi(r59, r58, 8);
    lerp(&mut a, r60, r58, r59, r26);
    a.dfm(r60, r60, r23);
    round(&mut a, r60);
    a.lqd(r61, r35, 0).andc(r61, r61, r63).dfa(r62, r61, r60);
    round(&mut a, r62);
    a.stqd(r62, r35, 0).ai(r35, r35, 16);
    a.ai(r18, r18, 16).ai(r33, r33, -1).brnz(r33, y);
    a.ai(r17, r17, 16).ai(r32, r32, -1).brnz(r32, x);
    a.ai(r16, r16, 16).ai(r31, r31, -1).brnz(r31, z);
    a.a(r19, r19, r11)
        .a(r29, r29, r92)
        .ai(r34, r34, -1)
        .brnz(r34, octave);

    // The PPU consumes only the valid words of the last quadword.
    a.ai(r73, r73, 3).rotmi(r73, r73, -2);
    a.shli(r74, r73, 4).mov(r35, r7).mov(r36, r72);
    a.bind_label(pack);
    for (reg, offset) in [(r52, 0), (r53, 16), (r54, 32), (r55, 48)] {
        a.lqd(reg, r35, offset);
        convert(&mut a, FRDS, reg, reg);
    }
    a.shufb(r56, r52, r53, r87).shufb(r57, r54, r55, r87);
    a.shufb(r58, r56, r57, r88).stqd(r58, r36, 0);
    a.ai(r35, r35, 64)
        .ai(r36, r36, 16)
        .ai(r73, r73, -1)
        .brnz(r73, pack);
    a.sync()
        .mfc_dma(r72, r0, r5, r74, r0, r3)
        .mfc_wait_tag(r1, r15);
    if managed {
        publish(&mut a, r9);
    } else {
        a.wrch(channels::SPU_WrOutMbox, r9);
    }
    a.br(job);
    a.bind_label(stop).stop(0x2000).align_16();
    for (label, (_, words)) in labels.into_iter().zip(masks) {
        a.bind_label(label);
        for word in words {
            a.emit_raw(word);
        }
    }
    a.try_finish()
}
