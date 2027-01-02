Random PowerPC instructions with the registers before and after, made by running them under qemu's user mode.

    powerpc-linux-gnu-gcc -O1 -static -mcpu=604 -w gen.c -o gen
    qemu-ppc -cpu 604 ./gen > vectors.txt
    PPC_VECTORS=$PWD/vectors.txt cargo test --release -p fridge-cpu ppc
