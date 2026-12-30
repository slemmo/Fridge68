| A hard disk "driver" that tests SCSI through the ROM's SCSI Manager.
| The ROM reads it using the driver map in block 0 and calls it. Results at
| 0xc0000: loops, done, read errors, checksum, write error, ticks, compare.
        .text
        .macro  scsi sel
        move.w  #\sel,-(%sp)
        .word   0xa815
        .endm
start:  lea     0xc0000,%a4
        moveq   #7,%d0
        move.l  %a4,%a0
1:      clr.l   (%a0)+
        dbf     %d0,1b
        moveq   #0,%d6
        moveq   #0,%d5                  | block
        move.l  0x16a,%d7
read:   lea     0x90000,%a2
        moveq   #5,%d4                  | SCSIRead, handshaked
        btst    #6,%d5
        beq.s   1f
        moveq   #8,%d4                  | SCSIRBlind every other time
1:      moveq   #8,%d3                  | READ(6)
        bsr     xfer
        or.w    %d0,4(%a4)
        bne     done
        lea     0x90000,%a1
        move.w  #0x1fff,%d1
2:      add.l   (%a1)+,%d6
        rol.l   #1,%d6
        dbf     %d1,2b
        addq.w  #1,(%a4)
        add.w   #64,%d5
        cmp.w   #1600,%d5
        bcs.s   read
        move.l  %d6,8(%a4)
        move.l  0x16a,%d0
        sub.l   %d7,%d0
        move.l  %d0,16(%a4)
        move.w  #1536,%d5               | last chunk inverted, then as it was one chunk lower
        moveq   #6,%d4
wr:     lea     0x90000,%a1
        move.w  #0x1fff,%d1
3:      not.l   (%a1)+
        dbf     %d1,3b
        lea     0x90000,%a2
        moveq   #10,%d3                 | WRITE(6)
        bsr     xfer
        or.w    %d0,12(%a4)
        lea     0xa0000,%a2
        moveq   #8,%d3
        move.w  %d4,-(%sp)
        moveq   #5,%d4
        bsr     xfer
        move.w  (%sp)+,%d4
        or.w    %d0,14(%a4)
        lea     0x90000,%a1
        lea     0xa0000,%a2
        move.w  #0x1fff,%d1
4:      cmpm.l  (%a1)+,(%a2)+
        dbne    %d1,4b
        seq     20(%a4)
        bne.s   done
        sub.w   #64,%d5
        addq.w  #3,%d4                  | then SCSIWBlind
        cmp.w   #9,%d4
        beq.s   wr
done:   move.w  #0x600d,2(%a4)
5:      bra.s   5b

| Transfer 64 blocks at block d5, command d3, selector d4, buffer a2.
xfer:   link    %a6,#-32
        lea     cdb(%pc),%a3
        clr.l   (%a3)
        move.b  %d3,(%a3)
        move.w  %d5,2(%a3)
        move.w  #0x4000,4(%a3)          | 64 blocks
        lea     tib(%pc),%a0
        move.l  %a2,2(%a0)              | the ROM changes both of these
        move.l  #64,16(%a0)
        clr.w   -(%sp)
        scsi    1                       | SCSIGet
        move.w  (%sp)+,%d0
        bne.s   9f
        clr.w   -(%sp)
        clr.w   -(%sp)                  | target 0
        scsi    2                       | SCSISelect
        move.w  (%sp)+,%d0
        bne.s   9f
        clr.w   -(%sp)
        pea     (%a3)
        move.w  #6,-(%sp)
        scsi    3                       | SCSICmd
        move.w  (%sp)+,%d0
        bne.s   8f
        clr.w   -(%sp)
        pea     tib(%pc)
        move.w  %d4,-(%sp)
        .word   0xa815                  | SCSIRead/Write/RBlind/WBlind
        move.w  (%sp)+,%d0
8:      move.w  %d0,-2(%a6)
        clr.w   -(%sp)
        pea     -4(%a6)                 | status
        pea     -6(%a6)                 | message
        move.l  #300,-(%sp)
        scsi    4                       | SCSIComplete
        move.w  (%sp)+,%d0
        or.w    -2(%a6),%d0
        or.w    -4(%a6),%d0
9:      unlk    %a6
        rts
        .even
cdb:    .space  6
tib:    .word   1                       | scInc 512 bytes, 64 times
        .long   0, 512
        .word   5
        .long   -10, 64
        .word   7
        .long   0, 0
        .balign 512
