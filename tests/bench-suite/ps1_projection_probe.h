#ifndef OBELISK_TEST_PS1_PROJECTION_PROBE_H
#define OBELISK_TEST_PS1_PROJECTION_PROBE_H

enum {
    PROJ_ENABLED_SR = PS1_BSS + 0x34, PROJ_BOOT_SR = PS1_BSS + 0x38,
    PROJ_LOG = PS1_BSS + 0x40, PROJ_LOG_STRIDE = 0x50, PROJ_OT = PS1_BSS + 0x140, PROJ_BUCKETS = 8,
    PROJ_PACKETS = PS1_BSS + 0x180, PROJ_PACKET_SIZE = 32, PROJ_READBACK = PS1_BSS + 0x200,
    PROJ_X = 48, PROJ_Y = 36, PROJ_WIDTH = 48, PROJ_HEIGHT = 28, PROJ_BYTES = PROJ_WIDTH * PROJ_HEIGHT * 2,
    PROJ_BSS_SIZE = PROJ_READBACK - PS1_BSS + PROJ_BYTES + 4,
};
_Static_assert(PROJ_LOG + 3 * PROJ_LOG_STRIDE <= PROJ_OT - 4 &&
               PROJ_OT + PROJ_BUCKETS * 4 + 4 <= PROJ_PACKETS &&
               PROJ_PACKETS + 3 * PROJ_PACKET_SIZE <= PROJ_READBACK - 4 &&
               PS1_BSS + PROJ_BSS_SIZE <= PS1_RAM_SIZE, "projection guest scratch layout");

/* Closed form for this mesh, independent of the GTE, GP0 stream and edge
   walker. Both projected edges have length 16. Far is mapped (dy,dx) and
   drawn first; near is mapped (dx,dy). A zero texel leaves the lower layer
   intact, unlike a texel of 8000h. NCCS produces RGB (96,48,56) for far
   and (64,144,16) for near, against the GP0 modulation neutral of 128. */
static uint16_t projected_fragment(unsigned u, unsigned v, bool near_face, uint16_t under)
{
    if (v == 0 && u < 2)
        return u == 0 ? under : 0x8000;
    unsigned r = 4 + u, g = 5 + v, b = 3 + ((u + 2 * v) & 15);
    if (near_face) {
        r /= 2;
        g = g * 9 / 8;
        b /= 8;
    } else {
        r = r * 3 / 4;
        g = g * 3 / 8;
        b = b * 7 / 16;
    }
    return (uint16_t)(r + 32 * g + 1024 * b + 0x8000 * ((u + v) & 1));
}

static uint16_t projection_pixel(unsigned x, unsigned y)
{
    if (x < PROJ_X || y < PROJ_Y || x >= PROJ_X + PROJ_WIDTH || y >= PROJ_Y + PROJ_HEIGHT)
        return 0;
    uint16_t pixel = 0x30e5;
    if (x >= 52 && y >= 40 && x - 52 + y - 40 < 16)
        pixel = projected_fragment(y - 40, x - 52, false, pixel);
    if (x >= 56 && y >= 44 && x - 56 + y - 44 < 16)
        pixel = projected_fragment(x - 56, y - 44, true, pixel);
    return pixel;
}

static const struct ps1_scene projection_scene = {
    .pixel = projection_pixel, .description = "PS1 GTE: RTPT/NCLIP/AVSZ3, NCCS-lit textured DMA triangles",
    .ready_signature = 0x31485244,
};
static const struct ps1_exe ps1_projection = {
    .uri = FIXTURE("phase1h-projection.exe"), .text_size = 2 * PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x3148c0de, .scene = &projection_scene,
};

static void check_projection_face(const uint8_t *ram, unsigned face)
{
    /* A signed axis rotation and translation give camera (Y+16,-Z-32,768-X).
       From center (64,48) at focal distance 64 these depths give exact
       integer SXY on the hardware reciprocal, not an idealized float result. */
    static const struct { int32_t x, y, z; } projected[3][3] = {
        { { 56, 44, 128 }, { 72, 44, 256 }, { 56, 60, 512 } },    /* near */
        { { 76, 42, 512 }, { 76, 50, 128 }, { 84, 42, 1024 } },   /* backface */
        { { 52, 40, 1024 }, { 68, 40, 512 }, { 52, 56, 256 } },   /* far */
    };
    /* Primed RGB1/2, then NCCS results including their 24h GP0 CODE. */
    static const uint32_t rgb[] = { 0xce103254, 0xdec0ad75, 0x24109040, 0x24201820, 0x24383060 };
    static const uint32_t uv[2][3] = { { 0, 0x01150010, 0x1000 }, { 0, 0x01151000, 0x10 } };
    size_t log = PROJ_LOG + face * PROJ_LOG_STRIDE, packet = PROJ_PACKETS + face * PROJ_PACKET_SIZE;
    expect_ram(ram, log + 0x0c, face == 0 ? 0x1357 : (uint32_t)projected[face - 1][2].z); /* old SZ3 */
    for (unsigned i = 0; i < 3; ++i) {
        uint32_t sxy = (uint32_t)projected[face][i].x | ((uint32_t)projected[face][i].y << 16);
        expect_ram(ram, log + 4 * i, sxy);
        expect_ram(ram, log + 0x10 + 4 * i, (uint32_t)projected[face][i].z);
        expect_ram(ram, packet + 8 + 8 * i, sxy);
        expect_ram(ram, packet + 12 + 8 * i, uv[face == 2][i]);
    }
    int32_t area = (projected[face][1].x - projected[face][0].x) * (projected[face][2].y - projected[face][0].y)
                 - (projected[face][1].y - projected[face][0].y) * (projected[face][2].x - projected[face][0].x);
    uint32_t mac = 16u * (uint32_t)(projected[face][0].z + projected[face][1].z + projected[face][2].z);
    uint32_t slot = mac / 4096;
    expect_ram(ram, log + 0x1c, 1u << 12);          /* DQB clips IR0 only, not the FLAG summary */
    expect_ram(ram, log + 0x20, (uint32_t)area);     /* +256, -64, +256 */
    expect_ram(ram, log + 0x24, 0);                  /* cleared on NCLIP */
    expect_ram(ram, log + 0x28, slot);               /* 3, 6 (culled), 7 */
    expect_ram(ram, log + 0x2c, mac);
    expect_ram(ram, log + 0x30, 0);
    expect_ram(ram, log + 0x34, rgb[face + 2]);
    expect_ram(ram, log + 0x38, 0);
    expect_ram(ram, log + 0x3c, area > 0 ? PROJ_OT + 4 * slot : 0);
    expect_ram(ram, log + 0x40, 4096);               /* saturated IR0 */
    expect_ram(ram, log + 0x44, rgb[face]);           /* two preceding colors really shifted */
    expect_ram(ram, log + 0x48, rgb[face + 1]);
    expect_ram(ram, log + 0x4c, (uint32_t)projected[face][2].z); /* final RTPT MAC3 */
    expect_ram(ram, packet, area > 0 ? (7u << 24) | (PROJ_OT + 4 * (slot - 1)) : 0);
    expect_ram(ram, packet + 4, rgb[face + 2]);
}

static size_t projection_pair(unsigned x, unsigned y)
{
    return PROJ_READBACK + ((y - PROJ_Y) * PROJ_WIDTH + x - PROJ_X) * 2;
}

static void check_projection_dma(const uint8_t *ram, bool drawn)
{
    expect_ram(ram, PROJ_BOOT_SR, 0);
    expect_ram(ram, PROJ_ENABLED_SR, 1u << 30);
    expect_ram(ram, POLY_GATE, drawn ? 1 : 0);
    expect_ram(ram, POLY_OTC_CHCR, 2);
    expect_ram(ram, PROJ_OT - 4, 0x4f544c4f);
    expect_ram(ram, PROJ_OT + 4 * PROJ_BUCKETS, 0x4f544849);
    for (unsigned i = 0; i < PROJ_BUCKETS; ++i) {
        uint32_t link = i ? PROJ_OT + 4 * (i - 1) : 0x00ffffff;
        if (drawn && (i == 3 || i == 7))
            link = PROJ_PACKETS + (i == 7 ? 2 * PROJ_PACKET_SIZE : 0);
        expect_ram(ram, PROJ_OT + 4 * i, link);
    }
    uint32_t control = GPU_DIR | GPU_DREQ | GPU_COMMAND_READY | GPU_READ_READY | GPU_WRITE_READY | GPU_DRAW_BITS;
    uint32_t ready = GPU_COMMAND_READY | GPU_WRITE_READY;
    expect_dma_bits(ram, POLY_BOOT_GPU, control | (1u << 23), ready | (1u << 23));
    if (drawn) {
        for (unsigned i = 0; i < 3; ++i)
            check_projection_face(ram, i);
        expect_ram(ram, POLY_LINK_CHCR, 0x401);
        expect_ram(ram, POLY_LINK_MADR, 0x00ffffff);
        expect_dma_bits(ram, POLY_DRAW_GPU, control, (1u << 29) | GPU_DREQ | ready | 0x515);
        /* The FIFO is empty during a readback (05SDR). */
        expect_dma_bits(ram, POLY_READ_GPU, control,
                        GPU_DIR | GPU_DREQ | GPU_READ_READY | GPU_WRITE_READY | 0x515);
        expect_ram(ram, POLY_READ_CHCR, 0x200);
        expect_ram(ram, POLY_READ_BCR, PROJ_WIDTH / 2);
        expect_ram(ram, POLY_READ_MADR, PROJ_READBACK + PROJ_BYTES);
        expect_dma_bits(ram, POLY_IDLE_GPU, control, GPU_DIR | ready | 0x515);
        /* Transparent near at (56,44) exposes far; adjacent 8000h writes
           black. The next two pixels would differ if near were drawn first. */
        expect_ram(ram, projection_pair(56, 44), 0x80001866);
        expect_ram(ram, projection_pair(58, 44), 0x80a300a3);
    } else {
        for (unsigned i = 0; i < 3 * PROJ_LOG_STRIDE; i += 4)
            expect_ram(ram, PROJ_LOG + i, 0);
        for (unsigned i = 0; i < 3 * PROJ_PACKET_SIZE; i += 4)
            expect_ram(ram, PROJ_PACKETS + i, 0);
    }
    expect_ram(ram, PROJ_READBACK - 4, 0x51a7c0de);
    expect_ram(ram, PROJ_READBACK + PROJ_BYTES, 0xc0decafe);
    for (unsigned y = PROJ_Y; y < PROJ_Y + PROJ_HEIGHT; ++y) {
        for (unsigned x = PROJ_X; x < PROJ_X + PROJ_WIDTH; x += 2) {
            uint32_t expected = 0xdead0bad;
            if (drawn) {
                uint32_t lo = projection_pixel(x, y), hi = projection_pixel(x + 1, y);
                expected = lo | (hi << 16);
            }
            expect_ram(ram, projection_pair(x, y), expected);
        }
    }
}

static void check_ps1_projection(void)
{
    enum { FIELDS = 8, END = PS1_BSS + PROJ_BSS_SIZE };
    uint8_t trace[FIELDS][PROJ_BSS_SIZE];
    size_t audio[FIELDS];
    load_ps1(&ps1_projection);
    uint8_t *ram = ps1_ram(), *boot = malloc(PS1_RAM_SIZE); /* host-only RAM replay oracle */
    CHECK(boot != NULL);
    memcpy(boot, ram, PS1_RAM_SIZE);
    for (unsigned replay = 0; replay < 2; ++replay) {
        if (replay) {
            reset_ps1(); /* also requires no VFS reopen and an unmoved RAM map */
            CHECK(memcmp(ram, boot, PS1_RAM_SIZE) == 0);
        }
        for (unsigned off = 0; off < PROJ_BSS_SIZE; off += 4)
            expect_ram(ram, PS1_BSS + off, 0);
        guest.dma_gate = 0;
        uint32_t beat = 0;
        size_t total = 0;
        for (unsigned field = 0; field < FIELDS; ++field) {
            if (field == 1)
                write_ram(ram, POLY_GATE, guest.dma_gate = 1);
            run_ps1_field(); /* shared callbacks check every visible pixel, signature and silent sample */
            CHECK(ps1_ram() == ram);
            check_projection_dma(ram, field > 0);
            uint32_t next = ram_word(ram, POLY_BEAT);
            CHECK(next > beat);
            beat = next;
            total += frame.audio_frames;
            CHECK(memcmp(ram, boot, PS1_BSS) == 0 && memcmp(ram + END, boot + END, PS1_RAM_SIZE - END) == 0);
            if (replay) {
                CHECK(audio[field] == frame.audio_frames);
                CHECK(memcmp(trace[field], ram + PS1_BSS, PROJ_BSS_SIZE) == 0);
            } else {
                audio[field] = frame.audio_frames;
                memcpy(trace[field], ram + PS1_BSS, PROJ_BSS_SIZE);
            }
        }
        CHECK(total == (uint64_t)FIELDS * PS1_AUDIO_HZ * PS1_FPS_DEN / PS1_FPS_NUM);
        if (replay)
            printf("%s; NCLIP +256/-64/+256, OTZ 3/6/7 -> far/near; overlap %08" PRIx32
                   ", %u RGB555 pairs, 256x240 RGB, signature %08" PRIx32 ", heartbeat %" PRIu32
                   ", %zu silent frames/%u fields; exact 2 MiB RAM reset replay\n",
                   projection_scene.description, ram_word(ram, projection_pair(56, 44)),
                   (unsigned)(PROJ_BYTES / 4), ram_word(ram, POLY_SIGNATURE), beat, total, (unsigned)FIELDS);
    }
    free(boot);
    unload_ps1();
    run_idle();
}

#endif
