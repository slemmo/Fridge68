| Declaration ROM for the SE/30's built-in video, written for Fridge68.
| It presents the 512 x 342 one-bit screen in slot $E to the Slot Manager:
| a board sResource, one video sResource and its driver.

        .text
        .org 0

        .macro  OFFS id, to             | list entry: ID and self-relative offset
        .long   (\id << 24) + ((\to - .) & 0xffffff)
        .endm
        .macro  WORD id, value
        .long   (\id << 24) + \value
        .endm
        .set    END, 0xff000000

        .set    VIA1, 0x1d4             | low memory: VIA1's address
        .set    JVBLTask, 0xd28
        .set    JIODone, 0x8fc
        .set    SCREEN, 0x8040          | main screen buffer in video RAM

directory:
        OFFS    1, board
        OFFS    0x80, video
        .long   END

board:
        OFFS    1, boardType
        OFFS    2, boardName
        WORD    32, 0x000c              | BoardId of the SE/30's video
        OFFS    34, primaryInit
        OFFS    36, vendor
        .long   END
boardType:
        .word   1, 0, 0, 0
boardName:
        .asciz  "Macintosh SE/30 Internal Video"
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

video:
        OFFS    1, videoType
        OFFS    2, videoName
        OFFS    4, drivers
        WORD    8, 1                    | hardware device ID
        OFFS    10, baseOffset
        OFFS    11, frameLength
        OFFS    128, mode1
        .long   END
videoType:
        .word   3, 1, 1, 9              | display, video, Apple interface, SE/30
videoName:
        .asciz  "Display_Video_Apple_MacSE30"
        .balign 2
baseOffset:
        .long   0
frameLength:
        .long   0x10000
mode1:
        OFFS    1, params1
        WORD    3, 1                    | pages
        WORD    4, 1                    | fixed colours
        .long   END
params1:
        .long   params1End - params1
        .long   SCREEN                  | offset of page 0
        .word   64                      | bytes per row
        .word   0, 0, 342, 512
        .word   0, 0
        .long   0
        .long   0x480000, 0x480000      | 72 dpi
        .word   0, 1, 1, 1
        .long   0
params1End:

drivers:
        OFFS    2, driver               | for the 68020 and up
        .long   END

| ---- run once by the Slot Manager ------------------------------------------------

primaryInit:
        .long   primaryEnd - primaryInit
        .byte   2, 2                    | revision, 68020
        .word   0
        .long   init - .
init:
        movem.l d0-d2/a0-a1, -(sp)
        move.l  VIA1.w, a1
        bset    #6, (a1)                | no vertical blanking interrupts yet
        bset    #6, 0x400(a1)
        clr.w   2(a0)                   | seStatus: all is well
        | the screen's address in either addressing mode is $FssX XXXX
        moveq   #0, d0
        move.b  (a0), d0
        or.b    #0xf0, d0
        ror.l   #8, d0                  | $Fs000000
        moveq   #0, d1
        move.b  (a0), d1
        swap    d1
        lsl.l   #4, d1                  | $00s00000
        or.l    d1, d0                  | $Fss00000
        move.l  d0, a1
        add.l   #SCREEN, a1
        move.l  #0xaaaaaaaa, d0
        move.w  #342 - 1, d1
1:      moveq   #16 - 1, d2
2:      move.l  d0, (a1)+
        dbra    d2, 2b
        not.l   d0
        dbra    d1, 1b
        movem.l (sp)+, d0-d2/a0-a1
        rts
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
name:   .ascii  ".Display_Video_Apple_MacSE30"
nameEnd:
        .balign 2

| Private storage, in a locked block that dCtlStorage points to through a handle
        .set    qElem, 0                | slot interrupt queue element, 16 bytes
        .set    gray, 16
        .set    vblOff, 17
        .set    slot, 18
        .set    gammaPtr, 20
        .set    storage, 24

        .set    dCtlStorage, 20
        .set    dCtlSlot, 40
        .set    dCtlDevBase, 42
        .set    csCode, 26
        .set    csParam, 28

open:
        movem.l d1-d3/a0-a3, -(sp)
        moveq   #storage, d0
        .word   0xa722                  | _NewHandle ,Sys,Clear
        bne     openFailed
        move.l  a0, dCtlStorage(a1)
        .word   0xa064                  | _MoveHHi
        .word   0xa029                  | _HLock
        move.l  (a0), a2
        moveq   #0, d0
        move.b  dCtlSlot(a1), d0
        move.b  d0, slot(a2)
        move.w  #6, 4(a2)               | sqType
        lea     blank(pc), a0
        move.l  a0, 8(a2)
        move.l  a2, 12(a2)              | passed to the handler in A1
        move.l  a2, a0
        .word   0xa075                  | _SIntInstall
        bne     openFailed
        bsr     vblOn
        movem.l (sp)+, d1-d3/a0-a3
        moveq   #0, d0
        rts
openFailed:
        movem.l (sp)+, d1-d3/a0-a3
        moveq   #-23, d0                | openErr
        rts

close:
        movem.l d1-d3/a0-a3, -(sp)
        bsr     vblStop
        move.l  dCtlStorage(a1), a0
        move.l  (a0), a2
        moveq   #0, d0
        move.b  slot(a2), d0
        move.l  a0, a3
        move.l  a2, a0
        .word   0xa076                  | _SIntRemove
        move.l  a3, a0
        .word   0xa023                  | _DisposHandle
        clr.l   dCtlStorage(a1)
        movem.l (sp)+, d1-d3/a0-a3
        moveq   #0, d0
        rts

vblOn:
        move.l  VIA1.w, a0
        bclr    #6, (a0)
        rts
vblStop:
        move.l  VIA1.w, a0
        bset    #6, (a0)
        rts

| Slot interrupt: A1 = storage. Returns D0 not zero.
blank:
        move.l  VIA1.w, a0
        bset    #6, (a0)                | acknowledge
        bclr    #6, (a0)
        moveq   #0, d0
        move.b  slot(a1), d0
        move.l  JVBLTask.w, a0
        jsr     (a0)
        moveq   #1, d0
        rts

| A0 = parameter block, A1 = device control entry
doControl:
        movem.l d1-d3/a0-a4, -(sp)
        move.w  csCode(a0), d0
        move.l  csParam(a0), a2         | the call's own record
        move.l  dCtlStorage(a1), a3
        move.l  (a3), a3
        cmp.w   #9, d0
        bhi     1f
        move.w  controls(pc, d0.w * 2), d0
        jmp     controls(pc, d0.w)
1:      moveq   #-17, d0                | controlErr
        bra     finish
controls:
        .word   cReset - controls
        .word   good - controls         | KillIO
        .word   cSetMode - controls
        .word   good - controls         | SetEntries: the colours are fixed
        .word   cSetGamma - controls
        .word   cGray - controls
        .word   cSetGray - controls
        .word   cSetInterrupt - controls
        .word   bad - controls
        .word   good - controls         | SetDefaultMode: only one
bad:    moveq   #-17, d0
        bra     finish
cReset:
        move.w  #128, (a2)
        clr.w   6(a2)
        bra     base
cSetMode:
        cmp.w   #128, (a2)
        bne     bad
        tst.w   6(a2)
        bne     bad
base:   move.l  dCtlDevBase(a1), d0
        add.l   #SCREEN, d0
        move.l  d0, 8(a2)
        bra     good
cSetGamma:
        move.l  (a2), gammaPtr(a3)
        bra     good
cGray:
        move.l  dCtlDevBase(a1), a4
        add.l   #SCREEN, a4
        move.l  #0xaaaaaaaa, d0
        move.w  #342 - 1, d1
1:      moveq   #16 - 1, d2
2:      move.l  d0, (a4)+
        dbra    d2, 2b
        not.l   d0
        dbra    d1, 1b
        bra     good
cSetGray:
        move.b  (a2), gray(a3)
        bra     good
cSetInterrupt:
        move.b  (a2), d1
        move.b  d1, vblOff(a3)
        bne     1f
        bsr     vblOn
        bra     good
1:      bsr     vblStop
good:   moveq   #0, d0
finish:
        movem.l (sp)+, d1-d3/a0-a4
ioDone:
        btst    #1, 6(a0)               | immediate calls just return
        bne     1f
        move.l  JIODone.w, -(sp)
1:      rts

doStatus:
        movem.l d1-d3/a0-a4, -(sp)
        move.w  csCode(a0), d0
        move.l  csParam(a0), a2
        move.l  dCtlStorage(a1), a3
        move.l  (a3), a3
        cmp.w   #9, d0
        bhi     noStatus
        move.w  states(pc, d0.w * 2), d0
        jmp     states(pc, d0.w)
states:
        .word   noStatus - states
        .word   noStatus - states
        .word   sMode - states
        .word   sEntries - states
        .word   sPages - states
        .word   base - states
        .word   sGray - states
        .word   sInterrupt - states
        .word   sGamma - states
        .word   sDefault - states
noStatus:
        moveq   #-18, d0                | statusErr
        bra     finish
sMode:  move.w  #128, (a2)
        clr.w   6(a2)
        bra     base
sPages: move.w  #1, 6(a2)
        bra     good
sGray:  move.b  gray(a3), (a2)
        bra     good
sInterrupt:
        move.b  vblOff(a3), (a2)
        bra     good
sGamma: move.l  gammaPtr(a3), (a2)
        bra     good
sDefault:
        move.b  #0x80, (a2)
        bra     good
| White is 0 and black is 1. Entries are 8 bytes: value, red, green, blue.
sEntries:
        move.l  (a2), a4
        moveq   #0, d1
        move.w  4(a2), d1               | first, or -1 to go by value
        move.w  6(a2), d2               | count - 1
1:      move.w  d1, d3
        cmp.w   #-1, 4(a2)
        bne     2f
        move.w  (a4), d3
2:      move.w  d3, (a4)+
        tst.w   d3
        seq     d0
        ext.w   d0
        move.w  d0, (a4)+
        move.w  d0, (a4)+
        move.w  d0, (a4)+
        addq.w  #1, d1
        dbra    d2, 1b
        bra     good
driverEnd:
