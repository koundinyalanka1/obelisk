// Afterglow. A short time trial for Obelisk's standalone EE loader.
#include "ee.h"

enum {
    DARK = RGB(0x100d29),
    WHITE = RGB(0xfff8e9),
    CYAN = RGB(0x4bfffe),
    PINK = RGB(0xff3d87),
    GOLD = RGB(0xffcf42),
    BLUE = RGB(0x6977ef)
};
enum { TITLE, DRIVE, PAUSE, CRASH, FINISH };
enum { SECTOR = 15, WAVES = 3 * SECTOR, GAP = 960, HORIZON = 100 };
static int mode, clock, distance, passed, score, best, lives, charge, boost, hit;
static int lane, car_x, steer, sparks, effect, effect_time;
static unsigned previous;

static int min(int x, int y) { return x < y ? x : y; }
static int max(int x, int y) { return x > y ? x : y; }
static int absval(int x) { return x < 0 ? -x : x; }
static int sector(void) { return min(2, passed / SECTOR); }

// Each row has a gold pickup. One or both other lanes can be blocked.
// The first row gives the driver a free pickup and time to see the road.
static int gold_lane(int i)
{
    static const char route[] = "101221020112102"
                                "210122010201121"
                                "020112010220102";
    return route[i] - '1';
}
static int blocked(int i, int pos)
{
    int gold = gold_lane(i);
    if (pos == gold || i == 0) return 0;
    if (i >= 2 * SECTOR || (i >= SECTOR && (i & 1))) return 1;
    return pos == (gold == 0 ? ((i & 2) - 1) : 0);
}

static void sound(int id, int length)
{
    effect = id;
    effect_time = length;
}

static void music(void)
{
    static const u16 bass[] = {262, 197, 221, 175};
    static const u16 arp[] = {525, 786,  1051, 1250, 1177, 786, 700,  786,
                              883, 1051, 1324, 1051, 700,  883, 1051, 1402};
    if (mode == PAUSE) {
        SPU(0x1a4) = 7;
        return;
    }
    int beat = (clock / 8) & 31;
    if (!(clock & 15)) note(0, bass[beat / 8], 3400);
    if ((clock & 15) == 13) SPU(0x1a4) = 1;
    if (!(clock & 7)) note(1, arp[beat / 2] * (beat & 1 ? 2 : 1), beat & 1 ? 950 : 1750);
    if ((clock & 7) == 6) SPU(0x1a4) = 2;
    if (effect_time > 0) {
        int t = --effect_time;
        int pitch = effect == 1   ? (t > 5 ? 1574 : 2102)
                    : effect == 2 ? (100 + t * 16)
                                  : (660 + (30 - t) * 55);
        if (!t)
            SPU(0x1a4) = 4;
        else if (t == 1 || t % 5 == 0)
            note(2, pitch, 4800);
        else
            SPU(0x24) = pitch;
    }
}

static void start(void)
{
    mode = DRIVE;
    distance = -2 * GAP;
    passed = score = boost = hit = sparks = lane = steer = 0;
    car_x = 160;
    charge = 1;
    lives = 3;
    sound(3, 26);
}

static void update(unsigned buttons)
{
    unsigned pressed = buttons & ~previous;
    previous = buttons;
    if (mode != PAUSE) ++clock;
    if (mode == TITLE || mode == FINISH || mode == CRASH) {
        if (pressed & (CROSS | START)) start();
        return;
    }
    if (pressed & START) {
        mode = mode == PAUSE ? DRIVE : PAUSE;
        return;
    }
    if (mode == PAUSE) return;
    if (hit) --hit;
    if (boost) --boost;
    if (sparks) --sparks;
    if ((pressed & CROSS) && charge == 3 && !boost) {
        charge = 0;
        boost = 110;
        sound(3, 31);
    }
    int dir = !!(buttons & RIGHT) - !!(buttons & LEFT);
    if (dir && ((pressed & (LEFT | RIGHT)) || !steer)) {
        lane = max(-1, min(1, lane + dir));
        steer = 15;
    }
    if (!dir)
        steer = 0;
    else if (steer)
        --steer;
    int target = 160 + 94 * lane;
    car_x += min(12, max(-12, target - car_x));
    distance += 16 + 5 * sector() + (boost ? 8 : 0);
    if (distance < passed * GAP) return;
    int pos = car_x < 113 ? -1 : car_x > 207 ? 1 : 0;
    if (pos == gold_lane(passed)) {
        charge = min(3, charge + 1);
        score += 100;
        sparks = 18;
        sound(1, 11);
    } else if (blocked(passed, pos)) {
        if (boost) {
            score += 150;
            sparks = 18;
            sound(1, 11);
        } else if (!hit) {
            --lives;
            hit = 76;
            sound(2, 26);
        }
    }
    score += 25;
    ++passed;
    if (!lives)
        mode = CRASH;
    else if (passed == WAVES) {
        mode = FINISH;
        score += lives * 500;
        sound(3, 31);
    }
    best = max(best, score);
}

// Five-bit rows, seven rows per glyph. Merge adjacent pixels into spans.
static const u8 glyphs[][7] = {
    {14, 17, 19, 21, 25, 17, 14}, {4, 12, 4, 4, 4, 4, 14},      {30, 1, 1, 14, 16, 16, 31},
    {30, 1, 1, 14, 1, 1, 30},     {2, 6, 10, 18, 31, 2, 2},     {31, 16, 16, 30, 1, 1, 30},
    {14, 16, 16, 30, 17, 17, 14}, {31, 1, 2, 4, 8, 8, 8},       {14, 17, 17, 14, 17, 17, 14},
    {14, 17, 17, 15, 1, 1, 14},   {14, 17, 17, 31, 17, 17, 17}, {30, 17, 17, 30, 17, 17, 30},
    {15, 16, 16, 16, 16, 16, 15}, {30, 17, 17, 17, 17, 17, 30}, {31, 16, 16, 30, 16, 16, 31},
    {31, 16, 16, 30, 16, 16, 16}, {15, 16, 16, 19, 17, 17, 15}, {17, 17, 17, 31, 17, 17, 17},
    {14, 4, 4, 4, 4, 4, 14},      {7, 2, 2, 2, 2, 18, 12},      {17, 18, 20, 24, 20, 18, 17},
    {16, 16, 16, 16, 16, 16, 31}, {17, 27, 21, 21, 17, 17, 17}, {17, 25, 25, 21, 19, 19, 17},
    {14, 17, 17, 17, 17, 17, 14}, {30, 17, 17, 30, 16, 16, 16}, {14, 17, 17, 17, 21, 18, 13},
    {30, 17, 17, 30, 20, 18, 17}, {15, 16, 16, 14, 1, 1, 30},   {31, 4, 4, 4, 4, 4, 4},
    {17, 17, 17, 17, 17, 17, 14}, {17, 17, 17, 17, 17, 10, 4},  {17, 17, 17, 21, 21, 21, 10},
    {17, 17, 10, 4, 10, 17, 17},  {17, 17, 10, 4, 4, 4, 4},     {31, 1, 2, 4, 8, 16, 31}};

static void text(int x, int y, const char *s, int scale, u32 ink)
{
    static const u32 chrome[] = {WHITE,         RGB(0xffefc5), GOLD,         RGB(0xff8e60),
                                 RGB(0xfc4d85), RGB(0xff71c2), RGB(0xffd2fc)};
    for (; *s; ++s, x += 6 * scale) {
        if (*s == ' ') continue;
        int glyph = *s >= 'A' ? *s - 'A' + 10 : *s - '0';
        for (int j = 0; j < 7; ++j) {
            int bits = glyphs[glyph][j];
            int dx = scale == 4 ? 6 - j : 0;
            for (int i = 0; i < 5; ++i) {
                if (!(bits & (16 >> i))) continue;
                int start = i;
                while (i < 4 && (bits & (8 >> i))) ++i;
                rect(x + dx + start * scale, y + j * scale, (i - start + 1) * scale, scale,
                     ink ? ink : chrome[j]);
            }
        }
    }
}

static void number(int x, int y, int n, int digits, int s, u32 color)
{
    char buf[7];
    buf[digits] = 0;
    while (digits) {
        buf[--digits] = '0' + n % 10;
        n /= 10;
    }
    text(x, y, buf, s, color);
}

static u32 blend(u32 a, u32 b, int t)
{
    u32 mask = 0xff00ff;
    return ((((a & mask) * (256 - t) + (b & mask) * t) >> 8) & mask) |
           ((((a & 0xff00) * (256 - t) + (b & 0xff00) * t) >> 8) & 0xff00);
}

static void skyline(void)
{
    static const u32 top[] = {RGB(0x150e42), RGB(0x0d1940), RGB(0x230e45)};
    static const u32 mid[] = {RGB(0x843b9d), RGB(0x225ea0), RGB(0xb82b70)};
    static const u32 dusk[] = {RGB(0xff886b), RGB(0x47e5da), RGB(0xffb550)};
    int zone = sector();
    for (int y = 0; y < HORIZON; y += 2)
        rect(0, y, WIDTH, 2,
             y < 60 ? blend(top[zone], mid[zone], y * 4) : blend(mid[zone], dusk[zone], (y - 60) * 6));
    for (int i = 1; i < 46; ++i) {
        int x = i * 73 % 319, y = i * i * 5 % 56;
        int glow = !((clock / 12 + i) & 7);
        rect(x, y, 1 + glow, 1, glow ? WHITE : RGB(0xad9bdb));
    }
    // Striped setting sun.
    int radius = 0;
    for (int y = -36; y < 30; ++y) {
        while ((radius + 1) * (radius + 1) + y * y <= 36 * 36) ++radius;
        while (radius * radius + y * y > 36 * 36) --radius;
        if (y > -5 && (y + 5) % 6 <= (y + 5) / 12) continue;
        rect(160 - radius, 73 + y, 2 * radius + 1, 1, blend(RGB(0xfff49c), PINK, (y + 36) * 4));
    }
    // Silhouettes on the two banks, with a band of light on the sunward face.
    for (int side = 0; side < 2; ++side) {
        for (int i = 0; i < 14; ++i) {
            int n = (i * 37 + side * 23 + zone * 7) % 19;
            int w = 8 + (n & 3), x = side ? WIDTH - 10 * i - w : 10 * i;
            int h = 8 + (14 - i) * (8 + n) / 6;
            int y = HORIZON - h;
            rect(x, y, w, h, n & 1 ? RGB(0x26194b) : RGB(0x302257));
            rect(x + (side ? 0 : w - 1), y, 1, h, RGB(0xc4619d));
            if (n & 4) {
                rect(x + 2, y - 3, w - 4, 3, DARK);
                rect(x + 4, y - 9, 1, 6, DARK);
                rect(x + 4, y - 9, 1, 1, PINK);
            }
            for (int j = 3; j < h - 2; j += 5)
                rect(x + 2, y + j, (n + j) % 4 + 1, 1, (n + j) & 2 ? BLUE : RGB(0xe98caa));
        }
    }
    rect(0, 98, WIDTH, 2, RGB(0xff91a5));
}

static void highway(void)
{
    int phase = (mode == TITLE ? clock * 23 : distance + 2 * GAP);
    rect(0, HORIZON, WIDTH, 140, RGB(0x271045));
    // Perspective grid and passing roadside lights.
    for (int i = -8; i <= 8; ++i) {
        for (int y = 0; y < 140; y += 3) {
            int x = 160 + i * (12 + y * 4 / 3);
            if (x < -15 || x > 335) break;
            rect(x, HORIZON + y, 3, 3, RGB(0x612369));
        }
    }
    for (int i = 0; i < 10; ++i) {
        int z = (i * 448 + phase) % 4480;
        int y = (z * z) >> 17;
        rect(0, HORIZON + y, WIDTH, 1 + y / 80, RGB(0xa43287));
    }
    for (int y = 0; y < 140; ++y) {
        int w = 12 + y * 4 / 3;
        u32 c = blend(RGB(0x582f70), RGB(0x100e2a), min(256, y * 3));
        rect(160 - w, HORIZON + y, 2 * w, 1, c);
        int rail = 2 + y / 24;
        for (int side = -1; side <= 1; side += 2) {
            int edge = 160 + side * w;
            rect(edge - rail, HORIZON + y, 2 * rail, 1, RGB(0xcc216e));
            rect(edge - rail / 2, HORIZON + y, rail, 1, PINK);
            rect(edge - 1, HORIZON + y, 2, 1, RGB(0xffcfdd));
        }
    }
    for (int i = 0; i < 8; ++i) {
        int z = (i * 576 + phase) % 4608;
        int y = (z * z) >> 17, w = 12 + y * 4 / 3;
        int length = 2 + y / 6;
        for (int side = -1; side <= 1; side += 2) {
            int x = 160 + side * (w + 6 + y / 6), h = 4 + y / 3;
            rect(x - 2, HORIZON + y - h, 5, h, DARK);
            rect(x - 1, HORIZON + y - h, 3, h * 2 / 3, CYAN);
            for (int j = 0; j < length; ++j) {
                int dx = (w + j * 4 / 3) / 3;
                rect(160 + side * dx, HORIZON + y + j, 1 + y / 32, 1, RGB(0x9287dc));
            }
        }
    }
}

static void diamond(int x, int y, int size)
{
    rect(x - size, y + size, 2 * size, 2, DARK);
    for (int j = -size; j <= size; ++j) {
        int w = size - absval(j);
        rect(x - w - 1, y + j, 2 * w + 3, 1, RGB(0xff7235));
        rect(x - w, y + j, w, 1, j < 0 ? WHITE : GOLD);
        rect(x, y + j, w + 1, 1, j < 0 ? GOLD : RGB(0xff9c26));
    }
    rect(x - 1, y - size / 2, 2, size, WHITE);
}

static void barrier(int x, int y, int w)
{
    int h = max(4, w / 3);
    rect(x - w - 1, y - h - 1, 2 * w + 2, h + 3, DARK);
    rect(x - w, y - h, 2 * w, h, RGB(0xf72458));
    rect(x - w, y - h, 2 * w, 1, RGB(0xffab9c));
    for (int i = -w + 1; i + h < w; i += h)
        for (int j = 1; j < h; ++j) rect(x + i + (h - j) / 2, y - h + j, h / 2, 1, WHITE);
    rect(x - w + 1, y - h - 3, w / 5, 3, PINK);
    rect(x + w - w / 5 - 1, y - h - 3, w / 5, 3, PINK);
}

static void traffic(void)
{
    for (int i = min(WAVES - 1, passed + 3); i >= passed; --i) {
        int z = 3600 + distance - i * GAP;
        if (z < 500) continue;
        int y = z * z >> 17;
        int width = 12 + 4 * y / 3;
        for (int pos = -1; pos <= 1; ++pos) {
            int x = 160 + pos * width * 2 / 3;
            if (blocked(i, pos))
                barrier(x, HORIZON + y, width / 4);
            else if (pos == gold_lane(i))
                diamond(x, HORIZON + y - 3 - y / 7, 2 + y / 10);
        }
    }
}

// Rear view, mirrored around the center line. All coordinates in pixels.
static void car(int x, int y)
{
    int turn = mode == TITLE ? 0 : (160 + lane * 94 - x) / 16;
    u32 body = hit && (hit & 4) ? PINK : CYAN;
    u32 trim = RGB(0x1595b5);
    u32 glass = RGB(0x373569);
    rect(x - 34, y - 3, 68, 6, DARK);
    rect(x - 24, y + 2, 48, 1, boost ? CYAN : PINK);
    for (int k = 0; k < 10; ++k) {
        int half = 15 + k;
        rect(x + turn - half, y - 30 + k, 2 * half, 1, body);
        if (k > 1) rect(x + turn - half + 4, y - 30 + k, 2 * half - 8, 1, k < 5 ? glass : DARK);
    }
    rect(x + turn - 14, y - 30, 28, 1, WHITE);
    rect(x - 24, y - 20, 48, 19, DARK);
    rect(x - 24, y - 20, 48, 4, trim);
    rect(x - 28, y - 15, 56, 9, RGB(0x302454));
    rect(x - 30, y - 9, 60, 3, body);
    for (int side = -1; side <= 1; side += 2) {
        int wheel = x + side * 26;
        rect(wheel - 5, y - 13, 10, 14, DARK);
        rect(wheel - 6, y - 19, 12, 9, body);
        rect(wheel - 4, y - 22, 8, 5, body);
        rect(wheel - 3, y - 22, 6, 1, WHITE);
        rect(wheel - 5, y - 9, 10, 3, trim);
        int lamp = x + side * 20;
        rect(lamp - 10, y - 16, 20, 7, DARK);
        rect(lamp - 9, y - 15, 18, 5, PINK);
        rect(lamp - 8, y - 14, 16, 2, RGB(0xffdab2));
        rect(lamp - 1, y - 15, 2, 5, RGB(0xae1256));
        rect(lamp - 4, y - 5, 8, 3, BLUE);
        rect(lamp - 3, y - 5, 6, 2, DARK);
        int flame = (boost ? 11 : 2) + (clock * 3 & 3);
        rect(lamp - 2, y - 3, 4, flame, boost ? CYAN : PINK);
        rect(lamp - 1, y - 3, 2, flame * 2 / 3, WHITE);
    }
    rect(x - 32, y - 20, 64, 2, WHITE);
    rect(x - 27, y - 18, 54, 1, DARK);
    rect(x - 6, y - 14, 12, 5, GOLD);
    rect(x - 4, y - 12, 8, 1, DARK);
    if (boost) {
        for (int i = 0; i < 16; ++i) {
            int d = (i * 21 + clock * 4) % 64;
            rect(x + (i & 1 ? -1 : 1) * (34 + d / 3), y - 48 + d, 1, 8, i & 2 ? CYAN : WHITE);
        }
    }
    if (sparks || hit > 60) {
        int t = sparks ? 18 - sparks : 76 - hit;
        for (int i = -6; i <= 6; ++i)
            rect(x + i * t / 2, y - 20 - t * (i * i % 5) + t * t / 12, 2, 3, sparks ? GOLD : PINK);
    }
}

static void hud(void)
{
    text(10, 8, "SCORE", 1, CYAN);
    number(9, 18, score, 5, 2, WHITE);
    text(136, 9, "SECTOR", 1, WHITE);
    number(179, 9, sector() + 1, 1, 1, GOLD);
    for (int i = 0; i < SECTOR; ++i)
        rect(123 + i * 5, 21, 4, 3, i < passed - sector() * SECTOR ? GOLD : BLUE);
    text(281, 8, "LIVES", 1, CYAN);
    for (int i = 0; i < 3; ++i) {
        int x = 271 + i * 14;
        u32 c = i < lives ? PINK : RGB(0x4e4077);
        rect(x + 1, 19, 4, 2, c);
        rect(x + 6, 19, 4, 2, c);
        for (int j = 0; j < 6; ++j) rect(x + j, 21 + j, 11 - 2 * j, 1, c);
    }
    rect(0, 217, WIDTH, 23, DARK);
    rect(0, 217, WIDTH, 1, boost ? CYAN : BLUE);
    text(10, 226, "BOOST", 1, WHITE);
    for (int i = 0; i < 3; ++i) rect(47 + i * 19, 225, 16, 8, i < charge ? GOLD : RGB(0x473975));
    if (boost) {
        rect(47, 225, boost / 2, 8, CYAN);
        text(116, 226, "SHIELD ACTIVE", 1, CYAN);
    } else if (charge == 3)
        text(116, 226, "CROSS TO BOOST", 1, GOLD);
    else if (hit > 46)
        text(116, 226, "IMPACT", 1, PINK);
    else
        text(116, 226, "COLLECT GOLD", 1, CYAN);
    text(237, 226, "BEST", 1, BLUE);
    number(279, 226, best, 5, 1, WHITE);
}

static void draw(void)
{
    skyline();
    highway();
    if (mode == TITLE) {
        text(54, 27, "AFTERGLOW", 4, DARK);
        text(51, 24, "AFTERGLOW", 4, 0);
        text(121, 10, "O B E L I S K", 1, CYAN);
        car(160, 182);
        rect(94, 191, 132, 22, CYAN);
        rect(95, 192, 130, 20, DARK);
        text(128, 198, "PRESS START", 1, WHITE);
        if (clock & 32) {
            rect(106, 200, 6, 3, GOLD);
            rect(208, 200, 6, 3, GOLD);
        }
        rect(0, 220, WIDTH, 20, DARK);
        diamond(19, 229, 5);
        text(32, 226, "COLLECT GOLD", 1, GOLD);
        barrier(168, 232, 12);
        text(190, 226, "AVOID BARRIERS", 1, WHITE);
        return;
    }
    traffic();
    car(car_x, 204);
    hud();
    if (mode == DRIVE) return;
    rect(63, 82, 194, 66, CYAN);
    rect(64, 83, 192, 64, DARK);
    if (mode == PAUSE) {
        text(126, 96, "PAUSED", 2, WHITE);
        text(116, 125, "START TO RESUME", 1, CYAN);
    } else {
        if (mode == FINISH)
            text(95, 93, "FINISH LINE", 2, GOLD);
        else
            text(107, 93, "GAME OVER", 2, PINK);
        text(123, 114, "SCORE", 1, BLUE);
        number(167, 114, score, 5, 1, WHITE);
        text(107, 131, "START TO TRY AGAIN", 1, CYAN);
    }
}

void _start(void)
{
    video_init();
    audio_init();
    for (;;) {
        update(read_pad());
        music();
        draw();
        present();
    }
}
