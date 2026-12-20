// EE half of the example reset ROM. The companion fixture has a single
// root directory, a one-line BOOT2 directive and one flat ELF segment.
typedef unsigned char u8;
typedef unsigned int u32;
enum { BLOCK = 2048, FIRST = 16, LIMIT = 40 };
static const u8 *const staged = (const u8 *)0x01800000;

static u32 word(const u8 *p) { return p[0] | p[1] << 8 | p[2] << 16 | (u32)p[3] << 24; }

static int equal(const u8 *p, const char *name, unsigned n)
{
    while (n--)
        if (*p++ != *name++) return 0;
    return 1;
}

static const u8 *extent(const u8 *entry, u32 *size)
{
    u32 sector = word(entry + 2);
    *size = word(entry + 10);
    if (sector < FIRST || sector >= LIMIT || *size > (LIMIT - sector) * BLOCK) return 0;
    return staged + (sector - FIRST) * BLOCK;
}

static const u8 *find(const u8 *root, const char *name, unsigned n, u32 *size)
{
    for (unsigned i = 0; i < BLOCK && root[i]; i += root[i]) {
        const u8 *p = root + i;
        if (*p < 33 || *p > BLOCK - i || p[32] > *p - 33) return 0;
        if (p[32] == n && equal(p + 33, name, n)) return extent(p, size);
    }
    return 0;
}

u32 load_disc(void)
{
    u32 len;
    if (!equal(staged + 1, "CD001", 5)) return 0;
    const u8 *root = extent(staged + 156, &len);
    if (!root || len != BLOCK) return 0;
    const u8 *config = find(root, "SYSTEM.CNF;1", 12, &len);
    const char prefix[] = "BOOT2 = cdrom0:\\";
    unsigned start = sizeof(prefix) - 1;
    if (!config || len <= start || !equal(config, prefix, start)) return 0;
    unsigned i = start;
    while (i < len && config[i] > ' ') ++i;
    const u8 *file = find(root, (const char *)config + start, i - start, &len);
    if (!file || len < 84 || word(file) != 0x464c457f || word(file + 28) != 52) return 0;
    const u8 *ph = file + 52;
    u32 entry = word(file + 24), offset = word(ph + 4), base = word(ph + 8);
    u32 size = word(ph + 16), memory = word(ph + 20);
    if (word(ph) != 1 || offset > len || size > len - offset || size > memory || base < 0x100000 ||
        base >= (u32)staged || memory > (u32)staged - base || entry < base || entry - base >= size ||
        (entry & 3))
        return 0;
    u8 *dst = (u8 *)base;
    for (i = 0; i < size; ++i) dst[i] = file[offset + i];
    for (; i < memory; ++i) dst[i] = 0;
    return entry;
}
