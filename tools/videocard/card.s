| Declaration ROM and driver of Fridge68's own graphics card. It is no copy of
| a real card: screen memory from the start of the slot's 16 MB, registers at
| +$F00000 and this ROM at the end. See card.rs for the registers.
|
| Every size is a video sResource; its ID is also the display mode ID that the
| Display Manager uses. Only the chosen one is enabled.
|
| With MACII defined, this is the ROM for a Macintosh II. Its QuickDraw uses
| addresses while only 24 bits of them count. So the screen is where they work
| both ways, from $s00000 in the slot, and there is room for 6 MB.

        .text
        .org 0

        .macro  OFFS id, to             | list entry: ID and self-relative offset
        .long   ((\id) << 24) + ((\to - .) & 0xffffff)
        .endm
        .macro  WORD id, value
        .long   ((\id) << 24) + \value
        .endm
        .set    END, 0xff000000

        | All sizes: width, height and Apple's number for the timing, or 0.
        | Append only: the IDs are kept in the Mac's parameter RAM. The list
        | is also in card.rs.
        .macro  SIZES each
        \each   80, 640, 480, 150
        \each   81, 800, 600, 182
        \each   82, 832, 624, 170
        \each   83, 1024, 768, 190
        \each   84, 1152, 870, 220
        \each   85, 1280, 720, 0
        \each   86, 1280, 800, 0
        \each   87, 1280, 1024, 260
        \each   88, 1440, 900, 0
        \each   89, 1600, 900, 0
        \each   8a, 1600, 1200, 280
        \each   8b, 1680, 1050, 0
        \each   8c, 1920, 1080, 0
        \each   8d, 1920, 1200, 0
        \each   8e, 2560, 1440, 0
        .endm
        .set    FIRST, 0x80
        .ifndef STARTDEPTH
        .set    STARTDEPTH, 3
        .endif
        .set    COUNT, 15
        .ifndef DEFAULT
        .set    DEFAULT, 0x83           | 1024 x 768
        .endif
        .set    DEPTHS, 6               | 1, 2, 4, 8, 16 and 32 bits
        .set    FLAGS, 6                | open at start, 32-bit addresses
        .ifdef  MACII
        .set    FLAGS, 2
        .endif

        | The last depth there is room for, from 0, in the symbol `most`
        .macro  MOST w, h
        .set    most, DEPTHS - 1
        .ifdef  MACII
        .if     \w * \h * 4 > 0x600000
        .set    most, 4
        .endif
        .if     \w * \h * 2 > 0x600000
        .set    most, 3
        .endif
        .endif
        .endm
        | The last one that fits in the 1 MB that 24-bit addresses can reach, of
        | those with a colour table: all that a Macintosh II can use before the
        | system has loaded 32-Bit QuickDraw.
        .macro  EARLY w, h
        .set    early, 3
        .rept   3
        .if     (\w * \h) << early > 0x800000
        .set    early, early - 1
        .endif
        .endr
        .endm

        .set    REGS, 0xf00000          | registers, all long words
        .set    MODE, 4                 | size << 8 | depth
        .set    ENABLE, 8               | vertical blanking interrupts
        .set    PENDING, 12             | any write clears it
        .set    INDEX, 16               | of the colour to read
        .set    COLOR, 20               | read; written with the index on top
        .set    GAMMA, 24               | write: index, red, green, blue
        .set    GRAYS, 28               | show brightness only

        .set    FILL, 32                | any write makes the screen gray

        .set    MMU32, 0xcb2            | low memory: addresses have 32 bits
        .set    JVBLTask, 0xd28
        .set    JIODone, 0x8fc

| ---- lists for the Slot Manager --------------------------------------------------

directory:
        OFFS    1, board
        .macro  DIRECT id, w, h, t
        OFFS    0x\id, video\id
        .endm
        SIZES   DIRECT
        .long   END

board:
        OFFS    1, boardType
        OFFS    2, boardName
        WORD    32, 0xf680              | BoardId: not one that Apple gave out
        OFFS    34, primaryInit
        OFFS    36, vendor
        OFFS    65, sizeNames
        .long   END
boardType:
        .word   1, 0, 0, 0
boardName:
        .asciz  "Fridge68 Graphics Card"
        .balign 2
vendor:
        OFFS    1, vendorName
        OFFS    3, vendorRev
        .long   END
vendorName:
        .asciz  "Fridge68"
        .balign 2
vendorRev:
        .asciz  "1"
        .balign 2

sizeNames:
        .macro  NAMED id, w, h, t
        OFFS    0x\id, name\id
        .endm
        SIZES   NAMED
        .long   END
        .macro  NAME id, w, h, t
name\id: .long  9f - name\id
        .word   0
        .asciz  "\w x \h"
        .balign 2
9:
        .endm
        SIZES   NAME

videoType:
        .word   3, 1, 1, 0xf680         | display, video, Apple interface, ours
videoName:
        .asciz  "Display_Video_Fridge68"
        .balign 2
baseOffset:
        .long   0
frameLength:
        .long   0xf00000

        .macro  DEPTH w, h, bits, type, count, size
        | mode list and video parameters
1:      OFFS    1, 2f
        WORD    3, 1                    | pages
        WORD    4, (\type >> 3)         | 0 with a colour table, 2 direct
        .long   END
2:      .long   46
        .long   0
        .word   ((\w * \bits / 8 + 15) / 16) * 16
        .word   0, 0, \h, \w
        .word   0, 0                    | also on Apple cards: 4 breaks menus
        .long   0
        .long   0x480000, 0x480000      | 72 dpi
        .word   \type, \bits, \count, \size
        .long   0
        .endm
        .macro  VIDEO id, w, h, t
video\id:
        OFFS    1, videoType
        OFFS    2, videoName
        OFFS    4, drivers
        WORD    7, FLAGS
        WORD    8, 1                    | hardware device ID
        OFFS    10, baseOffset
        OFFS    11, frameLength
        .set    n, 0
        MOST    \w, \h
        .rept   most + 1
        OFFS    128 + n, modes\id + n * 62
        .set    n, n + 1
        .endr
        .long   END
modes\id:
        DEPTH   \w, \h, 1, 0, 1, 1
        DEPTH   \w, \h, 2, 0, 1, 2
        DEPTH   \w, \h, 4, 0, 1, 4
        DEPTH   \w, \h, 8, 0, 1, 8
        DEPTH   \w, \h, 16, 16, 3, 5
        DEPTH   \w, \h, 32, 16, 3, 8
        .endm
        SIZES   VIDEO

drivers:
        OFFS    2, driver               | for the 68020 and up
        .long   END

| ---- run once by the Slot Manager ------------------------------------------------

        | Slot Manager calls: the number in D0, A0 = the parameter block
        .macro  SLOT number
        moveq   #\number, d0
        .word   0xa06e
        .endm
        .set    spsPointer, 4
        .set    spParamData, 24
        .set    spRefNum, 38
        .set    spSlot, 49
        .set    spID, 50
        .set    spSize, 56
        | After this, A0 is a parameter block with zeros on the stack.
        .macro  NEWBLOCK
        moveq   #spSize / 4 - 1, d0
77:     clr.l   -(sp)
        dbra    d0, 77b
        move.l  sp, a0
        .endm

primaryInit:
        .long   primaryEnd - primaryInit
        .byte   2, 2                    | revision, 68020
        .word   0
        .long   init - .
init:
        movem.l d1-d4/a0-a4, -(sp)
        move.l  a0, a4
        moveq   #0, d4
        move.b  (a4), d4                | slot
        | parameter RAM: board ID, depth, size, four free bytes
        subq.l  #8, sp
        move.l  sp, a3
        NEWBLOCK
        move.b  d4, spSlot(a0)
        move.l  a3, (a0)
        SLOT    17                      | sReadPRAMRec
        move.b  3(a3), d3
        move.b  d3, d0
        sub.b   #FIRST, d0
        cmp.b   #COUNT, d0
        blo     1f
        move.b  #DEFAULT, d3
        move.b  d3, 3(a3)
        move.b  #128 + STARTDEPTH, 2(a3)
        move.l  a3, spsPointer(a0)
        SLOT    18                      | sPutPRAMRec
1:
        .ifdef  MACII
        moveq   #0, d0
        move.b  d3, d0
        sub.b   #FIRST, d0
        move.b  earlyDepths(pc, d0.w), d0
        cmp.b   2(a3), d0
        bhs     1f
        move.b  d0, 2(a3)
        move.l  a3, spsPointer(a0)
        SLOT    18                      | sPutPRAMRec
1:
        .endif
        | only this size stays enabled
        moveq   #COUNT - 1, d2
2:      move.b  d2, d0
        add.b   #FIRST, d0
        cmp.b   d3, d0
        beq     3f
        move.b  d4, spSlot(a0)
        move.b  d0, spID(a0)
        clr.b   51(a0)
        moveq   #1, d0
        move.l  d0, spParamData(a0)
        SLOT    9                       | sSetSRsrcState
        beq     3f
        | The older ROMs can only forget it.
        move.b  d4, spSlot(a0)
        move.b  d2, d0
        add.b   #FIRST, d0
        move.b  d0, spID(a0)
        clr.b   51(a0)
        SLOT    49                      | sDeleteSRTRec
3:      dbra    d2, 2b
        lea     spSize + 8(sp), sp

        moveq   #0, d0
        move.b  d4, d0
        or.b    #0xf0, d0
        ror.l   #8, d0
        move.l  d0, a2                  | screen memory
        lea     REGS(a2), a3
        moveq   #1, d0
        .word   0xa05d                  | _SwapMMUMode
        move.b  d0, d2
        clr.l   ENABLE(a3)
        clr.l   PENDING(a3)
        moveq   #0, d0
        move.b  d3, d0
        sub.b   #FIRST, d0
        lsl.w   #8, d0
        move.l  d0, MODE(a3)
        move.l  #0x00ffffff, COLOR(a3)
        move.l  #0x01000000, COLOR(a3)
        clr.l   FILL(a3)
        move.b  d2, d0
        .word   0xa05d
        clr.w   2(a4)                   | seStatus: all is well
        movem.l (sp)+, d1-d4/a0-a4
        rts
        .ifdef  MACII
        .macro  EARLYDEPTH id, w, h, t
        EARLY   \w, \h
        .byte   128 + early
        .endm
earlyDepths:
        SIZES   EARLYDEPTH
        .balign 2
        .endif
primaryEnd:
        .balign 4

| ---- the driver ------------------------------------------------------------------

driver:
        .long   driverEnd - driver
drvr:
        .word   0x4c00                  | control, status, stay locked
        .word   0, 0, 0
        .word   open - drvr
        .word   ioDone - drvr           | prime: nothing to do
        .word   doControl - drvr
        .word   doStatus - drvr
        .word   close - drvr
        .byte   nameEnd - name
name:   .ascii  ".Display_Video_Fridge68"
nameEnd:
        .balign 2

| Private storage, in a locked block that dCtlStorage points to through a handle
        .set    qElem, 0                | slot interrupt queue element, 16 bytes
        .set    regs, 16
        .set    base, 20                | screen memory
        .set    depth, 24               | word, 128 to 133
        .set    size, 26                | word, ID of the size
        .set    gray, 28
        .set    vblOff, 29
        .set    slot, 30
        .set    gammaTable, 32          | header of 12 bytes, up to 3 * 256
        .set    storage, 32 + 12 + 768

        | A 24-bit Memory Manager keeps flags in the top byte of addresses.
        .macro  CLEAN from, to
        move.l  \from, d0
        .word   0xa055                  | _StripAddress
        move.l  d0, \to
        .endm

        .set    dCtlStorage, 20
        .set    dCtlRefNum, 24
        .set    dCtlSlot, 40
        .set    dCtlSlotId, 41
        .set    csCode, 26
        .set    csParam, 28

open:
        movem.l d1-d3/a0-a4, -(sp)
        move.l  a1, a4
        move.l  #storage, d0
        .word   0xa722                  | _NewHandle ,Sys,Clear
        bne     openFailed
        move.l  a0, dCtlStorage(a4)
        .word   0xa064                  | _MoveHHi
        .word   0xa029                  | _HLock
        CLEAN   (a0), a3
        moveq   #0, d0
        move.b  dCtlSlot(a4), d0
        move.b  d0, slot(a3)
        or.b    #0xf0, d0
        ror.l   #8, d0
        move.l  d0, a0
        add.l   #REGS, a0
        move.l  a0, regs(a3)
        .ifdef  MACII
        move.b  slot(a3), d1
        lsl.b   #4, d1
        swap    d0
        move.b  d1, d0
        swap    d0
        .endif
        move.l  d0, base(a3)
        move.w  #128, depth(a3)
        moveq   #0, d0
        move.b  dCtlSlotId(a4), d0
        cmp.b   #FIRST, d0
        blo     1f
        cmp.b   #FIRST + COUNT, d0
        blo     2f
1:      move.w  #DEFAULT, d0
2:      move.w  d0, size(a3)
        bsr     linear
        move.w  #6, 4(a3)               | sqType
        lea     blank(pc), a0
        move.l  a0, 8(a3)
        move.l  a3, 12(a3)              | passed to the handler in A1
        moveq   #0, d0
        move.b  slot(a3), d0
        move.l  a3, a0
        .word   0xa075                  | _SIntInstall
        bne     openFailed
        bsr     setHardware
        moveq   #1, d1
        bsr     setBlanking
        movem.l (sp)+, d1-d3/a0-a4
        moveq   #0, d0
        rts
openFailed:
        movem.l (sp)+, d1-d3/a0-a4
        moveq   #-23, d0                | openErr
        rts

close:
        movem.l d1-d3/a0-a4, -(sp)
        move.l  a1, a4
        move.l  dCtlStorage(a4), a0
        CLEAN   (a0), a3
        moveq   #0, d1
        bsr     setBlanking
        moveq   #0, d0
        move.b  slot(a3), d0
        move.l  a3, a0
        .word   0xa076                  | _SIntRemove
        move.l  dCtlStorage(a4), a0
        .word   0xa023                  | _DisposHandle
        clr.l   dCtlStorage(a4)
        movem.l (sp)+, d1-d3/a0-a4
        moveq   #0, d0
        rts

| The registers are out of reach with 24-bit addresses. Between these two, A4 is
| where they are, and D3 how to go back. Nothing else but D0 changes.
enter:
        movem.l d1-d2/a0-a1, -(sp)
        moveq   #1, d0
        .word   0xa05d                  | _SwapMMUMode
        move.b  d0, d3
        movem.l (sp)+, d1-d2/a0-a1
        move.l  regs(a3), a4
        rts
leave:
        movem.l d1-d2/a0-a1, -(sp)
        move.b  d3, d0
        .word   0xa05d
        movem.l (sp)+, d1-d2/a0-a1
        rts

| Interrupts of the vertical blanking on or off, by D1. All of these leave
| everything but D0 alone.
setBlanking:
        movem.l d3/a4, -(sp)
        bsr     enter
        move.l  d1, ENABLE(a4)
        bsr     leave
        movem.l (sp)+, d3/a4
        rts
| Size and depth
setHardware:
        movem.l d1/d3/a4, -(sp)
        bsr     enter
        move.w  size(a3), d1
        sub.w   #FIRST, d1
        lsl.w   #8, d1
        move.b  depth + 1(a3), d1
        and.w   #0xff0f, d1
        ext.l   d1
        move.l  d1, MODE(a4)
        bsr     leave
        movem.l (sp)+, d1/d3/a4
        rts
fill:
        movem.l d3/a4, -(sp)
        bsr     enter
        clr.l   FILL(a4)
        bsr     leave
        movem.l (sp)+, d3/a4
        rts

| Slot interrupt: A1 = storage. Returns D0 not zero.
blank:
        movem.l d1-d3/a0/a2-a4, -(sp)
        move.l  a1, a3
        tst.b   MMU32.w
        beq     1f
        move.l  regs(a3), a4
        clr.l   PENDING(a4)
        bra     2f
1:      bsr     enter
        clr.l   PENDING(a4)
        bsr     leave
2:      moveq   #0, d0
        move.b  slot(a3), d0
        move.l  JVBLTask.w, a0
        jsr     (a0)
        movem.l (sp)+, d1-d3/a0/a2-a4
        moveq   #1, d0
        rts

| ---- gamma: how bright each value is ---------------------------------------------

linear:
        movem.l d0/a0, -(sp)
        lea     gammaTable(a3), a0
        clr.l   (a0)+                   | version, type
        move.l  #1, (a0)+               | no formula, one channel
        move.l  #0x01000008, (a0)+      | 256 values of 8 bits
        moveq   #0, d0
1:      move.b  d0, (a0)+
        addq.b  #1, d0
        bne     1b
        movem.l (sp)+, d0/a0
        | fall through
sendGamma:
        movem.l d0-d3/a0-a2/a4, -(sp)
        bsr     enter
        lea     gammaTable + 12(a3), a0
        move.l  a0, a1
        move.l  a0, a2
        cmp.w   #3, gammaTable + 6(a3)
        bne     1f
        lea     256(a0), a1
        lea     256(a1), a2
1:      moveq   #0, d1
2:      move.b  d1, d0
        lsl.w   #8, d0
        move.b  (a0)+, d0
        swap    d0
        move.b  (a1)+, d0
        lsl.w   #8, d0
        move.b  (a2)+, d0
        move.l  d0, GAMMA(a4)
        addq.b  #1, d1
        bne     2b
        bsr     leave
        movem.l (sp)+, d0-d3/a0-a2/a4
        rts

| ---- control and status ----------------------------------------------------------

| A0 = parameter block, A1 = device control entry. In the calls: A2 = the
| record of the call, A3 = storage, A1 as before.
doControl:
        movem.l d1-d4/a0-a4, -(sp)
        move.w  csCode(a0), d4
        CLEAN   csParam(a0), a2
        move.l  dCtlStorage(a1), a3
        CLEAN   (a3), a3
        cmp.w   #16, d4
        bhi     bad
        move.w  controls(pc, d4.w * 2), d0
        jmp     controls(pc, d0.w)
controls:
        .word   cReset - controls
        .word   good - controls         | KillIO
        .word   cSetMode - controls
        .word   cSetEntries - controls
        .word   cSetGamma - controls
        .word   cGray - controls
        .word   cSetGray - controls
        .word   cSetInterrupt - controls
        .word   good - controls         | DirectSetEntries: no table there
        .word   cSetDefault - controls
        .word   cSwitch - controls
        .word   bad - controls          | SetSync
        .word   bad - controls
        .word   bad - controls
        .word   bad - controls
        .word   bad - controls
        .word   cSetPreferred - controls
bad:    moveq   #-17, d0                | controlErr
        bra     finish

cReset:
        move.w  #128, (a2)
        clr.w   6(a2)
        move.w  #128, depth(a3)
        bsr     setHardware
        bsr     hideColors
        bsr     fill
        bra     returnBase

| D0 = depth mode. Not equal if there is no such mode.
checkDepth:
        cmp.w   #128, d0
        blo     1f
        cmp.w   #128 + DEPTHS - 1, d0
        bhi     1f
        cmp.w   d0, d0
1:      rts
| The same, and not equal if the depth does not work in the size D1 now.
checkRoom:
        bsr     checkDepth
        .ifdef  MACII
        bne     1f
        move.l  a0, -(sp)
        moveq   #0, d2
        move.w  d1, d2
        sub.w   #FIRST, d2
        lea     sizes + 7(pc), a0       | the last one there is room for
        lea     (a0, d2.w * 8), a0
        move.l  0x1a74.w, d2            | _QDOffscreen, or is there none?
        cmp.l   0x107c.w, d2
        bne     2f
        subq.l  #1, a0
2:      move.b  (a0), d2
        move.l  (sp)+, a0
        cmp.b   d2, d0
        bhi     1f
        cmp.w   d0, d0
        .endif
1:      rts
| D0 = ID of a size, as a long word.
checkSize:
        cmp.l   #FIRST, d0
        blo     1f
        cmp.l   #FIRST + COUNT - 1, d0
        bhi     1f
        cmp.w   d0, d0
1:      rts

cSetMode:
        move.w  (a2), d0
        move.w  size(a3), d1
        bsr     checkRoom
        bne     bad
        tst.w   6(a2)
        bne     bad
        cmp.w   depth(a3), d0
        beq     returnBase
        move.w  d0, depth(a3)
        bsr     hideColors
        bsr     setHardware
returnBase:
        move.l  base(a3), 8(a2)
        bra     good

| All colours gray, so that the old picture does not flash in the new depth.
hideColors:
        movem.l d1/d3/a4, -(sp)
        bsr     enter
        move.l  #0xff808080, d1
1:      move.l  d1, COLOR(a4)
        sub.l   #0x01000000, d1
        bcc     1b
        bsr     leave
        movem.l (sp)+, d1/d3/a4
        rts

cSetEntries:
        cmp.w   #128 + 4, depth(a3)
        bhs     bad
        tst.l   (a2)
        beq     bad
        CLEAN   (a2), a0                | value, red, green, blue
        move.w  4(a2), d1               | first, or -1 to go by value
        move.w  6(a2), d2               | count - 1
        bsr     enter
1:      move.w  d1, d0
        cmp.w   #-1, 4(a2)
        bne     2f
        move.w  (a0), d0
2:      lsl.w   #8, d0
        move.b  2(a0), d0
        swap    d0
        move.w  4(a0), d0
        move.b  6(a0), d0
        move.l  d0, COLOR(a4)
        addq.w  #1, d1
        addq.l  #8, a0
        dbra    d2, 1b
        bsr     leave
        bra     good

cSetGamma:
        move.l  (a2), d0
        bne     1f
        bsr     linear
        bra     good
1:      move.l  d0, a0
        cmp.w   #256, 8(a0)             | values
        bne     bad
        cmp.w   #8, 10(a0)              | bits
        bne     bad
        moveq   #0, d1
        move.w  6(a0), d1               | channels
        cmp.w   #1, d1
        beq     2f
        cmp.w   #3, d1
        bne     bad
2:      lsl.w   #8, d1
        lea     gammaTable(a3), a4
        move.l  (a0)+, (a4)+
        move.w  (a0)+, d2               | size of the formula, left out
        clr.w   (a4)+
        move.w  (a0)+, (a4)+
        move.l  (a0)+, (a4)+
        add.w   d2, a0
        subq.w  #1, d1
3:      move.b  (a0)+, (a4)+
        dbra    d1, 3b
        bsr     sendGamma
        bra     good

cGray:
        bsr     fill
        bra     good
cSetGray:
        move.b  (a2), gray(a3)
        bsr     enter
        moveq   #0, d0
        move.b  gray(a3), d0
        move.l  d0, GRAYS(a4)
        bsr     leave
        bra     good
cSetInterrupt:
        move.b  (a2), vblOff(a3)
        seq     d1
        bsr     setBlanking
        bra     good

| The parameter RAM of the slot: the depth is byte 2, the size byte 3.
cSetDefault:
        moveq   #0, d1
        move.b  (a2), d1
        moveq   #0, d2
        bra     1f
cSetPreferred:
        moveq   #0, d2
        move.w  (a2), d2
        move.w  d2, d0
        bsr     checkDepth
        bne     bad
        move.l  2(a2), d1
1:      move.l  d1, d0
        bsr     checkSize
        bne     bad
        subq.l  #8, sp
        move.l  sp, a4
        NEWBLOCK
        move.b  slot(a3), spSlot(a0)
        move.l  a4, (a0)
        SLOT    17                      | sReadPRAMRec
        tst.b   d2
        beq     2f
        move.b  d2, 2(a4)
2:      move.b  d1, 3(a4)
        move.l  a4, spsPointer(a0)
        SLOT    18                      | sPutPRAMRec
        lea     spSize + 8(sp), sp
        bra     good

| Another size, while the Mac runs
cSwitch:
        move.w  (a2), d0
        tst.w   6(a2)
        bne     bad
        move.l  2(a2), d0
        bsr     checkSize
        bne     bad
        move.w  d0, d1
        move.w  (a2), d0
        bsr     checkRoom
        bne     bad
        move.w  d1, d0
        move.l  a1, a4
        move.w  size(a3), d4            | the old one
        move.w  d0, size(a3)
        move.w  (a2), depth(a3)
        cmp.w   d0, d4
        beq     1f
        NEWBLOCK
        move.b  slot(a3), spSlot(a0)
        move.b  size + 1(a3), spID(a0)
        SLOT    9                       | sSetSRsrcState: enabled
        move.w  dCtlRefNum(a4), spRefNum(a0)
        SLOT    43                      | sUpdateSRT
        move.b  slot(a3), spSlot(a0)
        move.b  d4, spID(a0)
        moveq   #1, d0
        move.l  d0, spParamData(a0)
        SLOT    9                       | disabled
        lea     spSize(sp), sp
        move.b  size + 1(a3), dCtlSlotId(a4)
1:      bsr     hideColors
        bsr     setHardware
        bsr     fill
        bra     returnBase

good:   moveq   #0, d0
finish:
        movem.l (sp)+, d1-d4/a0-a4
ioDone:
        btst    #1, 6(a0)               | immediate calls just return
        bne     1f
        move.l  JIODone.w, -(sp)
1:      rts

doStatus:
        movem.l d1-d4/a0-a4, -(sp)
        move.w  csCode(a0), d4
        CLEAN   csParam(a0), a2
        move.l  dCtlStorage(a1), a3
        CLEAN   (a3), a3
        cmp.w   #18, d4
        bhi     noStatus
        move.w  states(pc, d4.w * 2), d0
        jmp     states(pc, d0.w)
states:
        .word   noStatus - states
        .word   noStatus - states
        .word   sMode - states
        .word   sEntries - states
        .word   sPages - states
        .word   returnBase - states
        .word   sGray - states
        .word   sInterrupt - states
        .word   sGamma - states
        .word   sDefault - states
        .word   sCurrent - states
        .word   noStatus - states       | GetSync
        .word   sConnection - states
        .word   sTiming - states
        .word   noStatus - states       | GetModeBaseAddress
        .word   noStatus - states       | GetScanProperties
        .word   sPreferred - states
        .word   sNext - states
        .word   sParameters - states
noStatus:
        moveq   #-18, d0                | statusErr
        bra     finish

sCurrent:
        moveq   #0, d0
        move.w  size(a3), d0
        move.l  d0, 2(a2)
sMode:  move.w  depth(a3), (a2)
        clr.w   6(a2)
        bra     returnBase
sPages: move.w  #1, 6(a2)
        bra     good
sGray:  move.b  gray(a3), (a2)
        bra     good
sInterrupt:
        move.b  vblOff(a3), (a2)
        bra     good
sGamma: lea     gammaTable(a3), a0
        move.l  a0, (a2)
        bra     good

sEntries:
        cmp.w   #128 + 4, depth(a3)
        bhs     noStatus
        CLEAN   (a2), a0
        move.w  4(a2), d1               | first, or -1 to go by value
        move.w  6(a2), d2               | count - 1
        bsr     enter
1:      moveq   #0, d0
        move.b  d1, d0
        cmp.w   #-1, 4(a2)
        bne     2f
        move.b  1(a0), d0
2:      move.w  d0, (a0)+
        move.l  d0, INDEX(a4)
        move.l  COLOR(a4), d0
        swap    d0
        move.b  d0, (a0)+               | both halves of each word
        move.b  d0, (a0)+
        rol.l   #8, d0
        move.b  d0, (a0)+
        move.b  d0, (a0)+
        rol.l   #8, d0
        move.b  d0, (a0)+
        move.b  d0, (a0)+
        addq.w  #1, d1
        dbra    d2, 1b
        bsr     leave
        bra     good

sDefault:
        bsr     readSaved
        move.b  d1, (a2)
        bra     good
sPreferred:
        bsr     readSaved
        move.w  d2, (a2)
        move.l  d1, 2(a2)
        bra     good
| D1 = size and D2 = depth from the parameter RAM.
readSaved:
        subq.l  #8, sp
        move.l  sp, a4
        NEWBLOCK
        move.b  slot(a3), spSlot(a0)
        move.l  a4, (a0)
        SLOT    17                      | sReadPRAMRec
        moveq   #0, d1
        move.b  3(a4), d1
        moveq   #0, d2
        move.b  2(a4), d2
        lea     spSize + 8(sp), sp
        rts

sConnection:
        move.w  #7, (a2)                | a multiple scan monitor
        clr.w   2(a2)
        move.l  #3, 4(a2)               | every size is valid and safe
        clr.l   8(a2)
        clr.l   12(a2)
        bra     good

| A0 = the entry in the list of sizes for D0. Not equal if there is none.
find:
        bsr     checkSize
        bne     1f
        sub.w   #FIRST, d0
        lsl.w   #3, d0
        lea     sizes(pc, d0.w), a0
        cmp.w   d0, d0
1:      rts
        .macro  ENTRY id, w, h, t
        MOST    \w, \h
        EARLY   \w, \h
        .word   \w, \h, \t
        .byte   128 + early, 128 + most
        .endm
sizes:  SIZES   ENTRY

sTiming:
        move.l  (a2), d0
        bsr     find
        bne     noStatus
        clr.l   4(a2)
        move.l  #0x6465636c, 8(a2)      | 'decl'
        moveq   #0, d0
        move.w  4(a0), d0
        move.l  d0, 12(a2)
        moveq   #3, d0                  | valid and safe
        move.l  d0, 16(a2)
        bra     good

sNext:
        move.l  (a2), d1
        moveq   #-2, d0                 | the first
        cmp.l   d0, d1
        bne     1f
        move.l  #FIRST, d1
        bra     3f
1:      tst.l   d1                      | this one
        bne     2f
        move.w  size(a3), d1
        bra     3f
2:      move.l  d1, d0
        bsr     checkSize
        bne     noStatus
        addq.l  #1, d1
3:      move.l  d1, d0
        bsr     find
        beq     4f
        moveq   #-3, d0                 | no more
        move.l  d0, 4(a2)
        bra     good
4:      move.l  d1, 4(a2)
        moveq   #0, d0
        move.w  (a0), d0
        move.l  d0, 8(a2)
        move.w  2(a0), d0
        move.l  d0, 12(a2)
        move.l  #60 << 16, 16(a2)       | Hz
        moveq   #0, d0
        move.b  7(a0), d0
        move.w  d0, 20(a2)
        clr.l   22(a2)
        bra     good

| The same as in the lists above, for the depth and size asked for
sParameters:
        move.l  (a2), d0
        bsr     find
        bne     noStatus
        move.w  4(a2), d0
        bsr     checkDepth
        bne     noStatus
        move.w  d0, d1
        sub.w   #128, d1                | 0 to 5
        moveq   #1, d2
        lsl.w   d1, d2                  | bits
        move.l  6(a2), a4
        clr.l   (a4)+
        moveq   #0, d0
        move.w  (a0), d0
        lsl.l   d1, d0
        lsr.l   #3, d0
        moveq   #15, d3
        add.l   d3, d0
        and.w   #0xfff0, d0
        move.w  d0, (a4)+               | bytes in a line
        clr.l   (a4)+
        move.w  2(a0), (a4)+
        move.w  (a0), (a4)+
        clr.l   (a4)+
        clr.l   (a4)+
        move.l  #0x480000, d0
        move.l  d0, (a4)+
        move.l  d0, (a4)+
        moveq   #0, d3                  | device type
        cmp.w   #16, d2
        bhs     1f
        clr.w   (a4)+
        move.w  d2, (a4)+
        move.w  #1, (a4)+
        move.w  d2, (a4)+
        bra     2f
1:      moveq   #2, d3
        move.w  #16, (a4)+
        move.w  d2, (a4)+
        move.w  #3, (a4)+
        lsr.w   #2, d2                  | 16 and 32 bits have 5 and 8 for each
        cmp.w   #4, d2
        bne     3f
        addq.w  #1, d2
3:      move.w  d2, (a4)+
2:      clr.l   (a4)+
        moveq   #1, d0
        move.l  d0, 10(a2)              | pages
        move.l  d3, 14(a2)
        clr.l   18(a2)
        bra     good
driverEnd:
