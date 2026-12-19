#ifndef OBELISK_TEST_PS1_COMPOSITION_PROBE_H
#define OBELISK_TEST_PS1_COMPOSITION_PROBE_H

enum {
    COMP_WIDTH = 1024, COMP_HEIGHT = 512, COMP_READBACK = 0x30000,
    COMP_READ_BYTES = COMP_WIDTH * COMP_HEIGHT * 2,
};
_Static_assert(COMP_READBACK - 4 >= PS1_BSS + PS1_BSS_SIZE &&
               COMP_READBACK + COMP_READ_BYTES + 4 <= PS1_RAM_SIZE, "full VRAM DMA must fit in guest RAM");

/* Literal RGB555/STP, independent of packet decoding, the edge walker and the
   core's shader. Both 8x8 panels start at 34e9. A covers local rows [2,6),
   B covers columns [2,6); the 16 pixels where they cross differ by order.
   A's modulated 4-bit palette is b288,skip,8000,1509,bf2a,5fef,0000,8020
   (RGB multipliers 64,160,96). Only its STP entries average with the
   destination. Index 6 writes black; index 1 does not write at all.
   B modulates DD71's (17,11,23) with (64+16y,192-16y,32+16y), then adds
   to the destination with per-channel saturation. No dithering on either. */
static uint16_t composition_cross(unsigned x, unsigned y, bool reversed)
{
    static const uint16_t horizontal[8] = {
        0xb1a8, 0x34e9, 0x9864, 0x1509, 0xba09, 0x5fef, 0x0000, 0x9884,
    };
    static const uint16_t vertical[8] = {
        0xcaf1, 0xd6d3, 0xe295, 0xee77, 0xfa5a, 0xfe1c, 0xfdfe, 0xfdbf,
    };
    static const uint16_t overlap[2][4][4] = {
        {
            { 0xc610, 0xc2b5, 0xe7b5, 0xfffb }, { 0xd1f2, 0xce97, 0xf397, 0xfffd },
            { 0xddd5, 0xda7a, 0xff7a, 0xffff }, { 0xe997, 0xe63c, 0xff3c, 0xffff },
        }, {
            { 0xb14a, 0x1509, 0xcecf, 0x5fef }, { 0xb52b, 0x1509, 0xd6d0, 0x5fef },
            { 0xbd2d, 0x1509, 0xdab2, 0x5fef }, { 0xbd0e, 0x1509, 0xde93, 0x5fef },
        },
    };
    bool a = y >= 2 && y < 6, b = x >= 2 && x < 6;
    if (a && b)
        return overlap[reversed][y - 2][x - 2];
    return a ? horizontal[x] : (b ? vertical[y] : 0x34e9);
}

static uint16_t composition_pixel(unsigned x, unsigned y)
{
    if (x >= 32 && x < 80 && y >= 32 && y < 40) {
        if (x < 40 || (x >= 64 && x < 72))
            return composition_cross(x & 7, y - 32, x >= 64);
        return 0x34e9;
    }
    if (x >= 32 && x < 64 && (x & 7) < 4 && y >= 48 && y < 52) {
        /* SCPH-5501 09STM.txt, flat quad 2Ah over 0000,2108,5ef7,7fff.
           The guest additionally seeds bit 15 in columns 1 and 3. */
        static const uint16_t stm[4][4] = {
            { 0x2108, 0x318c, 0x4e73, 0x5ef7 }, { 0x4210, 0x6318, 0x7fff, 0x7fff },
            { 0x0000, 0x0000, 0x1ce7, 0x3def }, { 0x1084, 0x318c, 0x6f7b, 0x7fff },
        };
        unsigned e6 = (x - 32) / 8;
        if ((e6 & 2) && (x & 1))
            return (x & 3) == 1 ? 0xa108 : 0xffff;
        return stm[y - 48][x & 3] | ((e6 & 1) << 15);
    }
    if (y >= 56 && y < 60) {
        /* 10DTH.txt: red 2 with 808080 modulation, then the raw control. */
        if (x >= 32 && x < 36)
            return 1 + ((x ^ y) & 1);
        if (x >= 40 && x < 44)
            return 2;
    }
    if (x >= 48 && x < 64 && y >= 64 && y < 68) {
        if (x < 49 || x >= 57)
            return 0x4210; /* untouched halves and background */
        unsigned i = x - 49;
        if (y < 66) {
            /* Raw zero preserves gray. STP black must overwrite it. */
            static const uint16_t raw[] = { 0xc210, 0x4210, 0x8000, 0x1cf3, 0xd695, 0x7fff, 1, 0x8021 };
            return raw[i];
        }
        return (28 - 3 * i) | ((4 + 2 * i) << 5) | (i << 10);
    }
    if (y == 72 && x >= 32 && x < 40) {
        /* Includes both untouched sibling words after a backing VRAM fill. */
        static const uint16_t cached[] = {
            0x1236, 0x1247, 0x179c, 0x18ad, 0x1358, 0x1469, 0x157a, 0x168b
        };
        return cached[x - 32];
    }
    /* Physical VRAM, not folded into the visible window. Check both ends of
       the read, the packed source, the direct texels and the CLUT itself. */
    if (y == 0 && x < 2)
        return x ? 0x2468 : 0x9357;
    if (y == 511 && x >= 1022)
        return x == 1022 ? 0x6b35 : 0xa57c;
    if (y == 256 && (x == 960 || x == 961))
        return x == 960 ? 0x3210 : 0x7654;
    if (y == 257 && (x == 332 || x == 333))
        return x == 332 ? 0xdd71 : 0x0002;
    if (y == 300 && x >= 1008 && x < 1016) {
        static const uint16_t clut[] = { 0xc210, 0, 0x8000, 0x1cf3, 0xd695, 0x7fff, 1, 0x8021 };
        return clut[x - 1008];
    }
    return 0;
}

static void check_composition_readback(const uint8_t *ram)
{
    for (unsigned y = 0; y < COMP_HEIGHT; ++y) {
        for (unsigned x = 0; x < COMP_WIDTH; x += 2) {
            unsigned address = COMP_READBACK + (y * COMP_WIDTH + x) * 2;
            uint32_t lo = composition_pixel(x, y), hi = composition_pixel(x + 1, y);
            uint32_t actual = ram_word(ram, address), expected = lo | (hi << 16);
            if (actual != expected) {
                fprintf(stderr, "%s: GPUREAD(%u,%u) RAM[%#x] = %08" PRIx32 ", expected %08" PRIx32 "\n",
                        scenario, x, y, address, actual, expected);
                exit(EXIT_FAILURE);
            }
        }
    }
}

static void check_ps1_composition(void)
{
    enum { FIELDS = 8 };
    uint8_t trace[FIELDS][PS1_BSS_SIZE]; /* the 1 MiB image stays in guest RAM */
    load_ps1(&ps1_composition);
    uint8_t *ram = ps1_ram();
    for (unsigned replay = 0; replay < 2; ++replay) {
        if (replay)
            reset_ps1();
        guest.dma_gate = 0;
        expect_ram(ram, COMP_READBACK - 4, 0);
        expect_ram(ram, COMP_READBACK, 0);
        expect_ram(ram, COMP_READBACK + COMP_READ_BYTES - 4, 0);
        expect_ram(ram, COMP_READBACK + COMP_READ_BYTES, 0);
        /* Skipping any part of the transfer must not look like black VRAM. */
        memset(ram + COMP_READBACK, 0xa5, COMP_READ_BYTES);
        uint32_t beat = 0;
        size_t total = 0;
        for (unsigned field = 0; field < FIELDS; ++field) {
            if (field == 1)
                write_ram(ram, POLY_GATE, guest.dma_gate = 1);
            run_ps1_field(); /* also verifies the entire visible frame and signature */
            CHECK(ps1_ram() == ram);
            total += frame.audio_frames;
            expect_ram(ram, COMP_READBACK - 4, 0x13572468);
            expect_ram(ram, COMP_READBACK + COMP_READ_BYTES, 0xbdf09ace);
            expect_ram(ram, POLY_GATE, guest.dma_gate);
            expect_dma_bits(ram, POLY_BOOT_GPU, GPU_DRAW_BITS | GPU_DIR | (1u << 23), 1u << 23);
            if (field == 0) {
                expect_ram(ram, COMP_READBACK, 0xa5a5a5a5);
                expect_ram(ram, COMP_READBACK + COMP_READ_BYTES - 4, 0xa5a5a5a5);
            }
            if (field == 1) {
                uint32_t mask = GPU_DIR | GPU_DREQ | GPU_COMMAND_READY | GPU_READ_READY | GPU_WRITE_READY | GPU_DRAW_BITS;
                uint32_t ready = GPU_COMMAND_READY | GPU_WRITE_READY | 0x715;
                expect_dma_bits(ram, POLY_DRAW_GPU, mask, ready);
                /* The FIFO is empty during a readback (05SDR). */
                expect_dma_bits(ram, POLY_READ_GPU, mask,
                                GPU_DIR | GPU_DREQ | GPU_READ_READY | GPU_WRITE_READY | 0x715);
                expect_dma_bits(ram, POLY_IDLE_GPU, mask, GPU_DIR | ready);
                expect_ram(ram, POLY_READ_CHCR, 0x200);
                expect_ram(ram, POLY_READ_MADR, COMP_READBACK + COMP_READ_BYTES);
                expect_ram(ram, POLY_READ_BCR, 512);
                check_composition_readback(ram);
            }
            uint32_t next = ram_word(ram, POLY_BEAT);
            CHECK(field ? next > beat : next == 0);
            beat = next;
            if (replay)
                CHECK(memcmp(trace[field], ram + PS1_BSS, sizeof(trace[field])) == 0);
            else
                memcpy(trace[field], ram + PS1_BSS, sizeof(trace[field]));
        }
        CHECK(total == (uint64_t)FIELDS * PS1_AUDIO_HZ * PS1_FPS_DEN / PS1_FPS_NUM);
        if (replay)
            printf("%s; overlap A/B %08" PRIx32 ", B/A %08" PRIx32 "; 4 ABR x 4 E6, dither/raw; "
                   "%u RGB555 pairs, 256x240 RGB, signature %08" PRIx32 ", heartbeat %" PRIu32
                   ", %zu silent frames/%u fields; exact reset replay\n", composition_scene.description,
                   ram_word(ram, COMP_READBACK + (34 * COMP_WIDTH + 34) * 2),
                   ram_word(ram, COMP_READBACK + (34 * COMP_WIDTH + 66) * 2),
                   (unsigned)(COMP_READ_BYTES / 4), ram_word(ram, POLY_SIGNATURE), beat, total, (unsigned)FIELDS);
    }
    unload_ps1();
    run_idle();
}

#endif
