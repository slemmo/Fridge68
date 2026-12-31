| The Mac side of a folder drive: a SCSI disk driver on the disk itself, which
| the ROM loads and calls at startup. Rebuild driver.bin with build-driver.sh.
|
| When the Mac lets go of the volume (its icon was dragged to the Trash), the
| driver has the folder read again and asks for the disk to be mounted anew.

        .equ    PART, 96                | first block of the volume, as in mod.rs
        .equ    UNIT, 32                | unit table entry of SCSI ID 0
        .equ    MAXBLK, 512             | blocks in one command

        .equ    UTableBase, 0x11c
        .equ    EventQueue, 0x14a
        .equ    DrvQHdr, 0x308
        .equ    VCBQHdr, 0x356
        .equ    JIODone, 0x8fc

        .equ    ioTrap, 6
        .equ    csCode, 26
        .equ    csParam, 28
        .equ    ioBuffer, 32
        .equ    ioReqCount, 36
        .equ    ioActCount, 40
        .equ    ioPosMode, 44
        .equ    dCtlDriver, 0
        .equ    dCtlFlags, 4
        .equ    dCtlPosition, 16
        .equ    dCtlDelay, 34

        .equ    ioErr, -36
        .equ    wPrErr, -44
        .equ    paramErr, -50
        .equ    controlErr, -17
        .equ    statusErr, -18

        .macro  scsi sel
        move.w  #\sel,-(%sp)
        .word   0xa815
        .endm

        .text
start:  bra.w   install
        .word   0

header: .word   0x4f00                  | locked; read, write, control, status
        .word   0, 0, 0
        .word   open-header, prime-header, ctl-header, stat-header, open-header
        .byte   9
        .ascii  ".Fridge68"
        .even

| ---- installation: d5 = SCSI ID ----------------------------------------------

install:
        movem.l %d0-%d7/%a0-%a6,-(%sp)
        lea     id(%pc),%a4
        and.w   #7,%d5
        move.w  %d5,(%a4)
        add.w   #UNIT,%d5
        move.w  %d5,%d6
        lsl.w   #2,%d6
        move.l  UTableBase,%a3
        add.w   %d6,%a3                 | our place in the unit table
        tst.l   (%a3)
        bne.w   9f                      | taken: loaded before
        not.w   %d5                     | the driver's reference number
        lea     refnum(%pc),%a0
        move.w  %d5,(%a0)
        lea     header(%pc),%a0
        move.w  %d5,%d0
        ext.l   %d0
        .word   0xa03d                  | _DrvrInstall
        move.l  (%a3),%d0
        beq.s   9f
        move.l  %d0,%a0
        .word   0xa029                  | _HLock
        move.l  (%a0),%a1
        lea     header(%pc),%a0
        move.l  %a0,dCtlDriver(%a1)
        move.w  (%a0),%d0
        or.w    #0x20,%d0               | open
        move.w  %d0,dCtlFlags(%a1)
        clr.l   dCtlDelay(%a1)
        bsr     getsize

        moveq   #8,%d0                  | the first free drive number from 8 on
1:      move.l  DrvQHdr+2,%d1
2:      beq.s   4f
        move.l  %d1,%a0
        cmp.w   6(%a0),%d0
        beq.s   3f
        move.l  (%a0),%d1
        bra.s   2b
3:      addq.w  #1,%d0
        bra.w   1b
4:      lea     drive(%pc),%a0
        move.w  %d0,(%a0)
        swap    %d0
        move.w  %d5,%d0
        lea     queue(%pc),%a0
        .word   0xa04e                  | _AddDrive
        lea     vbl(%pc),%a0
        lea     watch(%pc),%a1
        move.l  %a1,6(%a0)
        .word   0xa033                  | _VInstall
9:      movem.l (%sp)+,%d0-%d7/%a0-%a6
        rts

| Ask the disk for its size and whether it is locked.
getsize:
        movem.l %d3-%d7/%a2-%a4,-(%sp)
        lea     cdb(%pc),%a3
        move.l  #0x25000000,(%a3)       | READ CAPACITY
        clr.l   4(%a3)
        clr.w   8(%a3)
        moveq   #10,%d3
        moveq   #8,%d6
        bsr     small
        bne.s   1f
        move.l  reply(%pc),%d0
        sub.l   #PART-1,%d0
        lea     queue(%pc),%a0
        move.w  %d0,12(%a0)
        swap    %d0
        move.w  %d0,14(%a0)
1:      lea     cdb(%pc),%a3
        move.l  #0x1a003f00,(%a3)       | MODE SENSE
        move.w  #0x0400,4(%a3)
        moveq   #6,%d3
        moveq   #4,%d6
        bsr     small
        bne.s   2f
        lea     qflags(%pc),%a0
        move.b  reply+2(%pc),%d0
        and.b   #0x80,%d0
        move.b  %d0,(%a0)
2:      movem.l (%sp)+,%d3-%d7/%a2-%a4
        rts

| ---- driver calls: a0 = parameter block, a1 = device control entry -----------

open:   moveq   #0,%d0
        rts

prime:  movem.l %d3-%d7/%a2-%a4,-(%sp)
        bsr     reload
        lea     touched(%pc),%a2
        st      (%a2)
        clr.l   ioActCount(%a0)
        moveq   #paramErr,%d0
        move.l  dCtlPosition(%a1),%d5
        move.l  ioReqCount(%a0),%d4
        move.l  %d5,%d1
        or.l    %d4,%d1
        and.w   #511,%d1
        bne.w   8f
        moveq   #9,%d1
        lsr.l   %d1,%d5
        lsr.l   %d1,%d4                 | blocks left
        add.l   #PART,%d5               | block on the disk
        move.l  ioBuffer(%a0),%a2
        moveq   #0,%d7
        move.b  ioTrap+1(%a0),%d7       | 2 = read, 3 = write
        cmp.b   #2,%d7
        bne.s   1f
        btst    #6,ioPosMode+1(%a0)     | verify only
        bne.w   6f
1:      tst.l   %d4
        beq.w   6f
        move.l  #MAXBLK,%d6
        cmp.l   %d6,%d4
        bcc.s   2f
        move.l  %d4,%d6                 | blocks in this command
2:      moveq   #3,%d3                  | attempts
3:      movem.l %d3/%a0-%a1,-(%sp)
        lea     cdb(%pc),%a3
        move.w  #0x2800,(%a3)           | READ(10)
        cmp.b   #3,%d7
        bne.s   4f
        move.w  #0x2a00,(%a3)           | WRITE(10)
4:      move.l  %d5,2(%a3)
        clr.b   6(%a3)
        move.b  %d6,8(%a3)
        move.w  %d6,%d0
        lsr.w   #8,%d0
        move.b  %d0,7(%a3)
        clr.b   9(%a3)
        lea     tib(%pc),%a4
        move.w  #1,(%a4)                | scInc
        move.l  %a2,2(%a4)
        move.l  #512,6(%a4)
        move.w  #5,10(%a4)              | scLoop
        moveq   #-10,%d0
        move.l  %d0,12(%a4)
        move.l  %d6,16(%a4)
        move.w  #7,20(%a4)              | scStop
        moveq   #10,%d3
        move.w  #8,%d2                  | SCSIRBlind
        cmp.b   #3,%d7
        bne.s   5f
        moveq   #9,%d2                  | SCSIWBlind
5:      bsr     command
        movem.l (%sp)+,%d3/%a0-%a1
        tst.w   %d0
        beq.s   7f
        subq.w  #1,%d3
        bne.s   3b
        moveq   #ioErr,%d0
        cmp.b   #3,%d7
        bne.w   8f
        lea     qflags(%pc),%a3
        tst.b   (%a3)
        bpl.w   8f
        moveq   #wPrErr,%d0
        bra.w   8f
7:      move.l  %d6,%d0
        moveq   #9,%d1
        lsl.l   %d1,%d0
        add.l   %d0,%a2
        add.l   %d0,ioActCount(%a0)
        add.l   %d6,%d5
        sub.l   %d6,%d4
        bra.w   1b
6:      move.l  ioReqCount(%a0),ioActCount(%a0)
        moveq   #0,%d0
8:      movem.l (%sp)+,%d3-%d7/%a2-%a4

| Finish with the result in d0.
done:   ext.l   %d0
        btst    #1,ioTrap(%a0)          | immediate calls are not queued
        bne.s   1f
        move.l  JIODone,-(%sp)
1:      rts

ctl:   
        move.w  csCode(%a0),%d1
        moveq   #0,%d0
        cmp.w   #1,%d1                  | KillIO never goes through the queue
        beq.s   1b
        cmp.w   #5,%d1                  | verify
        beq.s   done
        cmp.w   #21,%d1                 | icon of the drive, and of the disk
        beq.s   1f
        cmp.w   #22,%d1
        beq.s   1f
        | Formatting is refused here, and so is ejecting: after an eject that
        | works, the ROM would look for a system on this disk for ever.
        moveq   #controlErr,%d0
        bra.s   done
1:      move.l  %a2,-(%sp)
        lea     icon(%pc),%a2
        move.l  %a2,csParam(%a0)
        move.l  (%sp)+,%a2
        bra.s   done

stat:   moveq   #statusErr,%d0
        cmp.w   #8,csCode(%a0)          | drive status
        bne.s   done
        movem.l %a1-%a2,-(%sp)
        lea     csParam(%a0),%a2
        lea     qflags(%pc),%a1
        clr.w   (%a2)+                  | track
        move.b  (%a1),(%a2)+            | locked
        move.b  1(%a1),(%a2)+           | disk in place
        move.w  #0x0100,(%a2)+          | drive installed
        addq.l  #4,%a1
        move.l  (%a1)+,(%a2)+
        move.l  (%a1)+,(%a2)+
        move.l  (%a1)+,(%a2)+
        subq.l  #2,%a2
        clr.l   (%a2)
        movem.l (%sp)+,%a1-%a2
        moveq   #0,%d0
        bra     done

| Have the folder read again, if the watcher asked for that.
reload: lea     again(%pc),%a2
        tst.b   (%a2)
        beq.s   1f
        movem.l %d3-%d7/%a0-%a4,-(%sp)
        lea     cdb(%pc),%a3
        move.l  #0x1b000000,(%a3)       | START STOP UNIT: load and start
        move.w  #0x0300,4(%a3)
        moveq   #6,%d3
        moveq   #0,%d6
        bsr     small
        bne.s   2f                      | try again next time
        lea     again(%pc),%a2
        clr.b   (%a2)
        bsr     getsize
2:      movem.l (%sp)+,%d3-%d7/%a0-%a4
1:      rts

| ---- watching the volume -----------------------------------------------------

| Runs every half second as a vertical blanking task.
watch:  lea     vbl(%pc),%a0
        move.w  #30,10(%a0)
        move.w  refnum(%pc),%d1
        move.w  drive(%pc),%d2
        move.l  VCBQHdr+2,%d0
1:      ble.s   3f                      | -1 before the file system starts
        move.l  %d0,%a0
        cmp.w   74(%a0),%d1             | mounted from this driver
        beq.w   4f
        tst.w   72(%a0)                 | off line, with the drive number kept
        bne.s   2f
        move.w  74(%a0),%d0
        bpl.s   5f
        neg.w   %d0
5:      cmp.w   %d0,%d2
        beq.w   4f
2:      move.l  (%a0),%d0
        bra.w   1b
| Not mounted. At startup nobody else asks for it. Later, act when it has been
| away for a moment. Ask again if the Mac took no notice.
3:      lea     mounted(%pc),%a0
        tst.b   first-mounted(%a0)
        beq.s   1f
        tst.l   VCBQHdr+2
        ble.s   9f                      | no startup disk yet
        clr.b   first-mounted(%a0)
        move.w  #3,2(%a0)
        bra.s   7f
1:      addq.w  #1,2(%a0)
        cmp.w   #2,2(%a0)
        beq.s   6f
        cmp.w   #8,2(%a0)
        bcs.s   9f
        move.w  #3,2(%a0)
        tst.b   touched-mounted(%a0)
        beq.s   8f
        bra.s   9f
6:      st      again-mounted(%a0)
7:      clr.b   touched-mounted(%a0)
8:      moveq   #0,%d0
        move.w  %d2,%d0
        move.l  EventQueue+2,%d1
        ble.s   2f
1:      move.l  %d1,%a0                 | one event at a time
        cmp.w   #7,6(%a0)
        bne.s   3f
        cmp.l   8(%a0),%d0
        beq.s   9f
3:      move.l  (%a0),%d1
        bne.s   1b
2:      move.w  #7,%a0                  | disk inserted
        .word   0xa02f                  | _PostEvent
9:      rts
4:      lea     mounted(%pc),%a0
        clr.b   first-mounted(%a0)
        clr.w   2(%a0)
        rts

| ---- SCSI ----------------------------------------------------------------------

| A command of d3 bytes at a3 with d6 bytes of answer, to "reply".
small:  lea     tib(%pc),%a4
        move.w  #2,(%a4)                | scNoInc
        lea     reply(%pc),%a0
        move.l  %a0,2(%a4)
        move.l  %d6,6(%a4)
        move.w  #7,10(%a4)              | scStop
        moveq   #5,%d2                  | SCSIRead
        tst.l   %d6
        bne.s   command
        moveq   #0,%d2

| Command of d3 bytes at a3, data through selector d2 (0 = none) and the
| instructions at a4. Returns d0 and the flags. Changes d0-d2, a0 and a1.
command:
        link    %a6,#-12
        move.w  %d2,-10(%a6)
        clr.w   -(%sp)
        scsi    1                       | SCSIGet
        move.w  (%sp)+,%d0
        bne.s   9f
        clr.w   -(%sp)
        move.w  id(%pc),-(%sp)
        scsi    2                       | SCSISelect
        move.w  (%sp)+,%d0
        bne.s   9f
        clr.w   -(%sp)
        move.l  %a3,-(%sp)
        move.w  %d3,-(%sp)
        scsi    3                       | SCSICmd
        move.w  (%sp)+,%d0
        bne.w   8f
        move.w  -10(%a6),%d2
        beq.s   8f
        clr.w   -(%sp)
        move.l  %a4,-(%sp)
        move.w  %d2,-(%sp)
        .word   0xa815
        move.w  (%sp)+,%d0
8:      move.w  %d0,-2(%a6)
        clr.w   -(%sp)
        pea     -4(%a6)                 | status
        pea     -6(%a6)                 | message
        move.l  #600,-(%sp)
        scsi    4                       | SCSIComplete
        move.w  (%sp)+,%d0
        or.w    -2(%a6),%d0
        or.w    -4(%a6),%d0
9:      unlk    %a6
        tst.w   %d0
        rts

| ---- data ------------------------------------------------------------------------

        .even
id:     .word   0
refnum: .word   0
cdb:    .space  10
reply:  .space  8
tib:    .space  30
mounted:.byte   0
first:  .byte   1                       | never asked for
        .word   0                       | half seconds since it went
again:  .byte   0                       | read the folder before the next access
touched:.byte   0                       | read or written since the last event
        .even
vbl:    .long   0
        .word   1
        .long   0
        .word   30, 0
qflags: .byte   0, 8, 0, 0              | locked; disk that cannot be ejected
queue:  .long   0
        .word   1
drive:  .word   0
        .word   0, 0, 0, 0
        .even
icon:   .include "icon.inc"
        .byte   15
        .ascii  "Fridge68 folder"
        .even
        .balign 512
