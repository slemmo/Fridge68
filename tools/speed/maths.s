| The loop of a maths benchmark, written anew: SANE calls through the trap
| $A9EB. Hooked into JGNEFilter ($29A) at $1A1000 with `poke`; it leaves the
| Ticks before and after at $1A0000. 8 x 999 rounds of 6 calls.
| m68k-linux-gnu-as -m68030; objcopy -O binary; then
|   --do 50:poke=1a1000,BYTES --do 50:poke=29a,001a1000 --peek 1a0000,8
 .text
start: movem.l %d0-%d7/%a0-%a6,-(%sp)
 clr.l 0x29a
 link %a6,#-64
 move.l #0x40008000,-10(%a6)
 clr.l -6(%a6)
 clr.w -2(%a6)
 move.l 0x16a,0x1a0000
 moveq #7,%d6
outer: move.l #0x3fff8000,-20(%a6)
 clr.l -16(%a6)
 clr.w -12(%a6)
loop: pea -20(%a6)
 pea -10(%a6)
 move.w #4,-(%sp)
 .word 0xa9eb
 pea -20(%a6)
 pea -10(%a6)
 move.w #6,-(%sp)
 .word 0xa9eb
 pea -20(%a6)
 pea -10(%a6)
 move.w #0,-(%sp)
 .word 0xa9eb
 pea -20(%a6)
 pea -10(%a6)
 move.w #2,-(%sp)
 .word 0xa9eb
 move.l #0x3f800000,-24(%a6)
 pea -24(%a6)
 pea -20(%a6)
 move.w #0x1000,-(%sp)
 .word 0xa9eb
 move.l #0x4008fa00,-34(%a6)
 clr.l -30(%a6)
 clr.w -26(%a6)
 pea -34(%a6)
 pea -20(%a6)
 move.w #8,-(%sp)
 .word 0xa9eb
 blt loop
 dbra %d6,outer
 move.l 0x16a,0x1a0004
 unlk %a6
 movem.l (%sp)+,%d0-%d7/%a0-%a6
 rts
