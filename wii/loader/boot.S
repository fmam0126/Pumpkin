/* The Homebrew Channel only loads sections in lower MEM1. Copy the small
 * decoder and payload to MEM2 before restoring Pumpkin to its linked address. */
.section .start,"ax"
.global _start
_start:
    bl PPCEarlyInit
    lis 3,__source@h
    ori 3,3,__source@l
    lis 4,__decoder@h
    ori 4,4,__decoder@l
    lis 5,__size@h
    ori 5,5,__size@l
    srwi 5,5,2
    mtctr 5
1:
    lwz 6,0(3)
    stw 6,0(4)
    addi 3,3,4
    addi 4,4,4
    bdnz 1b

    lis 3,__decoder@h
    ori 3,3,__decoder@l
    lis 4,__code_size@h
    ori 4,4,__code_size@l
    bl .Lpublish
    lis 1,0x9330
    addi 1,1,-16
    lis 12,launch@h
    ori 12,12,launch@l
    mtctr 12
    bctr

/* Publish newly written instructions before branching to them. */
.macro publish
    mr 5,3
    addi 4,4,31
    srwi 4,4,5
    mtctr 4
1:
    dcbst 0,5
    addi 5,5,32
    bdnz 1b
    sync
    mtctr 4
2:
    icbi 0,3
    addi 3,3,32
    bdnz 2b
    sync
    isync
    blr
.endm

.Lpublish:
    publish

.section .text.launch,"ax"
launch:
    lis 3,__payload@h
    ori 3,3,__payload@l
    lis 4,__payload_size@h
    ori 4,4,__payload_size@l
    bl unpack
    cmpwi 3,0
    beq .Linvalid
    lis 12,0x8000
    ori 12,12,0x3f00
    mtctr 12
    bctr
.Linvalid:
    b .Linvalid

.global sync_code
sync_code:
    publish
