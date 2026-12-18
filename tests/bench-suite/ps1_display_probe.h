#ifndef OBELISK_TEST_PS1_DISPLAY_PROBE_H
#define OBELISK_TEST_PS1_DISPLAY_PROBE_H

/* phase1i-display.exe changes the display mode in five VBlanks. Each change
 * takes effect at the next field start, so each frame's size, depth, rate,
 * audio and AV announcement follow the mode of the field it shows. */
enum {
    DISP_SIGNATURE = PS1_BSS, DISP_BEAT = PS1_BSS + 4, DISP_LOG = PS1_BSS + 8,
    DISP_STEPS = 7, DISP_FIELDS = 8, DISP_BSS_SIZE = 8 + 4 * DISP_STEPS,
    DISP_X = 96, DISP_Y = 48,
};
static const struct ps1_exe ps1_display = {
    .uri = FIXTURE("phase1i-display.exe"), .text_size = PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x4453c0de,
};

enum { NO_NOTICE, GEOMETRY_NOTICE, AV_NOTICE };
static const struct display_field {
    unsigned width, height, lines, notice;
    double average_lines; /* an interlaced mode reports its two fields' mean */
    bool pal, depth24, shown;
    uint32_t gpustat;     /* logged at this field's IRQ0 */
} display_fields[DISP_FIELDS] = {
    { 256, 240, 263, NO_NOTICE, 263, false, false, false, 0x14802000 },
    { 640, 480, 262, AV_NOTICE, 262.5, false, true, true, 0x14ee0000 }, /* short field, display off */
    { 640, 480, 263, NO_NOTICE, 262.5, false, true, true, 0x146e2000 },
    { 256, 313, 314, AV_NOTICE, 314, true, false, true, 0x14102000 },   /* range clamped to 313 lines */
    { 320, 313, 314, GEOMETRY_NOTICE, 314, true, false, true, 0x14122000 },
    { 256, 240, 263, AV_NOTICE, 263, false, false, true, 0x14002000 },
    { 256, 240, 263, NO_NOTICE, 263, false, false, true, 0x14002000 },
    { 256, 240, 263, NO_NOTICE, 263, false, false, true, 0 },
};
static unsigned display_field;

static double display_rate(const struct display_field *f)
{
    return 107386350.0 / ((f->pal ? 6810.0 : 6825.0) * f->average_lines);
}

/* The guest fills two rectangles and uploads a 6x2 block; the rest of VRAM
 * stays zero. */
static uint16_t display_vram(unsigned x, unsigned y)
{
    static const uint16_t upload[12] = {
        0x8001, 0x1234, 0xfedc, 0x0f0f, 0x7c00, 0x83e0, 0xabcd, 0x5555, 0xaaaa, 0x0000, 0xffff, 0x4321,
    };
    x &= 1023;
    y &= 511;
    if (x >= 101 && x < 107 && y >= 50 && y < 52)
        return upload[(y - 50) * 6 + x - 101];
    if (x >= 96 && x < 160 && y >= 48 && y < 80)
        return 0x021f;
    if (x >= 160 && x < 208 && y >= 64 && y < 364)
        return 0x7d02;
    return 0;
}

/* A 24-bit pixel pair spans three halfwords, red first. */
static uint32_t display_rgb24(unsigned x, unsigned y)
{
    unsigned h = DISP_X + 3 * (x / 2), row = DISP_Y + y;
    uint32_t a = display_vram(h, row), b = display_vram(h + 1, row), c = display_vram(h + 2, row);
    if (x % 2 == 0)
        return ((a & 0xff) << 16) | (a & 0xff00) | (b & 0xff);
    return ((b >> 8) << 16) | ((c & 0xff) << 8) | (c >> 8);
}

static void check_display_geometry(const struct retro_game_geometry *g, const struct display_field *f)
{
    CHECK(g->base_width == f->width && g->base_height == f->height);
    CHECK(g->max_width == PS1_MAX_WIDTH && g->max_height == PS1_MAX_HEIGHT);
    CHECK(g->aspect_ratio == 4.0f / 3.0f);
}

static void check_display_rate(double fps, const struct display_field *f)
{
    CHECK(fabs(fps - display_rate(f)) <= 1e-9 * fps);
}

static void display_video(const void *data, unsigned width, unsigned height, size_t pitch)
{
    const struct display_field *f = &display_fields[display_field];
    CHECK(width == f->width && height == f->height && pitch == width * sizeof(uint32_t));
    CHECK(frame.av_infos == (f->notice == AV_NOTICE) && frame.geometries == (f->notice == GEOMETRY_NOTICE));
    if (f->notice == AV_NOTICE) {
        check_display_geometry(&frame.av.geometry, f);
        check_display_rate(frame.av.timing.fps, f);
        CHECK(frame.av.timing.sample_rate == PS1_AUDIO_HZ);
    } else if (f->notice == GEOMETRY_NOTICE) {
        check_display_geometry(&frame.geometry, f);
    }
    /* GP1(05h) moves the source in the same field. Start on the high
     * half of a word, then wrap to end on the low half of a lit word. */
    unsigned origin = display_field < 5 ? DISP_X : (display_field == 5 ? 101 : 865);
    const uint8_t *ram = ps1_ram();
    for (unsigned i = 0; i < DISP_STEPS; ++i)
        expect_ram(ram, DISP_LOG + 4 * i, i <= display_field ? display_fields[i].gpustat : 0);
    expect_ram(ram, DISP_SIGNATURE, display_field + 1 >= DISP_STEPS ? ps1_display.signature : 0);
    for (unsigned y = 0; y < height; ++y) {
        for (unsigned x = 0; x < width; ++x) {
            uint32_t pixel, expected = 0;
            memcpy(&pixel, (const uint8_t *)data + y * pitch + x * sizeof(pixel), sizeof(pixel));
            if (f->shown)
                expected = f->depth24 ? display_rgb24(x, y) : polygon_xrgb(display_vram(origin + x, DISP_Y + y));
            expect_word("display XRGB", y * width + x, pixel & 0xffffff, expected);
        }
    }
}

static void check_ps1_display(void)
{
    const uint64_t audio_frame = 768ull * 715909;
    uint8_t trace[DISP_FIELDS][DISP_BSS_SIZE];
    load_ps1(&ps1_display);
    uint8_t *ram = ps1_ram();
    for (unsigned replay = 0; replay < 2; ++replay) {
        if (replay)
            reset_ps1();
        uint64_t remainder = 0, subticks = 0;
        size_t total = 0;
        uint32_t beat = 0;
        for (display_field = 0; display_field < DISP_FIELDS; ++display_field) {
            const struct display_field *f = &display_fields[display_field];
            uint64_t field = (uint64_t)f->lines * (f->pal ? 6810 : 6825) * 225792;
            subticks += field;
            uint64_t due = remainder + field;
            remainder = due % audio_frame;
            frontend.expect_av_infos = f->notice == AV_NOTICE;
            frontend.expect_geometries = f->notice == GEOMETRY_NOTICE;
            run_frame((size_t)(due / audio_frame));
            CHECK(ps1_ram() == ram);
            total += frame.audio_frames;
            /* What the frontend was last told is what the core now reports. */
            struct retro_system_av_info av = {0};
            core.retro_get_system_av_info(&av);
            check_display_geometry(&av.geometry, f);
            check_display_rate(av.timing.fps, f);
            if (display_field + 1 >= DISP_STEPS) {
                uint32_t next = ram_word(ram, DISP_BEAT);
                CHECK(next > beat);
                beat = next;
            }
            if (replay)
                CHECK(memcmp(trace[display_field], ram + PS1_BSS, DISP_BSS_SIZE) == 0);
            else
                memcpy(trace[display_field], ram + PS1_BSS, DISP_BSS_SIZE);
        }
        CHECK(total == subticks / audio_frame);
        if (replay)
            printf("PS1 display modes: 640x480i 24-bit, PAL 256x313 and 320x313, NTSC 256x240; "
                   "3 AV and 1 geometry announcements; signature %08" PRIx32 ", heartbeat %" PRIu32
                   ", %zu silent frames/%u fields; exact reset replay\n",
                   ps1_display.signature, beat, total, (unsigned)DISP_FIELDS);
    }
    unload_ps1();
    run_idle();
}

#endif
