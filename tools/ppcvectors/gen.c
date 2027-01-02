#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <sys/mman.h>
typedef uint32_t u32; typedef uint64_t u64;
struct S { u32 g[6]; u32 cr, xer; u64 fpscr; u64 f[4]; } s;
static u64 seed=88172645463325252ull;
static u64 rnd(){seed^=seed<<13;seed^=seed>>7;seed^=seed<<17;return seed*0x9e3779b97f4a7c15ull;}
static u32 ri(){u64 v=rnd();switch(v>>61){case 0:return 0;case 1:return 0xffffffff;case 2:return 0x80000000;case 3:return (u32)v&0x3f;case 4:return 0x7fffffff;default:return (u32)v;}}
static u64 sgl(){union{float f;u32 u;}a;union{double d;u64 u;}b;a.u=(u32)rnd()&0x87ffffff|0x3c000000;b.d=a.f;return b.u;}
static u64 rf(){u64 v=rnd(),sg=v&(1ull<<63),fr=(1ull<<52)-1;switch(rnd()>>60){case 0:return sg;case 1:return sg|0x7ffull<<52;case 2:return sg|0x7ffull<<52|v&fr;case 3:return sg|(v&fr)>>(v>>56&31);case 4:return v;case 5:return sg|1023ull<<52|v&7;case 6:return sg|0x7fefffffffffffffull-(v&3);case 7:{union{double d;u64 u;}b;b.d=(double)((int64_t)v>>(32+(v&15)));return b.u;}case 8:return sg|(u64)(890+(v>>40&15))<<52|v&fr; case 9:case 10:case 11:case 12:return sgl();default:return sg|(u64)(1000+(v>>52&63))<<52|v&fr;}}
u32 *code;
extern void call(struct S*,u32*);
asm(".globl call\ncall:\n stwu 1,-256(1)\n mflr 0\n stw 0,260(1)\n stmw 13,16(1)\n mr 31,3\n mr 30,4\n"
" lfd 0,32(31)\n mtfsf 255,0\n lfd 3,40(31)\n lfd 4,48(31)\n lfd 5,56(31)\n lfd 6,64(31)\n"
" lwz 0,24(31)\n mtcrf 255,0\n lwz 0,28(31)\n mtxer 0\n mtctr 30\n lwz 3,0(31)\n lwz 4,4(31)\n lwz 5,8(31)\n lwz 6,12(31)\n lwz 7,16(31)\n lwz 8,20(31)\n bctrl\n"
" stw 3,0(31)\n stw 4,4(31)\n stw 5,8(31)\n stw 6,12(31)\n stw 7,16(31)\n stw 8,20(31)\n mfcr 0\n stw 0,24(31)\n mfxer 0\n stw 0,28(31)\n"
" stfd 3,40(31)\n stfd 4,48(31)\n stfd 5,56(31)\n stfd 6,64(31)\n mffs 0\n stfd 0,32(31)\n lis 0,0\n"
" lmw 13,16(1)\n lwz 0,260(1)\n mtlr 0\n addi 1,1,256\n blr\n");
static void pr(){int i;for(i=0;i<6;i++)printf("%x ",s.g[i]);printf("%x %x %llx ",s.cr,s.xer,(unsigned long long)(s.fpscr&0xffffffff));for(i=0;i<4;i++)printf("%llx ",(unsigned long long)s.f[i]);}
static void t(u32 op,int n){while(n--){int i;for(i=0;i<6;i++)s.g[i]=ri();s.cr=(u32)rnd();s.xer=(u32)rnd()&0xe000007f;for(i=0;i<4;i++)s.f[i]=rf();
 s.fpscr=(rnd()&1)?0:(rnd()&3);if(rnd()&1)s.fpscr|=0x82000000;
 code[0]=op;code[1]=0x4e800020;__builtin___clear_cache((char*)code,(char*)(code+2));printf("%x ",op);pr();printf(":");call(&s,code);pr();puts("");}}
int main(){int i,j,rc;code=mmap(0,4096,7,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
int xo[]={266,778,10,522,138,650,234,746,202,714,40,552,8,520,136,648,232,744,200,712,104,616,235,747,75,11,459,971,491,1003,28,60,124,284,316,412,444,476,26,922,954,24,536,792,824};
for(i=0;i<sizeof xo/sizeof*xo;i++)for(rc=0;rc<2;rc++)for(j=0;j<60;j++)t(31u<<26|3<<21|4<<16|(xo[i]==824?(rnd()&31):(xo[i]==26||xo[i]==922||xo[i]==954)?0:(xo[i]==234||xo[i]==746||xo[i]==202||xo[i]==714||xo[i]==232||xo[i]==744||xo[i]==200||xo[i]==712||xo[i]==104||xo[i]==616)?0:5)<<11|xo[i]<<1|rc,2);
int d[]={7,8,12,13,14,15,24,25,26,27,28,29};for(i=0;i<12;i++)for(j=0;j<100;j++)t((u32)d[i]<<26|3<<21|4<<16|(rnd()&0xffff),1);
for(i=10;i<12;i++)for(j=0;j<100;j++)t((u32)i<<26|(rnd()&7)<<23|4<<16|(rnd()&0xffff),1);
int c[]={0,32};for(i=0;i<2;i++)for(j=0;j<200;j++)t(31u<<26|(rnd()&7)<<23|4<<16|5<<11|c[i]<<1,1);
for(j=0;j<300;j++){t(20u<<26|3<<21|4<<16|(rnd()&0xffff),1);t(21u<<26|3<<21|4<<16|(rnd()&0xffff),1);t(23u<<26|3<<21|4<<16|5<<11|(rnd()&0x7ff),1);}
int l[]={33,129,193,225,257,289,417,449};for(i=0;i<8;i++)for(j=0;j<50;j++)t(19u<<26|(rnd()&0x7fff)<<11|l[i]<<1,1);
for(j=0;j<50;j++){t(19u<<26|(rnd()&7)<<23|(rnd()&7)<<18,1);t(31u<<26|3<<21|(rnd()&255)<<12|144<<1,1);t(31u<<26|(rnd()&7)<<23|512<<1,1);}
int a[]={18,20,21,25,28,29,30,31};for(i=0;i<8;i++)for(rc=0;rc<2;rc++){u32 o=3<<21|4<<16|(a[i]==25?0:5)<<11|(a[i]<25?0:6)<<6|a[i]<<1|rc;t(59u<<26|o,6000);t(63u<<26|o,4000);}
int x[]={12,14,15,40,72,136,264};for(i=0;i<7;i++)for(rc=0;rc<2;rc++)t(63u<<26|3<<21|5<<11|x[i]<<1|rc,2000);
for(i=0;i<2;i++)for(j=0;j<1500;j++)t(63u<<26|(rnd()&7)<<23|4<<16|5<<11|(i*32)<<1,1);
for(i=0;i<32;i++){if(i==1||i==2||i>=24&&i<29)continue;for(j=0;j<6;j++){t(63u<<26|i<<21|38<<1|(j&1),1);t(63u<<26|i<<21|70<<1|(j&1),1);}}
for(j=0;j<300;j++){t(63u<<26|(rnd()&7)<<23|(rnd()&7)<<18|64<<1,1);t(63u<<26|(rnd()%6)<<23|(rnd()&15)<<12|134<<1|(j&1),1);t(63u<<26|(rnd()&0xfc)<<17|5<<11|711<<1|(j&1),1);}
t(63u<<26|3<<21|23<<1|4<<16|5<<11|6<<6,200);
return 0;}
