//! Select default solid and guaranteed air IDs. Aquifer candidates are
//! marked for the original PPU sampler. The DMA buffer is reused in place.
use crate::terrain_layout::{CELLS, COLUMNS, HEADER, MAX_HEIGHT, ROW_UNIT};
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
    a.mfc_dma(r6, r0, r4, r8, r0, r2).andi(r10, r9, 255);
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
    a.mfc_wait_tag(r1, r15)
        .wrch(channels::SPU_WrOutMbox, r9)
        .br(job);
    a.bind_label(stop).stop(0x2000).align_16();
    a.bind_label(indices);
    for y in 0..4 {
        a.emit_raw(y);
    }
    a.try_finish()
}
