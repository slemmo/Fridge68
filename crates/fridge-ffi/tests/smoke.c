// Checks that fridge.h matches the Rust side. Built by scripts/c-interface-test.sh.
#include "fridge.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv) {
    assert(argc == 3 || argc == 4);
    setbuf(stdout, NULL);
    char text[200];
    assert(fridge_check_rom(argv[1], text, sizeof text));
    puts(text);
    size_t sizes;
    uint32_t model = fridge_check_rom(argv[1], text, sizeof text);
    const uint32_t *kb = fridge_ram_sizes(model, &sizes);
    assert(sizes >= 3 && kb[0] >= 1024);
    uint32_t least = kb[0];
    fridge_ram_sizes(0, &sizes);
    assert(sizes == 0);
    assert(!fridge_check_rom("/nonexistent", text, 10) && strlen(text) == 9);

    FridgeHardDisk hd = {argv[2], 3, true};
    FridgeConfig c = {argv[1], least, 2, &hd, 1, NULL, 3000000000u, NULL, -1, true, FridgeMonitorMultipleScan, 0, NULL, false};
    if (argc == 4) c.cd_id = 4;
    FridgeConfig bad = c;
    bad.ram_kb = 3000;
    assert(!fridge_start(&bad, text, sizeof text));
    puts(text);
    bad = c;
    bad.cd_id = 3;
    assert(!fridge_start(&bad, text, sizeof text));
    puts(text);
    FridgeSession *s = fridge_start(&c, text, sizeof text);
    assert(s);
    fridge_speed(s, FridgeSpeedUnlimited);
    if (argc == 4) fridge_insert_cd(s, argv[3]);
    fridge_insert(s, 1, "/nonexistent", false);
    // The 840AV looks for hard disks late.
    for (int i = 0; i < 15 && (i < 2 || !fridge_status(s).hd_activity); i++) sleep(1);
    static uint8_t px[FRIDGE_MAX_WIDTH * FRIDGE_MAX_HEIGHT * 4];
    uint32_t w, h;
    uint64_t n = fridge_frame(s, 0, px, &w, &h);
    int card = model == FridgeModelII;
    int large = model == FridgeModelIIsi || model == FridgeModelIIci || model == FridgeModelQuadra605 ||
                model == FridgeModelQuadra700 || model == FridgeModelQuadra800 ||
                model == FridgeModelQuadra840av;
    assert(w == (card ? 1024 : large ? 640 : 512) && h == (card ? 768 : large ? 480 : 342) && px[3] == 255);
    FridgeStatus st = fridge_status(s);
    printf("frame %llu, %.0f%%, %.1f MIPS, disk commands %llu\n", (unsigned long long)n, st.speed_percent, st.mips,
           (unsigned long long)st.hd_activity);
    assert(n > 200 && st.speed_percent > 200 && st.hd_activity > 0 && !st.halted && !st.paused);
    assert(fridge_message(s, text, sizeof text));
    puts(text);
    assert(!fridge_message(s, text, sizeof text));
    fridge_speed(s, FridgeSpeedAccelerated);
    sleep(2);
    st = fridge_status(s);
    printf("%.0f%%, processor %.1f times as fast\n", st.speed_percent, st.acceleration);
    assert(st.speed_percent > 95 && st.speed_percent < 105 && st.acceleration > 1);
    if (argc == 4) {
        assert(fridge_cd(s, text, sizeof text) && !strcmp(text, argv[3]));
        fridge_eject_cd(s);
        fridge_insert_cd(s, "/nonexistent");
        sleep(1);
        assert(!fridge_cd(s, text, sizeof text) && !fridge_status(s).cd_waiting);
        assert(fridge_message(s, text, sizeof text));
        puts(text);
    }
    fridge_stop(s);
    return 0;
}
