| Boot blocks that test the disk path through the ROM's own drivers.
| (The ROM loads this code at 0x80000 on a 1 MB Plus.)
| Results go to 0xc0000: progress, _Read errors, checksum, _Write error,
| compare result. Built by make.sh; run with fridge68 --floppy.
        .text
        .org 0
start:  .ascii "LK"
        bra.w   main
        .word   0x4418
        .org    0x90
main:   lea     0xc0000,%a4             | results
        clr.l   (%a4)
        clr.l   4(%a4)
        clr.l   8(%a4)
        clr.l   12(%a4)
        lea     0xc0100,%a0             | parameter block
        moveq   #40,%d0
1:      clr.w   (%a0)+
        dbf     %d0,1b
        lea     0xc0100,%a0
        move.w  0x210,22(%a0)           | BootDrive
        move.w  0xb34,24(%a0)           | driver ref the ROM booted from
        move.l  #0x90000,32(%a0)
        move.l  #0x8000,36(%a0)
        move.w  #1,44(%a0)              | from start
        moveq   #0,%d6                  | checksum
        move.l  0x16a,%d7               | Ticks
        moveq   #0,%d5                  | offset
read:   lea     0xc0100,%a0
        move.l  %d5,46(%a0)
        .word   0xa002                  | _Read
        move.w  %d0,4(%a4)
        bne.w   done
        lea     0x90000,%a1
        move.w  #0x1fff,%d1
2:      add.l   (%a1)+,%d6
        rol.l   #1,%d6
        dbf     %d1,2b
        addq.w  #1,(%a4)
        add.l   #0x8000,%d5
        cmp.l   #SIZE,%d5
        bcs.s   read
        move.l  %d6,8(%a4)
        move.l  0x16a,%d0
        sub.l   %d7,%d0
        move.l  %d0,16(%a4)             | ticks to read the disk
        | write the last 32K back inverted, then read and compare
        lea     0x90000,%a1
        move.w  #0x1fff,%d1
3:      not.l   (%a1)+
        dbf     %d1,3b
        lea     0xc0100,%a0
        sub.l   #0x8000,%d5             | the driver may have moved the offset on
        move.l  %d5,46(%a0)
        .word   0xa003                  | _Write
        move.w  %d0,12(%a4)
        move.l  #0xa0000,32(%a0)
        move.l  %d5,46(%a0)
        .word   0xa002
        move.w  %d0,14(%a4)
        lea     0x90000,%a1
        lea     0xa0000,%a2
        move.w  #0x1fff,%d1
4:      cmpm.l  (%a1)+,(%a2)+
        dbne    %d1,4b
        seq     20(%a4)
done:   move.w  #0x600d,2(%a4)
5:      bra.s   5b
        .org    1024
