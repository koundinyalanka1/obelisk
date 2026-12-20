// Bare-metal EE guest. All drawing goes through GIF DMA, with one REGLIST
// containing RGBAQ, XYZ2, XYZ2 for each sprite. No host drawing or input API.
typedef unsigned char u8;
typedef unsigned short u16;
typedef unsigned int u32;
#define REG32(a) (*(volatile u32 *)(a))
#define REG8(a) (*(volatile u8 *)(a))
#define SPU(r) (*(volatile u16 *)(0x1f900000u + (r)))
enum { WIDTH = 320, HEIGHT = 240 };
enum { START = 8, RIGHT = 32, LEFT = 128, CROSS = 16384 };

static unsigned read_pad(void)
{
    REG32(0x1f808268) = 0x3bc;
    REG32(0x1f808200) = 0x140540;
    REG8(0x1f808260) = 1;
    REG8(0x1f808260) = 0x42;
    for (int i = 0; i < 3; ++i) REG8(0x1f808260) = 0;
    REG32(0x1f808268) = 0x3bd;
    while (REG32(0x1f808268) & 1) {
    }
    (void)REG8(0x1f808264);
    (void)REG8(0x1f808264);
    unsigned ack = REG8(0x1f808264);
    unsigned low = REG8(0x1f808264);
    unsigned high = REG8(0x1f808264);
    return ack == 0x5a ? (~(low | high << 8) & 0xffff) : 0;
}

static u32 packet[24 + 4096 * 6] __attribute__((aligned(16)));
static unsigned used;

static void video_init(void)
{
    REG32(0x12000000) = 1;
    REG32(0x12000070) = (WIDTH / 64) << 9;
    REG32(0x12000084) = (WIDTH - 1) | ((HEIGHT - 1) << 12);
    REG32(0x1000e000) = 1;
    // Packed A+D for FRAME_1, ZBUF_1, SCISSOR_1, PRIM.
    packet[0] = 4;
    packet[1] = 0x10000000;
    packet[2] = 14;
    packet[4] = (WIDTH / 64) << 16;
    packet[6] = 0x4c;
    packet[9] = 1;
    packet[10] = 0x4e;
    packet[12] = (WIDTH - 1) << 16;
    packet[13] = (HEIGHT - 1) << 16;
    packet[14] = 0x40;
    packet[16] = 6;
    packet[18] = 0;
    packet[21] = 0x34000000;
    packet[22] = 0x551;
}

#define RGB(c) ((((c) & 255u) << 16) | ((c) & 0xff00u) | ((c) >> 16))

static void rect(int x, int y, int w, int h, u32 color)
{
    if (x < 0) {
        w += x;
        x = 0;
    }
    if (y < 0) {
        h += y;
        y = 0;
    }
    if (w <= 0 || h <= 0 || x >= WIDTH || y >= HEIGHT || used >= 4096) return;
    u32 *p = packet + 24 + used++ * 6;
    p[0] = 0x80000000 | color;
    p[2] = (x << 4) | (y << 20);
    p[4] = ((x + w) << 4) | ((y + h) << 20);
}

static void present(void)
{
    packet[20] = 0x8000 | used;
    __asm__ volatile("" ::: "memory");
    REG32(0x1000a010) = (u32)packet;
    REG32(0x1000a020) = 6 + (used * 3 + 1) / 2;
    REG32(0x1000a000) = 0x101;
    while (REG32(0x1000a000) & 0x100) {
    }
    used = 0;
    while (!(REG32(0x1000f000) & 4)) {
    }
    REG32(0x1000f000) = 4;
}

// One 28-sample looping ADPCM waveform shared by three voices. Core 0
// synthesizes the notes, Core 1 routes its external input to the speakers.
static void audio_init(void)
{
    const u16 wave[] = {0x0701, 0x4320, 0x7765, 0x4567, 0x0023, 0xbcde, 0x999a, 0xedcb};
    SPU(0x19a) = SPU(0x59a) = 0x8000;
    SPU(0x188) = SPU(0x190) = 7;
    SPU(0x198) = 0xc00;
    SPU(0x598) = 12;
    SPU(0x760) = SPU(0x762) = SPU(0x788) = SPU(0x78a) = 0x3fff;
    SPU(0x790) = SPU(0x792) = 0x7fff;
    SPU(0x1a8) = 8;
    SPU(0x1aa) = 0;
    for (int i = 0; i < 8; ++i) SPU(0x1ac) = wave[i];
    for (int i = 0; i < 3; ++i) {
        SPU(0x1c0 + 12 * i) = 8;
        SPU(0x1c2 + 12 * i) = 0;
        SPU(6 + 16 * i) = 0x020f;
        SPU(8 + 16 * i) = 0x1fc8;
    }
}

static void note(int voice, int pitch, int volume)
{
    SPU(voice * 16) = SPU(voice * 16 + 2) = volume;
    SPU(voice * 16 + 4) = pitch;
    SPU(0x1a0) = 1 << voice;
}
