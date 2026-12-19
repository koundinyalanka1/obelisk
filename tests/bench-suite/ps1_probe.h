#ifndef OBELISK_TEST_PS1_PROBE_H
#define OBELISK_TEST_PS1_PROBE_H

#include <inttypes.h>

enum { PS1_TEXT = 0x10000, PS1_BLOCK = 2048, PS1_BSS = 0x11000, PS1_BSS_SIZE = 64 };
enum { PS1_FPS_NUM = 1431818, PS1_FPS_DEN = 23933, PS1_AUDIO_HZ = 44100 };
enum { PS1_MAX_WIDTH = 852, PS1_FILTER_WIDTH = 1024, PS1_MAX_HEIGHT = 624 };
enum {
    IRQ_VECTOR = 0x80, IRQ_JUMP = 0x08004080,
    VBLANK = 1, TMR0 = 0x10, TMR1 = 0x20, TMR2 = 0x40,
    CAUSE_IP_EXCCODE = 0xff7c, IP2 = 0x400, SR_IM2 = 0x400, SR_IEC = 1, SR_IEP = 4,
    IRQ_BOOT_STAT = PS1_BSS, IRQ_BOOT_MASK = PS1_BSS + 4,
    IRQ_MASKED_STAT = PS1_BSS + 8, IRQ_MASKED_CAUSE = PS1_BSS + 12,
    IRQ_DOTS = PS1_BSS + 16, IRQ_LINES = PS1_BSS + 20,
    IRQ_HEARTBEAT = PS1_BSS + 24, IRQ_COUNT = PS1_BSS + 28, IRQ_LOG = PS1_BSS + 32,
    IRQ_RECORD_SIZE = 32, IRQ_BSS_SIZE = 32 + 16 * IRQ_RECORD_SIZE,
};
enum {
    DMA_IRQ = 8, DMA_CHANNELS = (1 << 18) | (1 << 22), DMA_MASTER = 1 << 23,
    DMA_FLAG2 = 1 << 26, DMA_FLAG6 = 1 << 30,
    GPU_DREQ = 1u << 25, GPU_COMMAND_READY = 1u << 26, GPU_READ_READY = 1u << 27,
    GPU_WRITE_READY = 1u << 28, GPU_DIR = 3u << 29,
    DMA_STAGE = PS1_BSS, DMA_GATE = PS1_BSS + 4, DMA_ENTRIES = PS1_BSS + 8, DMA_BEAT = PS1_BSS + 12,
    DMA_BOOT_DPCR = PS1_BSS + 0x10, DMA_BOOT_DICR = PS1_BSS + 0x14, DMA_ACTIVE_DPCR = PS1_BSS + 0x18,
    OTC_MADR = PS1_BSS + 0x1c, OTC_BCR = PS1_BSS + 0x20, OTC_CHCR = PS1_BSS + 0x24,
    OTC_DICR = PS1_BSS + 0x28, OTC_STAT = PS1_BSS + 0x2c,
    LINK_CHCR = PS1_BSS + 0x30, LINK_DICR = PS1_BSS + 0x34, LINK_STAT = PS1_BSS + 0x38, LINK_GPU = PS1_BSS + 0x3c,
    UPLOAD_CHCR = PS1_BSS + 0x40, READ_CHCR = PS1_BSS + 0x44, READ_GPU = PS1_BSS + 0x48, DMA_SR = PS1_BSS + 0x4c,
    DMA_LOG = PS1_BSS + 0x50, DMA_RECORD_SIZE = 32, OT = PS1_BSS + 0xc4, OT_WORDS = 6,
    DMA_PACKET = PS1_BSS + 0xe0, DMA_READBACK = PS1_BSS + 0xf4, DMA_UPLOAD = PS1_BSS + 0x110,
    LINK_MADR = PS1_BSS + 0x130, UPLOAD_MADR = PS1_BSS + 0x134, UPLOAD_BCR = PS1_BSS + 0x138,
    READ_MADR = PS1_BSS + 0x13c, READ_BCR = PS1_BSS + 0x140, IDLE_GPU = PS1_BSS + 0x144, DMA_BSS_SIZE = 0x148,
};

enum {
    POLY_SIGNATURE = PS1_BSS, POLY_BEAT = PS1_BSS + 4, POLY_BOOT_GPU = PS1_BSS + 8,
    POLY_OTC_CHCR = PS1_BSS + 0xc, POLY_LINK_CHCR = PS1_BSS + 0x10, POLY_LINK_MADR = PS1_BSS + 0x14,
    POLY_DRAW_GPU = PS1_BSS + 0x18, POLY_READ_GPU = PS1_BSS + 0x1c, POLY_READ_CHCR = PS1_BSS + 0x20,
    POLY_READ_MADR = PS1_BSS + 0x24, POLY_READ_BCR = PS1_BSS + 0x28, POLY_IDLE_GPU = PS1_BSS + 0x2c,
    POLY_GATE = PS1_BSS + 0x30, TEX_STAGE = PS1_BSS + 0x34, TEX_UV0_GPU = PS1_BSS + 0x38,
    TEX_UV1_GPU = PS1_BSS + 0x54, TEX_TRI_GPU = PS1_BSS + 0x58,
    POLY_OT = PS1_BSS + 0x40, POLY_READBACK = PS1_BSS + 0x60, POLY_READ_X = 32, POLY_READ_Y = 32,
    POLY_WIDTH = 40, POLY_HEIGHT = 16, POLY_READ_BYTES = POLY_WIDTH * POLY_HEIGHT * 2,
    POLY_BSS_SIZE = POLY_READBACK - PS1_BSS + POLY_READ_BYTES + 4,
    POLY_FIRST = PS1_TEXT + 0x600, POLY_SECOND = PS1_TEXT + 0x700, GPU_DRAW_BITS = 0x1fff,
};

struct ps1_scene {
    uint16_t (*pixel)(unsigned x, unsigned y);
    const char *description;
    uint32_t ready_signature, first_header, second_header, draw_bits, uv1_bits;
};

struct ps1_exe {
    const char *uri;
    uint32_t text_size, entry_word, signature, fill_command, rgb;
    const struct ps1_scene *scene;
};

static uint16_t polygon_pixel(unsigned x, unsigned y);
static const struct ps1_exe ps1_display;
static void display_video(const void *data, unsigned width, unsigned height, size_t pitch);
static uint16_t texture_pixel(unsigned x, unsigned y);
static uint16_t indexed_pixel(unsigned x, unsigned y);
static uint16_t composition_pixel(unsigned x, unsigned y);
static const struct ps1_scene flat_scene = {
    polygon_pixel, "PS1 polygons: OTC/FIFO flat and Gouraud triangles/quads; shared edge, clip, mask, dither",
    0x1d06c1ea, 28u << 24, 33u << 24, 0x1a00, 0,
};
static const struct ps1_scene texture_scene = {
    texture_pixel, "PS1 textures: OTC/FIFO raw triangle and quad; affine UV, window, STP, masks, stale fill/clear",
    0x1e06c1ea, 54u << 24, 45u << 24, 0x1f55, 0x755,
};
static const struct ps1_scene indexed_scene = {
    indexed_pixel, "PS1 indexed textures: FIFO-split quad, 4/8-bit CLUT switches, row-wrap guards, 256x240 RGB",
    0x1f06c1ea, 11u << 24, 41u << 24, 0x61f, 0x69f,
};
static const struct ps1_scene composition_scene = {
    .pixel = composition_pixel, .description = "PS1 composition: crossed flat indexed/Gouraud direct quads",
    .ready_signature = 0x31475244,
};
static uint16_t sprite_pixel(unsigned x, unsigned y)
{
    if (x == 33 && y == 33)
        return 0x801f;
    if (x >= 34 && x <= 36 && y >= 36 && y <= 37) {
        static const uint16_t flipped[2][3] = {
            { 0x7c00, 0xbc0f, 0x7c1f }, { 0x03e0, 0xbc00, 0x7c00 },
        };
        return flipped[y - 36][x - 34];
    }
    if (x >= 32 && x < 48 && y >= 32 && y < 48)
        return 0x7c00;
    return x >= 50 && x < 58 && y >= 34 && y < 42 ? 0x03e0 : 0;
}
static const struct ps1_scene sprite_scene = {
    sprite_pixel, "PS1 sprites: fixed tiles and FIFO-split flipped 3x2 STP sprite",
    0x31495244, 19u << 24, 2u << 24, 0x318, 0,
};
static const struct ps1_exe ps1_sprites = {
    .uri = FIXTURE("phase1i-sprites.exe"), .text_size = PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x3149c0de, .scene = &sprite_scene,
};
static uint16_t line_pixel(unsigned x, unsigned y)
{
    bool vertical = (x == 33 || x == 43) && y >= 33 && y <= 43;
    bool horizontal = (y == 33 || y == 43) && x >= 33 && x <= 43;
    if (vertical || horizontal)
        return (uint16_t)(vertical + horizontal);
    if (y == 32 && x >= 48 && x <= 63)
        return (uint16_t)((17 * (x - 48)) >> 3);
    if (x == 63 && y >= 32 && y <= 40) {
        unsigned t = y - 32;
        unsigned r = ((255 * (8 - t) + 4) / 8) >> 3;
        unsigned g = ((255 * t + 4) / 8) >> 3;
        return (uint16_t)(r | (g << 5));
    }
    return x >= 48 && x <= 56 && y == 44 - (x - 48 + 1) / 2 ? 0x801f : 0;
}
static const struct ps1_scene line_scene = {
    line_pixel, "PS1 lines: additive joints, DMA-split Gouraud strip and masked-bit endpoint",
    0x4c4e5244, 13u << 24, 8u << 24, 0x800, 0,
};
static const struct ps1_exe ps1_lines = {
    .uri = FIXTURE("phase1i-lines.exe"), .text_size = PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x4c4ec0de, .scene = &line_scene,
};
static uint16_t copy_pixel(unsigned x, unsigned y)
{
    static const uint16_t row[5] = { 0x001f, 0x001f, 0x03e0, 0x7c00, 0x7fff };
    static const uint16_t masked[4] = { 0x001f, 0x801f, 0x801f, 0x7c00 };
    static const uint16_t wrapped[4] = { 0x8234, 0x8022, 0x8033, 0x9234 };
    if (y == 35 && x >= 52 && x < 70)
        return wrapped[2 + (x & 1)];
    if (y == 35 && x >= 48 && x < 52)
        return wrapped[x - 48];
    if (y >= 32 && y <= 34 && x >= 32 && x <= 36)
        return row[x - 32];
    return y == 32 && x >= 39 && x <= 42 ? masked[x - 39] : 0;
}
static const struct ps1_scene copy_scene = {
    copy_pixel, "PS1 VRAM copy: buffered row overlap, downward repeat, set/check masks and a DMA-split packet",
    0x43505244, 18u << 24, 60u << 24, 0, 0,
};
static const struct ps1_exe ps1_copy = {
    .uri = FIXTURE("phase1i-copy.exe"), .text_size = PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x4350c0de, .scene = &copy_scene,
};
enum { STATE_SIGNATURE = PS1_BSS, STATE_BEAT = PS1_BSS + 4, STATE_BSS_SIZE = 0x64 };
static const struct ps1_exe ps1_state = {
    .uri = FIXTURE("phase1i-state.exe"), .text_size = PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x5354c0de,
};
static const struct ps1_exe ps1_a = {
    FIXTURE("phase1a-a.exe"), PS1_BLOCK, 0x0c004003, 0x13579bdf, 0x020f0517, 0x100008, NULL,
};
static const struct ps1_exe ps1_b = {
    FIXTURE("phase1a-b.iso"), PS1_BLOCK, 0x0c004003, 0x2468ace0, 0x0206170b, 0x081000, NULL,
};
static const struct ps1_exe ps1_break = {
    .uri = FIXTURE("phase1a-break.exe"), .text_size = PS1_BLOCK, .entry_word = 0x0000000d,
};
static const struct ps1_exe ps1_irq = {
    .uri = FIXTURE("phase1b-irq.exe"), .text_size = PS1_BLOCK, .entry_word = 0x3c088000,
};
static const struct ps1_exe ps1_spu = {
    .uri = FIXTURE("phase1m-spu.exe"), .text_size = PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x53505534,
};
static const struct ps1_exe ps1_cdrom = {
    .uri = FIXTURE("phase1l-cdrom.exe"), .text_size = PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x4344c0de,
};
enum { PAD_BSS_SIZE = 0x50 };
static const struct ps1_exe ps1_pad = {
    .uri = FIXTURE("phase1k-pad.exe"), .text_size = PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x5041c0de,
};
enum { CARD_BSS_SIZE = 0x2e0, CARD_SIZE = 128 * 1024, CARD_SECTOR = 128 };
static const struct ps1_exe ps1_card = {
    .uri = FIXTURE("phase1k-card.exe"), .text_size = PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x4d43c0de,
};
enum { DUALSHOCK_BSS_SIZE = 0x110 };
static const struct ps1_exe ps1_dualshock = {
    .uri = FIXTURE("phase1k-dualshock.exe"), .text_size = PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x414ec0de,
};
static const struct ps1_exe ps1_dma = {
    .uri = FIXTURE("phase1c-dma.exe"), .text_size = PS1_BLOCK, .entry_word = 0x3c088000,
};
static const struct ps1_exe ps1_polygon = {
    .uri = FIXTURE("phase1d-poly.exe"), .text_size = PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x1d50c0de, .scene = &flat_scene,
};
static const struct ps1_exe ps1_texture = {
    .uri = FIXTURE("phase1e-texture.exe"), .text_size = PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x1e50c0de, .scene = &texture_scene,
};
static const struct ps1_exe ps1_indexed = {
    .uri = FIXTURE("phase1f-indexed.exe"), .text_size = 2 * PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x1f50c0de, .scene = &indexed_scene,
};
static const struct ps1_exe ps1_composition = {
    .uri = FIXTURE("phase1g-composition.exe"), .text_size = 2 * PS1_BLOCK,
    .entry_word = 0x3c101f80, .signature = 0x3147c0de, .scene = &composition_scene,
};
static struct {
    const struct ps1_exe *exe;
    uint32_t position, idle_ack, audio_remainder, dma_gate;
    bool unload_in_video;
} guest;

static void expect_word(const char *space, size_t address, uint32_t actual, uint32_t expected)
{
    if (actual != expected) {
        fprintf(stderr, "%s: %s[%#zx] = %#010" PRIx32 ", expected %#010" PRIx32 "\n",
                scenario, space, address, actual, expected);
        exit(EXIT_FAILURE);
    }
}

static uint32_t ram_word(const uint8_t *ram, size_t address)
{
    const uint8_t *p = ram + address;
    return p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}

static void expect_ram(const uint8_t *ram, size_t address, uint32_t expected)
{
    expect_word("RAM", address, ram_word(ram, address), expected);
}

static void write_ram(uint8_t *ram, size_t address, uint32_t value)
{
    for (unsigned i = 0; i < 4; ++i)
        ram[address + i] = (uint8_t)(value >> (8 * i));
}

static uint8_t *ps1_ram(void)
{
    uint8_t *ram = core.retro_get_memory_data(RETRO_MEMORY_SYSTEM_RAM);
    CHECK(ram != NULL && (uintptr_t)ram == frontend.mapped_address);
    CHECK(core.retro_get_memory_size(RETRO_MEMORY_SYSTEM_RAM) == PS1_RAM_SIZE);
    return ram;
}

/* Round-trip across frame calls and preserve the host's published mappings. */
static uint8_t *save_ps1_state(void)
{
    size_t size = core.retro_serialize_size();
    CHECK(size > PS1_RAM_SIZE && size <= 4u * 1024 * 1024);
    uint8_t *bytes = malloc(size);
    CHECK(bytes && core.retro_serialize(bytes, size));
    return bytes;
}

static void restore_ps1_state(const uint8_t *bytes)
{
    size_t size = core.retro_serialize_size();
    uint8_t *ram = ps1_ram();
    uint8_t *card = core.retro_get_memory_data(RETRO_MEMORY_SAVE_RAM);
    core.retro_reset();
    const size_t last = core.retro_get_memory_size(RETRO_MEMORY_SAVE_RAM) - 1;
    uint8_t before = card[last];
    card[last] ^= 0x5a;
    CHECK(!core.retro_unserialize(bytes, size - 1));
    CHECK(card[last] == (uint8_t)(before ^ 0x5a));
    CHECK(core.retro_unserialize(bytes, size));
    CHECK(ps1_ram() == ram && card == core.retro_get_memory_data(RETRO_MEMORY_SAVE_RAM));
    CHECK(card[last] == before);
    uint8_t *again = save_ps1_state();
    CHECK(memcmp(bytes, again, size) == 0);
    free(again);
}

static void check_ps1_boot_memory(void)
{
    uint8_t *ram = ps1_ram();
    check_storage(ram);
    expect_ram(ram, PS1_TEXT, guest.exe->entry_word);
    expect_ram(ram, PS1_TEXT + guest.exe->text_size - 4, guest.exe->fill_command);
    size_t bss_size = PS1_BSS_SIZE;
    if (guest.exe == &ps1_irq || guest.exe == &ps1_dma) {
        expect_ram(ram, IRQ_VECTOR, 0);
        expect_ram(ram, IRQ_VECTOR + 4, 0);
        bss_size = guest.exe == &ps1_irq ? IRQ_BSS_SIZE : DMA_BSS_SIZE;
    } else if (guest.exe == &ps1_state) {
        bss_size = STATE_BSS_SIZE;
    } else if (guest.exe == &ps1_pad) {
        bss_size = PAD_BSS_SIZE;
    } else if (guest.exe == &ps1_card) {
        bss_size = CARD_BSS_SIZE;
    } else if (guest.exe == &ps1_dualshock) {
        bss_size = DUALSHOCK_BSS_SIZE;
    } else if (guest.exe->scene && guest.exe->scene->first_header) {
        bss_size = POLY_BSS_SIZE;
        expect_ram(ram, POLY_FIRST, guest.exe->scene->first_header);
        expect_ram(ram, POLY_SECOND, guest.exe->scene->second_header);
    }
    for (size_t offset = 0; offset < bss_size; offset += 4)
        expect_ram(ram, PS1_BSS + offset, 0);
}

static void reset_ps1(void)
{
    uintptr_t address = (uintptr_t)ps1_ram();
    begin_io(guest.exe->uri);
    core.retro_reset();
    end_io();
    CHECK(io.attempts == 0);
    guest.audio_remainder = 0;
    CHECK((uintptr_t)ps1_ram() == address);
    check_ps1_boot_memory();
}

static void unload_ps1(void)
{
    check_storage(ps1_ram());
    frontend.may_map_ram = false;
    core.retro_unload_game();
    guest.exe = NULL;
    check_storage(NULL);
}

static uint32_t dma_pixel(unsigned x, unsigned y)
{
    static const uint32_t image[3][3] = {
        { 0xff0000, 0x00ff00, 0x0000ff },
        { 0xffffff, 0xff00ff, 0xffff00 },
        { 0x00ffff, 0x000000, 0x848484 },
    };
    if (guest.dma_gate == 2 && x >= 76 && x < 79 && y >= 25 && y < 28)
        return image[y - 25][x - 76];
    return guest.dma_gate >= 1 && x >= 48 && x < 80 && y >= 20 && y < 28 ? 0x081810 : 0;
}

static uint16_t polygon_pixel(unsigned x, unsigned y)
{
    static const uint16_t dithered_quad[4][4] = {
        { 0x4d87, 0x5189, 0x4d89, 0x518b },
        { 0x4da8, 0x4d88, 0x4daa, 0x4d8a },
        { 0x4dc7, 0x51c9, 0x4dc9, 0x55cb },
        { 0x4de8, 0x4dc8, 0x51ea, 0x55ca },
    };
    if (y >= 32 && y < 40) {
        if ((x >= 32 && x < 40) || (x >= 48 && x < 56))
            return (x % 16) + (y - 32) < 8 ? 0x001f : 0x03e0;
        if (x >= 64) {
            unsigned u = x - 64, v = y - 32;
            if (u + v < 8)
                return (uint16_t)((2 + 2 * u) | ((4 + 2 * v) << 5) | ((30 - 2 * (u + v)) << 10));
        }
    }
    if (x >= 32 && x <= 36 && y >= 43 && y <= 46)
        return 0xfc00;
    if (x >= 34 && x < 40 && y >= 44 && y < 48)
        return 0x03ff;
    if (x >= 65 && x < 69 && y >= 43 && y < 47)
        return dithered_quad[y - 43][x - 65];
    return 0;
}

static uint16_t texture_texel(unsigned column, unsigned row)
{
    if (row == 0 && column < 2)
        return column ? 0x8000 : 0;
    uint16_t rgb = (uint16_t)(0x04a1 + 0x0c01 * column + 0x0420 * row);
    return rgb | (((column + row) & 1) << 15);
}

static uint16_t texture_pixel(unsigned x, unsigned y)
{
    const uint16_t background = 0x1462;
    if (x < 32 || x >= 64 || y < 32 || y >= 48)
        return 0;
    if (x < 40 && y < 40) {
        unsigned dx = x - 32, dy = y - 32;
        if (dx + dy < 8) {
            uint16_t src = texture_texel((dx + 2 * dy) % 8, (2 * dy) % 8);
            return src ? src : background;
        }
    }
    if (x >= 44 && x < 52 && y < 40) {
        unsigned dx = x - 44, dy = y - 32;
        if (dx == 0 && dy == 0)
            return 0xa933;
        uint16_t src = dx + dy < 8 ? texture_texel(7 - dy, dx) : texture_texel(dx - 1, 8 - dy);
        return src ? (src | 0x8000) : background;
    }
    if (x >= 34 && x < 46 && y >= 43 && y < 45 && (x - 34) % 4 + (y - 43) < 2)
        return x < 42 ? 0xa903 : 0x5984;
    return background;
}

static uint16_t indexed_pixel(unsigned x, unsigned y)
{
    /* Literal GPUREAD pairs, low halfword first. No UV, CLUT or raster code
       is shared with the guest. Rows 34/35 use A; 36/37 use B; 38 restores A4. */
    static const uint32_t pairs[4][4] = {
        { 0x4210001f, 0xfc008000, 0x8000fc00, 0x001f4210 },
        { 0x03e0fc00, 0x7fff1234, 0x4210001f, 0xfc008000 },
        { 0x83e04210, 0x7c1f001f, 0x001f7c1f, 0x421083e0 },
        { 0x80007c1f, 0x03ff9357, 0x83e04210, 0x7c1f001f },
    };
    if (x >= 40 && x < 48 && y >= 34 && y <= 38) {
        uint32_t pair = pairs[y == 38 ? 0 : y - 34][(x - 40) / 2];
        return (uint16_t)(pair >> (16 * (x & 1)));
    }
    return x >= 32 && x < 64 && y >= 33 && y < 40 ? 0x4210 : 0;
}

static uint32_t polygon_component(uint32_t value)
{
    value &= 31;
    return (value << 3) | (value >> 2);
}

static uint32_t polygon_xrgb(uint16_t color)
{
    return (polygon_component(color) << 16) | (polygon_component(color >> 5) << 8) | polygon_component(color >> 10);
}

/* The two fixtures fill a 48x19 rectangle at (32,16). Probe an outer
 * corner, a straight edge, the adjacent background and the interior. */
static const struct {
    const char *name;
    unsigned scale, red, corner, edge, outside;
} filters[] = {
    { "pixel",    2, 255, 255, 255, 0 },
    { "sharp",    2, 255,  64, 255, 0 },
    { "enhanced", 2, 255,  64, 255, 0 },
    { "smooth",   1,   8,   6,   7, 1 },
    { "enhanced", 2,   8,   6,   7, 1 },
};
static unsigned filter_index;

static void filter_video(const void *data, unsigned width, unsigned height, size_t pitch)
{
    const unsigned scale = filters[filter_index].scale;
    CHECK(width == 256 * scale && height == 240 * scale && pitch == width * sizeof(uint32_t));
    if (scale == 2) {
        CHECK(frame.geometries == 1 && frame.geometry.max_width == PS1_FILTER_WIDTH);
        CHECK(frame.geometry.base_width == width && frame.geometry.base_height == height);
        CHECK(frame.geometry.aspect_ratio == 4.0f / 3.0f);
    }
    const unsigned samples[][3] = {
        { 32, 16, filters[filter_index].corner }, { 40, 16, filters[filter_index].edge },
        { 40, 15, filters[filter_index].outside }, { 40, 20, filters[filter_index].red },
    };
    for (unsigned i = 0; i < sizeof(samples) / sizeof(*samples); ++i) {
        unsigned index = (samples[i][1] * width + samples[i][0]) * scale;
        uint32_t pixel;
        memcpy(&pixel, (const uint8_t *)data + index * sizeof(pixel), sizeof(pixel));
        expect_word(frontend.filter, index, pixel & 0xffffff, samples[i][2] << 16);
    }
}

static void ps1_video(const void *data, unsigned width, unsigned height, size_t pitch)
{
    CHECK(frame.active && frame.videos == 0 && guest.exe != NULL);
    CHECK(frontend.requested_xrgb && frontend.allow_xrgb);
    CHECK(data != NULL && data != RETRO_HW_FRAME_BUFFER_VALID);
    if (frontend.filter) {
        filter_video(data, width, height, pitch);
        ++frame.videos;
        return;
    }
    if (guest.exe == &ps1_display) {
        display_video(data, width, height, pitch);
        ++frame.videos;
        return;
    }
    CHECK(width == 256 && height == 240 && pitch == 1024);
    const uint8_t *ram = ps1_ram();
    bool dma = guest.exe == &ps1_dma;
    const struct ps1_scene *scene = guest.exe->scene;
    if (dma) {
        expect_ram(ram, DMA_STAGE, guest.dma_gate + 1);
    } else if (scene) {
        expect_ram(ram, POLY_SIGNATURE, guest.dma_gate ? guest.exe->signature : scene->ready_signature);
    } else if (guest.exe == &ps1_state || guest.exe == &ps1_spu || guest.exe == &ps1_cdrom) {
        expect_ram(ram, STATE_SIGNATURE, guest.exe->signature);
    } else if (guest.exe != &ps1_irq && guest.exe != &ps1_pad && guest.exe != &ps1_card &&
               guest.exe != &ps1_dualshock) {
        expect_ram(ram, PS1_BSS + 4, guest.exe->signature);
        expect_ram(ram, PS1_BSS + 8, guest.position);
        expect_ram(ram, PS1_BSS + 12, guest.exe == &ps1_break ? 0 : 0x801f0ff0);
        expect_ram(ram, PS1_BSS + 16, guest.exe == &ps1_break ? 0 : 0x80010008);
        expect_ram(ram, PS1_BSS + 20, guest.idle_ack);
    }
    unsigned left = guest.position & 0xffff, top = guest.position >> 16;
    uint32_t rgb = guest.exe->rgb;
    if (guest.unload_in_video) {
        guest.unload_in_video = false;
        frame.expected_audio_frames = frame.audio_frames;
        unload_ps1();
    }
    for (unsigned y = 0; y < height; ++y) {
        for (unsigned x = 0; x < width; ++x) {
            uint32_t pixel;
            memcpy(&pixel, (const uint8_t *)data + y * pitch + x * sizeof(pixel), sizeof(pixel));
            bool inside = x >= left && x < left + 48 && y >= top && y < top + 19;
            uint32_t expected = dma ? dma_pixel(x, y) : (inside ? rgb : 0);
            if (scene)
                expected = guest.dma_gate ? polygon_xrgb(scene->pixel(x, y)) : 0;
            expect_word("XRGB", y * width + x, pixel & 0xffffff, expected);
        }
    }
    ++frame.videos;
}

static double check_ps1_av(void)
{
    struct retro_system_av_info av = {0};
    core.retro_get_system_av_info(&av);
    CHECK(av.geometry.base_width == 256 && av.geometry.base_height == 240);
    /* The largest picture of any mode: 640-pixel dots across a whole line,
     * and both 312-line fields of PAL interlace. */
    bool scaled = frontend.filter && filters[filter_index].scale == 2;
    CHECK(av.geometry.max_width == (scaled ? PS1_FILTER_WIDTH : PS1_MAX_WIDTH));
    CHECK(av.geometry.max_height == PS1_MAX_HEIGHT);
    CHECK(av.geometry.aspect_ratio == 4.0f / 3.0f);
    const double fps = (double)PS1_FPS_NUM / PS1_FPS_DEN;
    CHECK(av.timing.fps >= fps - 1e-9 && av.timing.fps <= fps + 1e-9);
    CHECK(av.timing.sample_rate == PS1_AUDIO_HZ && core.retro_get_region() == RETRO_REGION_NTSC);
    return av.timing.fps;
}

static void run_ps1_field(void)
{
    uint64_t accum = guest.audio_remainder + (uint64_t)PS1_AUDIO_HZ * PS1_FPS_DEN;
    guest.audio_remainder = (uint32_t)(accum % PS1_FPS_NUM);
    run_frame((size_t)(accum / PS1_FPS_NUM));
}

static void load_ps1(const struct ps1_exe *exe)
{
    const struct retro_game_info game = { .path = exe->uri };
    scenario = exe->uri;
    guest.exe = exe;
    guest.position = guest.idle_ack = guest.audio_remainder = 0;
    frontend.may_map_ram = true;
    frontend.requested_xrgb = false;
    begin_io(game.path);
    bool loaded = core.retro_load_game(&game);
    end_io();
    CHECK(loaded && io.opens > 0 && io.bytes >= exe->text_size && io.companion_bytes == 0);
    CHECK(frontend.requested_xrgb && frontend.achievements_disabled);
    check_ps1_av();
    check_ps1_boot_memory();
}

static void play_ps1(const struct ps1_exe *exe, uint32_t position, bool replay)
{
    load_ps1(exe);
    uint8_t *scratch = frontend.mapped_scratch;
    guest.position = position;
    if (position != 0)
        write_ram(ps1_ram(), PS1_BSS, position);
    run_ps1_field();
    expect_ram(scratch, 0, exe->signature);
    expect_ram(scratch, 1020, position);
    if (replay) {
        uintptr_t address = (uintptr_t)ps1_ram();
        const struct retro_game_info other = { .path = ps1_b.uri };
        refuse_game(&other, NULL);
        CHECK((uintptr_t)ps1_ram() == address);
        uint32_t next = (77u << 16) | 96u;
        guest.idle_ack = next;
        write_ram(ps1_ram(), PS1_BSS, next);
        run_ps1_field();
        CHECK((uintptr_t)ps1_ram() == address);
        write_ram(ps1_ram(), PS1_TEXT + exe->text_size - 4, 0x02000000);
        reset_ps1();
        CHECK(frontend.mapped_scratch == scratch);
        expect_ram(scratch, 0, 0);
        expect_ram(scratch, 1020, 0);
        guest.position = next;
        guest.idle_ack = 0;
        write_ram(ps1_ram(), PS1_BSS, next);
        run_ps1_field();
        guest.unload_in_video = true;
        run_ps1_field();
        CHECK(!guest.unload_in_video && guest.exe == NULL);
    } else {
        unload_ps1();
    }
    CHECK(frontend.mapped_scratch == NULL);
    run_idle();
}

static void check_ps1_filters(void)
{
    for (filter_index = 0; filter_index < sizeof(filters) / sizeof(*filters); ++filter_index) {
        struct ps1_exe exe = ps1_a;
        bool bright = filters[filter_index].red == 255;
        exe.uri = bright ? FIXTURE("filter-edge.exe") : FIXTURE("filter-step.exe");
        exe.fill_command = bright ? 0x020000ff : 0x02000008;
        frontend.filter = filters[filter_index].name;
        frontend.expect_geometries = filters[filter_index].scale == 2;
        play_ps1(&exe, (16u << 16) | 32u, false);
    }
    frontend.filter = NULL;
}

static void check_ps1_break(void)
{
    frontend.expected_message = ps1_break_message;
    frontend.messages = 0;
    load_ps1(&ps1_break);
    for (unsigned halt = 1; halt <= 2; ++halt) {
        if (halt == 2)
            reset_ps1();
        for (unsigned i = 0; i < 8; ++i) {
            run_ps1_field();
            CHECK(frontend.messages == halt);
        }
    }
    unload_ps1();
    frontend.expected_message = NULL;
    run_idle();
}

static void check_masked_timers(const uint8_t *ram)
{
    expect_ram(ram, IRQ_VECTOR, IRQ_JUMP);
    expect_ram(ram, IRQ_VECTOR + 4, 0);
    expect_ram(ram, IRQ_BOOT_STAT, 0);
    expect_ram(ram, IRQ_BOOT_MASK, 0);
    expect_ram(ram, IRQ_MASKED_STAT, TMR0 | TMR2);
    expect_word("masked Cause", IRQ_MASKED_CAUSE, ram_word(ram, IRQ_MASKED_CAUSE) & CAUSE_IP_EXCCODE, 0);
    uint32_t dots = ram_word(ram, IRQ_DOTS), lines = ram_word(ram, IRQ_LINES);
    CHECK(dots >= 2300 && dots <= 3100);
    CHECK(lines >= 6 && lines <= 10);
}

static void check_irq_record(const uint8_t *ram, uint32_t index)
{
    static const uint32_t timers[] = { TMR0, TMR2, TMR1 };
    uint32_t serviced = index < 3 ? timers[index] : VBLANK;
    uint32_t held = index == 1 ? 0 : TMR2;
    size_t record = IRQ_LOG + index * IRQ_RECORD_SIZE;
    expect_ram(ram, record, held | serviced);
    expect_word("IRQ Cause", record + 4, ram_word(ram, record + 4) & CAUSE_IP_EXCCODE, IP2);
    uint32_t epc = ram_word(ram, record + 8);
    CHECK((epc & 3) == 0 && epc >= 0x80010000u && epc < 0x80010200u);
    expect_ram(ram, record + 12, held);
    expect_ram(ram, record + 16, serviced);
    expect_ram(ram, record + 20, VBLANK | TMR0 | TMR1 | (index < 2 ? TMR2 : 0));
    if (index >= 2)
        CHECK(ram_word(ram, record + 24) > ram_word(ram, record - IRQ_RECORD_SIZE + 24));
    expect_word("IRQ Status", record + 28, ram_word(ram, record + 28) & (SR_IM2 | SR_IEP | SR_IEC), SR_IM2 | SR_IEP);
}

static void check_ps1_irq(void)
{
    enum { FIELDS = 9 };
    uint8_t original[FIELDS][IRQ_BSS_SIZE];
    load_ps1(&ps1_irq);
    const uint8_t *ram = ps1_ram();
    for (unsigned replay = 0; replay < 2; ++replay) {
        if (replay)
            reset_ps1();
        uint32_t entries = 0, heartbeat = 0;
        size_t total = 0, peak = 0;
        for (unsigned field = 0; field < FIELDS; ++field) {
            run_ps1_field();
            CHECK(ps1_ram() == ram);
            total += frame.audio_frames;
            if (frame.audio_frames > peak)
                peak = frame.audio_frames;
            if (field == 0)
                check_masked_timers(ram);
            entries = ram_word(ram, IRQ_COUNT);
            expect_word("IRQ count", IRQ_COUNT, entries, 3 + field + 1);
            for (uint32_t i = 0; i < entries; ++i)
                check_irq_record(ram, i);
            uint32_t beat = ram_word(ram, IRQ_HEARTBEAT);
            CHECK(beat > heartbeat);
            heartbeat = beat;
            if (replay)
                CHECK(memcmp(ram + PS1_BSS, original[field], IRQ_BSS_SIZE) == 0);
            else
                memcpy(original[field], ram + PS1_BSS, IRQ_BSS_SIZE);
        }
        CHECK(peak == 738 && total == (uint64_t)FIELDS * PS1_AUDIO_HZ * PS1_FPS_DEN / PS1_FPS_NUM);
        if (replay)
            printf("PS1 IRQ: TMR0/2/1, I_STAT %#" PRIx32 "->%#" PRIx32 ", VBlank +%" PRIu32
                   "/%u fields, heartbeat %" PRIu32 "; %.10f Hz, %zu silent frames/%u fields (max %zu); exact reset replay\n",
                   ram_word(ram, IRQ_LOG), ram_word(ram, IRQ_LOG + 12), entries - 3,
                   (unsigned)FIELDS, heartbeat, check_ps1_av(), total, (unsigned)FIELDS, peak);
    }
    unload_ps1();
    run_idle();
}

static void expect_dma_bits(const uint8_t *ram, size_t address, uint32_t mask, uint32_t expected)
{
    expect_word("masked RAM", address, ram_word(ram, address) & mask, expected);
}

static void check_dma_table(const uint8_t *ram, bool linked)
{
    expect_ram(ram, IRQ_VECTOR, 0x08004180);
    expect_ram(ram, IRQ_VECTOR + 4, 0);
    expect_ram(ram, DMA_BOOT_DPCR, 0x07654321);
    expect_ram(ram, DMA_BOOT_DICR, 0);
    expect_ram(ram, DMA_ACTIVE_DPCR, 0x0f654b21);
    expect_ram(ram, OTC_MADR, OT + 4 * (OT_WORDS - 1));
    expect_ram(ram, OTC_BCR, OT_WORDS);
    expect_ram(ram, OTC_CHCR, 2);
    expect_ram(ram, OTC_DICR, DMA_CHANNELS | DMA_FLAG6);
    expect_dma_bits(ram, OTC_STAT, DMA_IRQ, 0);
    expect_ram(ram, OT - 4, 0x61c0ffee);
    expect_ram(ram, OT + OT_WORDS * 4, 0x18375a9c);
    for (unsigned i = 0; i < OT_WORDS; ++i) {
        uint32_t next = i == 0 ? 0x00ffffff : OT + (i - 1) * 4;
        expect_ram(ram, OT + i * 4, linked && i == 3 ? DMA_PACKET : next);
    }
    expect_ram(ram, DMA_PACKET, linked ? (3u << 24) | (OT + 2 * 4) : 0);
    if (linked) {
        expect_dma_bits(ram, LINK_GPU, GPU_DIR | GPU_DREQ | GPU_WRITE_READY, (2u << 29) | GPU_DREQ | GPU_WRITE_READY);
        expect_ram(ram, LINK_MADR, 0x00ffffff);
        expect_ram(ram, LINK_CHCR, 0x401);
        expect_ram(ram, LINK_DICR, DMA_CHANNELS | DMA_FLAG2 | DMA_FLAG6);
        expect_dma_bits(ram, LINK_STAT, DMA_IRQ | VBLANK, VBLANK);
    }
}

static void check_dma_irq_log(const uint8_t *ram)
{
    uint32_t controls = DMA_CHANNELS | DMA_MASTER, still_pending = 0x80000000u | controls | DMA_FLAG2;
    uint32_t previous_epc = 0;
    for (unsigned i = 0; i < 3; ++i) {
        size_t record = DMA_LOG + i * DMA_RECORD_SIZE;
        expect_ram(ram, record, still_pending | (i == 0 ? DMA_FLAG6 : 0));
        expect_ram(ram, record + 4, still_pending);
        expect_ram(ram, record + 8, controls);
        expect_dma_bits(ram, record + 12, DMA_IRQ | VBLANK, DMA_IRQ | VBLANK);
        expect_ram(ram, record + 16, ram_word(ram, record + 12) & ~(uint32_t)DMA_IRQ);
        expect_dma_bits(ram, record + 20, CAUSE_IP_EXCCODE, IP2);
        uint32_t epc = ram_word(ram, record + 24);
        CHECK((epc & 3) == 0 && epc >= 0x80010000u && epc < 0x80010600u && epc > previous_epc);
        previous_epc = epc;
        expect_dma_bits(ram, record + 28, SR_IM2 | SR_IEP | SR_IEC, SR_IM2 | SR_IEP);
    }
    expect_dma_bits(ram, DMA_SR, SR_IM2 | SR_IEP | SR_IEC, SR_IM2 | SR_IEC);
}

static void check_dma_readback(const uint8_t *ram, bool finished)
{
    static const uint32_t readback[] = { 0x03e0001f, 0x7fff7c00, 0x03ff7c1f, 0x00007fe0, 0x0861c210 };
    expect_ram(ram, DMA_READBACK - 4, 0xa55a39c6);
    expect_ram(ram, DMA_READBACK + sizeof(readback), 0x1428beef);
    for (size_t i = 0; i < sizeof(readback) / sizeof(readback[0]); ++i)
        expect_ram(ram, DMA_READBACK + i * 4, finished ? readback[i] : 0xdead0bad);
    if (finished) {
        expect_ram(ram, UPLOAD_MADR, DMA_UPLOAD + 8 * 4);
        expect_ram(ram, UPLOAD_BCR, 4);
        expect_ram(ram, UPLOAD_CHCR, 0x201);
        expect_dma_bits(ram, READ_GPU, GPU_DIR | GPU_DREQ | GPU_READ_READY, GPU_DIR | GPU_DREQ | GPU_READ_READY);
        expect_ram(ram, READ_MADR, DMA_READBACK + sizeof(readback));
        expect_ram(ram, READ_BCR, 5);
        expect_ram(ram, READ_CHCR, 0x200);
        expect_dma_bits(ram, IDLE_GPU, GPU_DIR | GPU_DREQ | GPU_READ_READY, GPU_DIR);
    }
}

static void check_ps1_dma(void)
{
    enum { FIELDS = 8 };
    uint8_t original[FIELDS][DMA_BSS_SIZE];
    uint8_t *checkpoint = NULL;
    load_ps1(&ps1_dma);
    uint8_t *ram = ps1_ram();
    for (unsigned replay = 0; replay < 2; ++replay) {
        if (replay)
            reset_ps1();
        guest.dma_gate = 0;
        uint32_t heartbeat = 0;
        size_t total = 0;
        for (unsigned field = 0; field < FIELDS; ++field) {
            if (field == 1 || field == 2) {
                guest.dma_gate = field;
                write_ram(ram, DMA_GATE, field);
            }
            if (field == 1) {
                if (replay) restore_ps1_state(checkpoint);
                else checkpoint = save_ps1_state();
            }
            run_ps1_field();
            CHECK(ps1_ram() == ram);
            total += frame.audio_frames;
            expect_ram(ram, DMA_GATE, guest.dma_gate);
            check_dma_table(ram, field >= 1);
            check_dma_readback(ram, field >= 2);
            expect_ram(ram, DMA_ENTRIES, field >= 2 ? 3 : 0);
            if (field >= 2) {
                check_dma_irq_log(ram);
                uint32_t beat = ram_word(ram, DMA_BEAT);
                CHECK(beat > heartbeat);
                heartbeat = beat;
            } else {
                expect_ram(ram, DMA_BEAT, 0);
            }
            if (replay) {
                for (size_t offset = 0; offset < DMA_BSS_SIZE; offset += 4)
                    expect_word("DMA reset replay", PS1_BSS + offset, ram_word(ram, PS1_BSS + offset),
                                ram_word(original[field], offset));
            } else {
                memcpy(original[field], ram + PS1_BSS, DMA_BSS_SIZE);
            }
        }
        CHECK(total == (uint64_t)FIELDS * PS1_AUDIO_HZ * PS1_FPS_DEN / PS1_FPS_NUM);
        if (replay)
            printf("PS1 DMA: %u-word OTC, linked fill, 3x3 upload/readback; %" PRIu32
                   " IRQ3 entries, heartbeat %" PRIu32 ", %zu silent frames/%u fields; exact reset replay\n",
                   (unsigned)OT_WORDS, ram_word(ram, DMA_ENTRIES), heartbeat, total, (unsigned)FIELDS);
    }
    free(checkpoint);
    unload_ps1();
    run_idle();
}

/* GP1(10h), NOP and IRQ1 results from the SCPH-5501 gpustate captures. The
 * GPUSTAT checks drop bit 31 (line parity); the I_STAT checks keep only IRQ1. */
static void check_ps1_gpu_state(void)
{
    enum { FIELDS = 4, IDLE = 0x14802000, REQUESTED = IDLE | (1u << 24) };
    static const struct { uint32_t offset, mask, value; } log[] = {
        { 0x08, 0x7fffffff, IDLE },
        { 0x0c, ~0u, 0x2bcd1234 }, /* two pixels read back */
        { 0x10, ~0u, 0x2bc5a5a5 }, /* indices 2-5 keep the latch's upper bits */
        { 0x14, ~0u, 0x2bc4b011 },
        { 0x18, ~0u, 0x2bc781f4 },
        { 0x1c, ~0u, 0x2bd55923 },
        { 0x20, ~0u, 0x2bc4b011 }, /* GP1(50h) acts as GP1(10h) */
        { 0x24, ~0u, 2 },          /* GPU version */
        { 0x28, ~0u, 0x0004b011 }, /* index 3 over the version */
        { 0x2c, ~0u, 0 },          /* index 8 */
        { 0x30, 0x7fffffff, IDLE }, /* five NOPs with parameter bits */
        { 0x34, ~0u, 0x001f001f }, /* the fill after them */
        { 0x38, 2, 0 },
        { 0x3c, 0x7fffffff, REQUESTED },
        { 0x40, 2, 2 },
        { 0x44, 2, 0 },            /* GP0(1Fh) again: no new edge */
        { 0x48, 0x7fffffff, IDLE }, /* GP1(02h) */
        { 0x4c, 0x7fffffff, REQUESTED }, /* GP0(1Fh) by DMA2 */
        { 0x50, 2, 2 },
        { 0x54, ~0u, 1 },          /* DMA2 CHCR after the transfer */
        { 0x58, 0x7fffffff, IDLE }, /* GP1(00h) */
    };
    uint8_t original[FIELDS][STATE_BSS_SIZE];
    load_ps1(&ps1_state);
    uint8_t *ram = ps1_ram();
    for (unsigned replay = 0; replay < 2; ++replay) {
        if (replay)
            reset_ps1();
        uint32_t heartbeat = 0;
        size_t total = 0;
        for (unsigned field = 0; field < FIELDS; ++field) {
            run_ps1_field();
            CHECK(ps1_ram() == ram);
            total += frame.audio_frames;
            expect_ram(ram, STATE_SIGNATURE, ps1_state.signature);
            for (size_t i = 0; i < sizeof log / sizeof *log; ++i) {
                size_t address = PS1_BSS + log[i].offset;
                expect_word("GPU state", address, ram_word(ram, address) & log[i].mask, log[i].value);
            }
            uint32_t beat = ram_word(ram, STATE_BEAT);
            CHECK(beat > heartbeat);
            heartbeat = beat;
            if (replay) {
                for (size_t offset = 0; offset < STATE_BSS_SIZE; offset += 4)
                    expect_word("GPU state reset replay", PS1_BSS + offset, ram_word(ram, PS1_BSS + offset),
                                ram_word(original[field], offset));
            } else {
                memcpy(original[field], ram + PS1_BSS, STATE_BSS_SIZE);
            }
        }
        CHECK(total == (uint64_t)FIELDS * PS1_AUDIO_HZ * PS1_FPS_DEN / PS1_FPS_NUM);
        if (replay)
            printf("PS1 GPU state: GP1(10h) indices and mirror, NOPs, IRQ1 from CPU and DMA2; signature %08" PRIx32
                   ", heartbeat %" PRIu32 ", %zu silent frames/%u fields; exact reset replay\n",
                   ps1_state.signature, heartbeat, total, (unsigned)FIELDS);
    }
    unload_ps1();
    run_idle();
}

static size_t polygon_pair_address(unsigned x, unsigned y)
{
    return POLY_READBACK + ((y - POLY_READ_Y) * POLY_WIDTH + (x - POLY_READ_X)) * 2;
}

static void check_polygon_dma(const uint8_t *ram, bool drawn)
{
    const struct ps1_scene *scene = guest.exe->scene;
    bool textured = scene->uv1_bits != 0, indexed = scene == &indexed_scene;
    uint32_t draw_mask = GPU_DRAW_BITS;
    expect_ram(ram, POLY_GATE, guest.dma_gate);
    expect_dma_bits(ram, POLY_BOOT_GPU, GPU_DIR | draw_mask, 0);
    if (textured) {
        uint32_t mask = GPU_DRAW_BITS | GPU_COMMAND_READY | GPU_WRITE_READY;
        expect_ram(ram, TEX_STAGE, guest.dma_gate + 1);
        /* Mid-packet the FIFO is empty: bit 28 is set and bit 26 clear. */
        expect_dma_bits(ram, TEX_UV0_GPU, mask, GPU_WRITE_READY | 0x6ca);
        expect_dma_bits(ram, TEX_UV1_GPU, mask, GPU_WRITE_READY | scene->uv1_bits);
        expect_dma_bits(ram, TEX_TRI_GPU, mask, GPU_COMMAND_READY | GPU_WRITE_READY | scene->uv1_bits);
    }
    expect_ram(ram, POLY_OTC_CHCR, 2);
    expect_ram(ram, POLY_OT - 4, 0x6f746c6f);
    expect_ram(ram, POLY_OT, 0x00ffffff);
    expect_ram(ram, POLY_OT + 4, drawn ? POLY_SECOND : POLY_OT);
    expect_ram(ram, POLY_OT + 8, drawn ? POLY_FIRST : POLY_OT + 4);
    expect_ram(ram, POLY_OT + 12, POLY_OT + 8);
    expect_ram(ram, POLY_OT + 16, 0x6f746869);
    expect_ram(ram, POLY_FIRST, scene->first_header | (drawn ? POLY_OT + 4 : 0));
    expect_ram(ram, POLY_SECOND, scene->second_header | (drawn ? POLY_OT : 0));
    expect_ram(ram, POLY_READBACK - 4, indexed && drawn ? 0x93746a53 : 0x51a7c0de);
    expect_ram(ram, POLY_READBACK + POLY_READ_BYTES, indexed && drawn ? 0xdeb13579 : 0xc0decafe);
    if (!drawn) {
        for (size_t offset = 0; offset < POLY_READ_BYTES; offset += 4)
            expect_ram(ram, POLY_READBACK + offset, 0xdead0bad);
        return;
    }
    expect_ram(ram, POLY_LINK_MADR, 0x00ffffff);
    expect_ram(ram, POLY_LINK_CHCR, 0x401);
    expect_dma_bits(ram, POLY_DRAW_GPU, GPU_DIR | GPU_DREQ | GPU_WRITE_READY | draw_mask,
                    (1u << 29) | GPU_DREQ | GPU_WRITE_READY | scene->draw_bits);
    expect_dma_bits(ram, POLY_READ_GPU, GPU_DIR | GPU_DREQ | GPU_READ_READY, GPU_DIR | GPU_DREQ | GPU_READ_READY);
    expect_ram(ram, POLY_READ_MADR, POLY_READBACK + POLY_READ_BYTES);
    expect_ram(ram, POLY_READ_BCR, 16);
    expect_ram(ram, POLY_READ_CHCR, 0x200);
    expect_dma_bits(ram, POLY_IDLE_GPU, GPU_DIR | GPU_DREQ | GPU_READ_READY, GPU_DIR);
    if (textured) {
        expect_dma_bits(ram, POLY_READ_GPU, GPU_DRAW_BITS, scene->draw_bits);
        expect_dma_bits(ram, POLY_IDLE_GPU, GPU_DRAW_BITS, scene->draw_bits);
    }
    if (scene == &texture_scene) {
        expect_ram(ram, polygon_pair_address(32, 32), 0x80001462);
        expect_ram(ram, polygon_pair_address(34, 32), 0xa8a41ca3);
        expect_ram(ram, polygon_pair_address(32, 37), 0xb0e424e3);
        expect_ram(ram, polygon_pair_address(44, 32), 0xdcc8a933);
        expect_ram(ram, polygon_pair_address(50, 36), 0xdd27d126);
        expect_ram(ram, polygon_pair_address(44, 39), 0x88c11462);
        expect_ram(ram, polygon_pair_address(34, 43), 0xa903a903);
        expect_ram(ram, polygon_pair_address(38, 43), 0xa903a903);
        expect_ram(ram, polygon_pair_address(42, 43), 0x59845984);
    } else if (scene == &flat_scene) {
        expect_ram(ram, polygon_pair_address(38, 33), 0x03e0001f);
        expect_ram(ram, polygon_pair_address(54, 33), 0x03e0001f);
        expect_ram(ram, polygon_pair_address(64, 32), 0x70847882);
        expect_ram(ram, polygon_pair_address(36, 45), 0x03fffc00);
        expect_ram(ram, polygon_pair_address(66, 45), 0x4dc951c9);
    }
    for (unsigned y = POLY_READ_Y; y < POLY_READ_Y + POLY_HEIGHT; ++y) {
        for (unsigned x = POLY_READ_X; x < POLY_READ_X + POLY_WIDTH; x += 2) {
            uint32_t lo = scene->pixel(x, y), hi = scene->pixel(x + 1, y);
            expect_ram(ram, polygon_pair_address(x, y), lo | (hi << 16));
        }
    }
}

static void check_ps1_scene(const struct ps1_exe *exe)
{
    enum { FIELDS = 8 };
    uint8_t original[FIELDS][POLY_BSS_SIZE];
    uint8_t *checkpoint = NULL;
    bool indexed = exe == &ps1_indexed;
    load_ps1(exe);
    uint8_t *ram = ps1_ram();
    for (unsigned replay = 0; replay < 2; ++replay) {
        if (replay)
            reset_ps1();
        guest.dma_gate = 0;
        uint32_t heartbeat = 0;
        size_t total = 0;
        for (unsigned field = 0; field < FIELDS; ++field) {
            if (field == 1) {
                guest.dma_gate = 1;
                write_ram(ram, POLY_GATE, 1);
            } else if (indexed && field == FIELDS - 2) {
                guest.dma_gate = 2;
                write_ram(ram, POLY_GATE, 2);
            }
            if (field == 2 && indexed) {
                if (replay) restore_ps1_state(checkpoint);
                else checkpoint = save_ps1_state();
            }
            run_ps1_field();
            CHECK(ps1_ram() == ram);
            total += frame.audio_frames;
            check_polygon_dma(ram, field != 0);
            uint32_t beat = ram_word(ram, POLY_BEAT);
            if (indexed && field == FIELDS - 1)
                expect_word("parked heartbeat", POLY_BEAT, beat, heartbeat);
            else
                CHECK(field == 0 ? beat == 0 : beat > heartbeat);
            heartbeat = beat;
            if (replay)
                CHECK(memcmp(original[field], ram + PS1_BSS, POLY_BSS_SIZE) == 0);
            else
                memcpy(original[field], ram + PS1_BSS, POLY_BSS_SIZE);
        }
        CHECK(total == (uint64_t)FIELDS * PS1_AUDIO_HZ * PS1_FPS_DEN / PS1_FPS_NUM);
        if (replay)
            printf("%s; %u RGB555 pairs, signature %08" PRIx32 ", heartbeat %" PRIu32 "%s"
                   ", %zu silent frames/%u fields; exact reset replay\n", exe->scene->description,
                   (unsigned)(POLY_READ_BYTES / 4), ram_word(ram, POLY_SIGNATURE), heartbeat,
                   indexed ? " (parked)" : "", total, (unsigned)FIELDS);
    }
    free(checkpoint);
    unload_ps1();
    run_idle();
}

static void reject_ps1_format(void)
{
    frontend.requested_xrgb = false;
    reject_path(ps1_a.uri, NULL);
    CHECK(frontend.requested_xrgb);
}

static void check_ps1_refusals(void)
{
    static const char *const invalid[] = {
        FIXTURE("phase1a-bad-magic.exe"), FIXTURE("phase1a-short-header.exe"),
        FIXTURE("phase1a-short-payload.exe"), FIXTURE("phase1a-nonsector.exe"),
        FIXTURE("phase1a-entry-range.exe"), FIXTURE("phase1a-entry-gap.exe"), FIXTURE("phase1a-gp-range.exe"),
        FIXTURE("phase1a-text-range.exe"), FIXTURE("phase1a-bss-range.exe"), FIXTURE("phase1a-stack-range.exe"),
    };
    for (size_t i = 0; i < sizeof(invalid) / sizeof(invalid[0]); ++i) {
        reject_path(invalid[i], NULL);
        CHECK(io.opens > 0);
    }
    scenario = "valid EXE bytes without a VFS path";
    uint8_t image[2 * PS1_BLOCK];
    size_t size = read_fixture("phase1a-a.exe", image, sizeof(image));
    CHECK(size == sizeof(image));
    struct retro_game_info buffered = { .data = image, .size = size };
    refuse_game(&buffered, NULL);
    CHECK(io.attempts == 0);
    check_storage(NULL);
    run_idle();
    scenario = "valid EXE bytes cannot override bad VFS magic";
    buffered.path = FIXTURE("phase1a-bad-magic.exe");
    refuse_game(&buffered, NULL);
    check_storage(NULL);
    run_idle();

    vfs.fault = EARLY_EOF;
    reject_path(ps1_a.uri, NULL);
    CHECK(io.early_eofs > 0);
    vfs.fault = CANCEL_ON_READ;
    reject_path(ps1_a.uri, NULL);
    CHECK(io.bytes > 0);
    vfs.fault = NORMAL_IO;
    frontend.cancel_xrgb = true;
    reject_ps1_format();
    frontend.cancel_xrgb = false;
    frontend.allow_xrgb = false;
    reject_ps1_format();
    frontend.allow_xrgb = true;
    frontend.cancel_map = frontend.may_map_ram = true;
    reject_path(ps1_a.uri, NULL);
    CHECK(!frontend.cancel_map && !frontend.may_map_ram);
}

#include "ps1_composition_probe.h"
#include "ps1_display_probe.h"
#include "ps1_projection_probe.h"

static void check_ps1_spu(void)
{
    load_ps1(&ps1_spu);
    uint8_t *ram = ps1_ram();
    for (unsigned replay = 0; replay < 2; ++replay) {
        if (replay)
            reset_ps1();
        run_ps1_field();
        CHECK(ps1_ram() == ram);
        const uint32_t mailbox[] = {
            0x53505534, 0x13575678, 0x200, 0x50, 0, 0, 0x90900000, 8,
            0x208, PS1_BSS + 0x144, 16, 0x6000,
        };
        for (size_t i = 0; i < sizeof(mailbox)/sizeof(mailbox[0]); ++i)
            expect_ram(ram, PS1_BSS + 4*i, mailbox[i]);
        expect_ram(ram, PS1_BSS + 0x100, 0xfeedbeef);
        expect_ram(ram, PS1_BSS + 0x104, 0x45670123);
        expect_ram(ram, PS1_BSS + 0x108, 0xcdef89ab);
        for (unsigned i = 0; i < 14; ++i)
            expect_ram(ram, PS1_BSS + 0x10c + 4*i, 0xa001a000 + i * 0x20002);
        expect_ram(ram, PS1_BSS + 0x144, 0xfeedbeef);
    }
    unload_ps1();
    puts("SPU manual/DMA4 transfers, IRQ3/IRQ9, guards and reset replay verified");
}

/* The lid-open drive: each record holds HSTS after the command, the
 * interrupt type, I_STAT's low byte, the response length and its bytes. */
static void check_ps1_cdrom(void)
{
    load_ps1(&ps1_cdrom);
    uint8_t *ram = ps1_ram();
    static const uint32_t records[][2] = {
        { 0x04040390, 0xc2100197 }, /* Test 20h: the PU-18 controller */
        { 0x01040398, 0x00000010 }, /* Getstat: shell open */
        { 0x02040598, 0x00008011 }, /* GetID: no disc */
        { 0x02040598, 0x00004011 }, /* invalid command */
        { 0x02040590, 0x00002011 }, /* Setloc, one parameter */
        { 0x01040390, 0x00000010 }, /* Setmode */
        { 0x02040590, 0x00008011 }, /* Setloc needs a disc */
        { 0x01040398, 0x00000010 }, /* Getstat, left unacknowledged */
        { 0x00000390, 0x00000000 }, /* Test 20h held back: busy, INT3 kept */
        { 0x04040300, 0xc2100197 }, /* ... delivered after the acknowledgement */
    };
    for (unsigned replay = 0; replay < 2; ++replay) {
        if (replay)
            reset_ps1();
        run_ps1_field();
        CHECK(ps1_ram() == ram);
        expect_ram(ram, PS1_BSS, 0x4344c0de);
        for (size_t i = 0; i < sizeof(records)/sizeof(records[0]); ++i) {
            uint32_t at = PS1_BSS + 0x10 + 16*(uint32_t)i;
            expect_ram(ram, at, records[i][0]);
            expect_ram(ram, at + 4, records[i][1]);
            expect_ram(ram, at + 8, 0);
            expect_ram(ram, at + 12, 0);
        }
    }
    unload_ps1();
    puts("CD controller responses, IRQ2, queued command and reset replay verified");
}

#define PAD(id) (1u << RETRO_DEVICE_ID_JOYPAD_##id)
static void check_ps1_pad(void)
{
    load_ps1(&ps1_pad);
    uint8_t *ram = ps1_ram();
    /* The guest polls port 1 after even VBlanks and port 2 after odd ones,
       each within the frame whose input the core read. */
    static const struct {
        unsigned device;  /* set before the frame; ~0u keeps the last */
        uint16_t buttons;
        uint32_t record[2];
    } script[] = {
        { RETRO_DEVICE_JOYPAD, 0, { 0xff5a41ff, 0x000004ff } },
        { ~0u, PAD(X) | PAD(SELECT), { 0xfe5a41ff, 0x000104ef } },
        /* L3 is reported released by a digital pad. */
        { ~0u, PAD(B) | PAD(START) | PAD(L3) | PAD(UP), { 0xe75a41ff, 0x000004bf } },
        /* Unplugged: the line idles high and nothing pulls /ACK low. */
        { RETRO_DEVICE_NONE, PAD(B), { 0x000000ff, 0x00010000 } },
        { RETRO_DEVICE_NONE, PAD(B), { 0x000000ff, 0x00000000 } },
        { RETRO_DEVICE_JOYPAD, PAD(A) | PAD(R) | PAD(LEFT) | PAD(RIGHT), { 0x5f5a41ff, 0x000104d7 } },
        /* A joypad subclass is still a joypad. */
        { RETRO_DEVICE_SUBCLASS(RETRO_DEVICE_JOYPAD, 1), PAD(Y) | PAD(L2) | PAD(R2) | PAD(DOWN),
          { 0xbf5a41ff, 0x0000047c } },
        { ~0u, 0xffff, { 0x065a41ff, 0x00010400 } },
    };
    enum { POLLS = sizeof(script) / sizeof(script[0]) };
    frontend.pad_script = true;
    for (unsigned replay = 0; replay < 2; ++replay) {
        if (replay)
            reset_ps1();
        unsigned devices[2] = { RETRO_DEVICE_JOYPAD, RETRO_DEVICE_JOYPAD };
        core.retro_set_controller_port_device(0, RETRO_DEVICE_JOYPAD);
        core.retro_set_controller_port_device(1, RETRO_DEVICE_JOYPAD);
        for (unsigned i = 0; i < POLLS; ++i) {
            unsigned port = i & 1;
            if (script[i].device != ~0u) {
                core.retro_set_controller_port_device(port, script[i].device);
                devices[port] = script[i].device;
            }
            frontend.pad_buttons[port] = script[i].buttons;
            frontend.pad_buttons[port ^ 1] = PAD(START);
            unsigned queries[2] = { frontend.pad_queries[0], frontend.pad_queries[1] };
            run_ps1_field();
            /* Sixteen buttons for each plugged port, none for an empty one. */
            for (unsigned q = 0; q < 2; ++q) {
                bool plugged = (devices[q] & RETRO_DEVICE_MASK) == RETRO_DEVICE_JOYPAD;
                CHECK(frontend.pad_queries[q] - queries[q] == (plugged ? 16u : 0u));
            }
            uint32_t at = PS1_BSS + 0x10 + 8 * i;
            expect_ram(ram, at, script[i].record[0]);
            expect_ram(ram, at + 4, script[i].record[1]);
        }
        CHECK(ps1_ram() == ram);
        expect_ram(ram, PS1_BSS, ps1_pad.signature);
    }
    frontend.pad_script = false;
    unload_ps1();
    puts("Digital pads: switch bytes, /ACK and IRQ7, unplugging, subclasses and reset replay verified");
}
#undef PAD

#define PAD(id) (1u << RETRO_DEVICE_ID_JOYPAD_##id)
enum { DS_FIELDS = 16, DUALSHOCK = RETRO_DEVICE_SUBCLASS(RETRO_DEVICE_ANALOG, 1) };
struct ds_record { uint8_t rx[9], acks; };

/* One pass of phase1k-dualshock.exe: the guest sends one nine-byte command
   per field (see ps1_fixtures.py) while this script plugs devices, presses
   buttons and moves sticks. `analog` is the obelisk_ps1_analog value. */
static void run_dualshock(const char *analog)
{
    static const struct {
        unsigned device[2];   /* set before the field; ~0u keeps the last */
        uint16_t buttons;     /* port 1; port 2 holds Start */
        int16_t sticks[4];    /* port 1: right X, right Y, left X, left Y */
    } script[DS_FIELDS] = {
        { { DUALSHOCK, RETRO_DEVICE_JOYPAD }, PAD(B) | PAD(L3), { 0 } },
        { { ~0u, ~0u }, PAD(B), { 0 } },
        { { ~0u, ~0u }, PAD(Y), { 0 } },
        { { ~0u, ~0u }, 0, { 0 } }, { { ~0u, ~0u }, 0, { 0 } }, { { ~0u, ~0u }, 0, { 0 } },
        { { ~0u, ~0u }, 0, { 0 } }, { { ~0u, ~0u }, 0, { 0 } }, { { ~0u, ~0u }, 0, { 0 } },
        { { ~0u, ~0u }, 0, { 0 } },
        { { ~0u, ~0u }, PAD(B) | PAD(L3) | PAD(R3), { -32768, -1, 0, 32767 } },
        { { ~0u, ~0u }, PAD(X) | PAD(SELECT), { 0x1234, -0x4000, 0x4000, -0x7f00 } },
        { { ~0u, DUALSHOCK }, 0, { 0 } },
        { { ~0u, ~0u }, 0, { 0 } },
        /* A digital pad has no motors; plugging a DualShock back in starts
           it at power-on. */
        { { RETRO_DEVICE_JOYPAD, ~0u }, PAD(L3) | PAD(A), { 0 } },
        { { DUALSHOCK, ~0u }, PAD(R3), { 0 } },
    };
    /* With the option at digital; the analog pass differs where noted. */
    static const struct ds_record digital[DS_FIELDS] = {
        { { 0xff, 0x41, 0x5a, 0xff, 0xbf, 0xff, 0xff, 0xff, 0xff }, 4 },  /* L3 not reported */
        { { 0xff, 0x41, 0x5a, 0xf7, 0xff, 0xff, 0xff, 0xff, 0xff }, 4 },  /* port 2 */
        { { 0xff, 0x41, 0x5a, 0xff, 0x7f, 0xff, 0xff, 0xff, 0xff }, 4 },  /* 43h: enter config */
        { { 0xff, 0xf3, 0x5a, 0x01, 0x02, 0x00, 0x02, 0x01, 0x00 }, 8 },  /* 45h: LED off */
        { { 0xff, 0xf3, 0x5a, 0x00, 0x00, 0x01, 0x01, 0x01, 0x14 }, 8 },  /* 46h, 01h */
        { { 0xff, 0xf3, 0x5a, 0x00, 0x00, 0x02, 0x00, 0x01, 0x00 }, 8 },  /* 47h */
        { { 0xff, 0xf3, 0x5a, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00 }, 8 },  /* 4Ch, 01h */
        { { 0xff, 0xf3, 0x5a, 0, 0, 0, 0, 0, 0 }, 8 },                   /* 44h: analog */
        { { 0xff, 0xf3, 0x5a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff }, 8 },  /* 4Dh: old map */
        { { 0xff, 0xf3, 0x5a, 0, 0, 0, 0, 0, 0 }, 8 },                   /* 43h: leave */
        { { 0xff, 0x73, 0x5a, 0xf9, 0xbf, 0x00, 0x7f, 0x80, 0xff }, 8 },  /* analog read */
        { { 0xff, 0x73, 0x5a, 0xfe, 0xef, 0x92, 0x40, 0xc0, 0x01 }, 8 },
        { { 0xff, 0x41, 0x5a, 0xf7, 0xff, 0xff, 0xff, 0xff, 0xff }, 4 },  /* new DualShock */
        { { 0xff, 0x73, 0x5a, 0xff, 0xff, 0x80, 0x80, 0x80, 0x80 }, 8 },
        { { 0xff, 0x41, 0x5a, 0xff, 0xdf, 0xff, 0xff, 0xff, 0xff }, 4 },  /* digital pad */
        { { 0xff, 0x41, 0x5a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff }, 4 },  /* R3 not reported */
    };
    static const struct { unsigned field; struct ds_record record; } analog_start[] = {
        { 0, { { 0xff, 0x73, 0x5a, 0xfd, 0xbf, 0x80, 0x80, 0x80, 0x80 }, 8 } },
        { 2, { { 0xff, 0x73, 0x5a, 0xff, 0x7f, 0x80, 0x80, 0x80, 0x80 }, 8 } },
        { 3, { { 0xff, 0xf3, 0x5a, 0x01, 0x02, 0x01, 0x02, 0x01, 0x00 }, 8 } },  /* LED on */
        { 12, { { 0xff, 0x73, 0x5a, 0xf7, 0xff, 0x00, 0xff, 0x80, 0x7f }, 8 } },
        { 15, { { 0xff, 0x73, 0x5a, 0xfb, 0xff, 0x80, 0x80, 0x80, 0x80 }, 8 } },
    };
    /* Strong is the large motor at 257 per step, weak the small one. */
    static const struct rumble_call rumble[] = {
        { 11, 0, RETRO_RUMBLE_STRONG, 0x80 * 257 }, { 11, 0, RETRO_RUMBLE_WEAK, 0xffff },
        { 13, 0, RETRO_RUMBLE_STRONG, 0xffff }, { 13, 0, RETRO_RUMBLE_WEAK, 0 },
        { 14, 0, RETRO_RUMBLE_STRONG, 0 },
        { 15, 0, RETRO_RUMBLE_WEAK, 0xffff },
        /* Unload stops the motor still running. */
        { DS_FIELDS, 0, RETRO_RUMBLE_WEAK, 0 },
    };
    bool start_analog = analog && strcmp(analog, "analog") == 0;
    frontend.analog = analog;
    frontend.offer_rumble = true;
    frontend.rumbles = 0;
    unsigned requests = frontend.rumble_requests;
    load_ps1(&ps1_dualshock);
    CHECK(frontend.rumble_requests == requests + 1);
    uint8_t *ram = ps1_ram();
    frontend.pad_script = true;
    unsigned devices[2] = { RETRO_DEVICE_JOYPAD, RETRO_DEVICE_JOYPAD };
    const int16_t port2_sticks[4] = { -32768, 32767, 0, -256 };
    memcpy(frontend.pad_sticks[1], port2_sticks, sizeof(port2_sticks));
    for (unsigned field = 0; field < DS_FIELDS; ++field) {
        for (unsigned port = 0; port < 2; ++port) {
            if (script[field].device[port] != ~0u) {
                devices[port] = script[field].device[port];
                core.retro_set_controller_port_device(port, devices[port]);
            }
        }
        frontend.pad_buttons[0] = script[field].buttons;
        frontend.pad_buttons[1] = PAD(START);
        memcpy(frontend.pad_sticks[0], script[field].sticks, sizeof(script[field].sticks));
        unsigned buttons[2] = { frontend.pad_queries[0], frontend.pad_queries[1] };
        unsigned sticks[2] = { frontend.stick_queries[0], frontend.stick_queries[1] };
        frontend.field = field;
        run_ps1_field();
        /* Sixteen buttons for each port, four axes for a DualShock. */
        for (unsigned q = 0; q < 2; ++q) {
            bool dualshock = (devices[q] & RETRO_DEVICE_MASK) == RETRO_DEVICE_ANALOG;
            CHECK(frontend.pad_queries[q] - buttons[q] == 16);
            CHECK(frontend.stick_queries[q] - sticks[q] == (dualshock ? 4u : 0u));
        }
        struct ds_record expected = digital[field];
        for (size_t i = 0; start_analog && i < sizeof(analog_start) / sizeof(analog_start[0]); ++i)
            if (analog_start[i].field == field)
                expected = analog_start[i].record;
        const uint8_t *record = ram + PS1_BSS + 0x10 + 16 * field;
        if (memcmp(record, expected.rx, 9) != 0 || record[9] != expected.acks) {
            fprintf(stderr, "%s: field %u received", scenario, field);
            for (unsigned i = 0; i < 10; ++i)
                fprintf(stderr, " %02x", record[i]);
            fprintf(stderr, "\n");
            exit(EXIT_FAILURE);
        }
        for (unsigned i = 10; i < 16; ++i)
            CHECK(record[i] == 0);
    }
    CHECK(ps1_ram() == ram);
    expect_ram(ram, PS1_BSS, ps1_dualshock.signature);
    frontend.pad_script = false;
    frontend.field = DS_FIELDS;
    unload_ps1();
    enum { CALLS = sizeof(rumble) / sizeof(rumble[0]) };
    CHECK(frontend.rumbles == CALLS);
    for (unsigned i = 0; i < CALLS; ++i) {
        const struct rumble_call *got = &frontend.rumble[i], *want = &rumble[i];
        if (got->field != want->field || got->port != want->port || got->effect != want->effect ||
            got->strength != want->strength) {
            fprintf(stderr, "%s: rumble call %u: field %u port %u effect %u strength %u\n", scenario,
                    i, got->field, got->port, got->effect, got->strength);
            exit(EXIT_FAILURE);
        }
    }
    frontend.offer_rumble = false;
    frontend.analog = NULL;
    core.retro_set_controller_port_device(0, RETRO_DEVICE_JOYPAD);
    core.retro_set_controller_port_device(1, RETRO_DEVICE_JOYPAD);
}

static void check_ps1_dualshock(void)
{
    /* A reload replays the digital pass exactly: each session's
       controllers start at power-on. */
    run_dualshock(NULL);
    run_dualshock("digital");
    run_dualshock("analog");
    /* An invalid value refuses the load, naming the option. */
    frontend.analog = "dual";
    const struct retro_game_info game = { .path = ps1_dualshock.uri };
    begin_io(game.path);
    CHECK(!core.retro_load_game(&game));
    end_io();
    frontend.analog = NULL;
    check_storage(NULL);
    puts("DualShock: config mode, analog sticks, motor map, rumble calls, device switching and reload replay verified");
}
#undef PAD

/* An empty card formatted as psx-spx's Memory Card Data Format describes;
   frames 0-35 as the SCPH-5501 shell formats them. */
static void format_card(uint8_t *card)
{
    memset(card, 0, CARD_SIZE);
    for (unsigned n = 0; n < 64; ++n) {
        uint8_t *frame = card + n * CARD_SECTOR;
        if (n == 0 || n == 63) {
            frame[0] = 'M';
            frame[1] = 'C';
        } else if (n < 16) {
            frame[0] = 0xa0;
            frame[8] = frame[9] = 0xff;
        } else if (n < 36) {
            memset(frame, 0xff, 4);
            frame[8] = frame[9] = 0xff;
        } else {
            memset(frame, 0xff, CARD_SECTOR);
            continue;
        }
        for (unsigned i = 0; i < 0x7f; ++i)
            frame[0x7f] ^= frame[i];
    }
}

static uint8_t card_pattern(uint8_t first, unsigned i)
{
    return (uint8_t)(first + 7 * i);
}

/* Appends what the card sends during a read of `sector`, holding `data`. */
static size_t card_read_reply(uint8_t *out, uint8_t flag, unsigned sector, const uint8_t *data)
{
    uint8_t msb = (uint8_t)(sector >> 8), lsb = (uint8_t)sector, sum = msb ^ lsb;
    const uint8_t head[] = { 0xff, flag, 0x5a, 0x5d, 0x00, msb, 0x5c, 0x5d, msb, lsb };
    memcpy(out, head, sizeof(head));
    for (unsigned i = 0; i < CARD_SECTOR; ++i) {
        out[10 + i] = data[i];
        sum ^= data[i];
    }
    out[138] = sum;
    out[139] = 0x47;
    return 140;
}

/* Appends what the card sends while the guest writes its pattern from
   `first` to `sector`: each byte after the MSB echoes the one before. */
static size_t card_write_reply(uint8_t *out, uint8_t flag, unsigned sector, uint8_t first, uint8_t end)
{
    uint8_t msb = (uint8_t)(sector >> 8), lsb = (uint8_t)sector;
    const uint8_t head[] = { 0xff, flag, 0x5a, 0x5d, 0x00, msb, lsb };
    memcpy(out, head, sizeof(head));
    for (unsigned i = 0; i < CARD_SECTOR; ++i)
        out[7 + i] = card_pattern(first, i);
    out[135] = 0x5c;
    out[136] = 0x5d;
    out[137] = end;
    return 138;
}

/* Runs the card guest to its signature and checks every reply, given the
   FLAG a freshly inserted card reports (08h) or one already written (00h). */
static void run_card_guest(const uint8_t *before, uint8_t flag)
{
    uint8_t *ram = ps1_ram();
    for (unsigned field = 0; ram_word(ram, PS1_BSS) != ps1_card.signature; ++field) {
        CHECK(field < 8);
        run_ps1_field();
    }
    static uint8_t expected[706];
    uint8_t good[CARD_SECTOR];
    for (unsigned i = 0; i < CARD_SECTOR; ++i)
        good[i] = card_pattern(1, i);
    size_t n = 0;
    const uint8_t id[] = { 0xff, flag, 0x5a, 0x5d, 0x5c, 0x5d, 0x04, 0x00, 0x00, 0x80 };
    memcpy(expected, id, sizeof(id));
    n += sizeof(id);
    n += card_read_reply(expected + n, flag, 0, before);
    n += card_write_reply(expected + n, flag, 0x3f, 1, 0x47);
    /* The good write cleared FLAG bit 3. */
    n += card_write_reply(expected + n, 0, 0x40, 0x80, 0x4e);
    n += card_read_reply(expected + n, 0, 0x3ff, before + 0x3ff * CARD_SECTOR);
    n += card_read_reply(expected + n, 0, 0x3f, good);
    CHECK(n == sizeof(expected));
    for (size_t i = 0; i < n; ++i) {
        if (ram[PS1_BSS + 0x10 + i] != expected[i]) {
            fprintf(stderr, "card reply byte %zu: %02x, expected %02x\n", i,
                    ram[PS1_BSS + 0x10 + i], expected[i]);
            CHECK(false);
        }
    }
    /* /ACK after every byte but each command's last. */
    const uint8_t acks[] = { 9, 139, 137, 137, 139, 139 };
    CHECK(memcmp(ram + PS1_BSS + 4, acks, sizeof(acks)) == 0);
}

static void check_ps1_card(void)
{
    static uint8_t image[CARD_SIZE], saved[CARD_SIZE];
    load_ps1(&ps1_card);
    uint8_t *card = core.retro_get_memory_data(RETRO_MEMORY_SAVE_RAM);
    CHECK(card && core.retro_get_memory_size(RETRO_MEMORY_SAVE_RAM) == CARD_SIZE);
    format_card(image);
    CHECK(memcmp(card, image, CARD_SIZE) == 0);
    /* The frontend writes a sector, as loading a save file would. */
    for (unsigned i = 0; i < CARD_SECTOR; ++i)
        card[0x3ff * CARD_SECTOR + i] = image[0x3ff * CARD_SECTOR + i] = (uint8_t)(0xa5 ^ (3 * i));
    memcpy(saved, image, CARD_SIZE);
    run_card_guest(saved, 0x08);
    for (unsigned i = 0; i < CARD_SECTOR; ++i)
        image[0x3f * CARD_SECTOR + i] = card_pattern(1, i);
    CHECK(memcmp(card, image, CARD_SIZE) == 0);
    /* Reset keeps the card, its address and its cleared FLAG. */
    memcpy(saved, image, CARD_SIZE);
    reset_ps1();
    CHECK(core.retro_get_memory_data(RETRO_MEMORY_SAVE_RAM) == card);
    run_card_guest(saved, 0x00);
    CHECK(memcmp(card, image, CARD_SIZE) == 0);
    /* The frontend persists the image over unload and loads it into the
       next session, whose card is freshly inserted. */
    memcpy(saved, card, CARD_SIZE);
    unload_ps1();
    load_ps1(&ps1_card);
    card = core.retro_get_memory_data(RETRO_MEMORY_SAVE_RAM);
    format_card(image);
    CHECK(card && memcmp(card, image, CARD_SIZE) == 0);
    memcpy(card, saved, CARD_SIZE);
    run_card_guest(saved, 0x08);
    CHECK(memcmp(card, saved, CARD_SIZE) == 0);
    unload_ps1();
    puts("Memory card 1: Get ID, reads, writes, bad checksum, FLAG, reset and save-RAM persistence verified");
}

static void check_ps1(void)
{
    if (vfs.mode != VFS_AVAILABLE) {
        reject_path(ps1_a.uri, NULL);
        CHECK(io.bytes == 0);
    } else if (!frontend.allow_xrgb) {
        reject_ps1_format();
    } else if (frontend.batch && frontend.allow_no_game) {
#ifdef OBELISK_VULKAN_PROBE
        if (getenv("OBELISK_PROBE_REJECT_SUBMIT")) {
            // Controlled destruction joins this field's draws to scanout.
            // After a rejected submit a checkpoint must fail without waiting.
            load_ps1(&ps1_a);
            size_t size = core.retro_serialize_size();
            uint8_t *bytes = malloc(size);
            CHECK(bytes && size > PS1_RAM_SIZE);
            probe_vk_reject_next();
            frame = (struct frame){ .active = true, .expected_audio_frames = 1024 };
            core.retro_run();
            frame.active = false;
            CHECK(probe_vk_rejected() && frame.videos == 0);
            CHECK(!core.retro_serialize(bytes, size));
            free(bytes);
            unload_ps1();
        }
#endif
        play_ps1(&ps1_a, 0, true);
        check_ps1_refusals();
        play_ps1(&ps1_b, (113u << 16) | 144u, false);
        play_ps1(&ps1_a, (29u << 16) | 16u, false);
        check_ps1_irq();
        check_ps1_dma();
        check_ps1_spu();
        check_ps1_cdrom();
        check_ps1_pad();
        check_ps1_card();
        check_ps1_dualshock();
        check_ps1_scene(&ps1_polygon);
        check_ps1_scene(&ps1_texture);
        check_ps1_scene(&ps1_indexed);
        check_ps1_composition();
        check_ps1_projection();
        check_ps1_scene(&ps1_sprites);
        check_ps1_scene(&ps1_lines);
        check_ps1_scene(&ps1_copy);
        check_ps1_gpu_state();
        check_ps1_display();
        check_ps1_filters();
        check_ps1_break();
        printf("PS1 EXE signatures %08" PRIx32 "/%08" PRIx32 "; reset replay and BREAK reporting verified\n",
               ps1_a.signature, ps1_b.signature);
    } else {
        play_ps1(&ps1_b, (41u << 16) | 64u, false);
        if (!frontend.batch)
            check_ps1_break();
    }
}

#endif
