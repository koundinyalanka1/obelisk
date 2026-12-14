// Each ordinal is one covered texel in guest command and scanline order.
// The batch builder excludes writes that would change a later source and
// excludes equal cache tags that would refer to different physical addresses.
// A slot therefore reads its incoming cached word up to its first miss,
// then reads VRAM for the rest of the batch. Its last sample supplies the
// outgoing four-word cache line.
const uint FIRST_MISS = MASKS, LAST_SAMPLE = FIRST_MISS + 256u;

const uint CACHE_WORDS = LAST_SAMPLE + 256u;

uint header(uint cmd) { return 4096u + 16u * cmd; }
#ifdef TIMING_BIN
// Lane zero snapshots both selectors before the group updates the palette.
shared uint tileState[258];
void palettes(uint id) {
    if (id == 0u) {
        tileState[256] = CACHE.prefix;
        tileState[257] = CACHE.tail;
    }
    barrier();
    uint prefix = tileState[256], tail = tileState[257];
    uint colors[8];
    for (uint k = 0u; k < 8u; ++k)
        colors[k] = CACHE.palette[id + k * 32u];
    uint saved = 0u, savedSize = 0u;
    for (uint link = draw.mode; link != 0u;) {
        uint cmd = link - 1u;
        link = prepared.info[header(cmd) + 9u];
        uint at = header(cmd), flags = prepared.info[at + 5u];
        if ((flags & 0x80000000u) != 0u) {
            prefix = 0xffffffffu;
            tail = prefix;
        }
        uint depth = (prepared.info[at + 1u] >> 7) & 3u;
        if ((flags & 1u) == 0u || depth >= 2u)
            continue;
        uint clut = prepared.info[at + 4u], size = depth == 0u ? 16u : 256u;
        uint n = depth == 1u && tail != clut ? 256u : (prefix != clut ? 16u : 0u);
        uint base = ((clut >> 6) & 511u) * 1024u + (clut & 63u) * 16u;
        for (uint i = id; i < n; i += 32u)
            colors[i / 32u] = loadPixel(lane(base, i));
        prefix = clut;
        if (n == 256u)
            tail = clut;
        if (n != 0u || savedSize < size) {
            saved = PALETTES + cmd * 256u;
            savedSize = size;
            for (uint i = id; i < size; i += 32u)
                scratch.data[saved + i] = colors[i / 32u];
        }
        if (id == 0u) {
            scratch.data[PALETTE_OFFSETS + cmd] = saved;
        }
    }
    if (id == 0u) {
        CACHE.prefix = prefix;
        CACHE.tail = tail;
    }
    for (uint k = 0u; k < 8u; ++k)
        CACHE.palette[id + k * 32u] = colors[k];
}

void main() {
    uint id = gl_GlobalInvocationID.x;
    if (id >= 256u) {
        palettes(gl_LocalInvocationID.x);
        return;
    }
    scratch.data[FIRST_MISS + id] = 0xffffffffu;
    scratch.data[LAST_SAMPLE + id] = 0u;
}

#elif defined(TIMING_PREFIX)
// Each workgroup owns 32 consecutive ordinals. Adjacent invocations that
// share a line can publish their boundary ordinals for the same min/max.
const uint NO_SAMPLE = 512u;
shared uint lineKeys[32];
uint prepareTexel(uint ord, out uvec2 snapshot) {
    if (ord >= draw.window)
        return NO_SAMPLE;
    uint group = gl_WorkGroupID.x, anchors = header(draw.clut);
    // Each group starts on the row containing its first ordinal. Tiny spans
    // can cross several rows within one workgroup.
    uint row = prepared.info[anchors + group];
    uint upper = (group + 1u) * 32u < draw.window ? prepared.info[anchors + group + 1u] + 1u : draw.count;
    if (ord >= (prepared.info[row] & (TEXEL_LIMIT - 1u)) + draw.rows[row].width) {
        while (row + 1u < upper) {
            uint m = row + (upper - row) / 2u;
            if ((prepared.info[m] & (TEXEL_LIMIT - 1u)) <= ord)
                row = m;
            else
                upper = m;
        }
    }
    uint meta = prepared.info[row], cmd = meta >> ORDINAL_BITS, at = header(cmd);
    uint flags = prepared.info[at + 5u], mode = prepared.info[at + 1u], win = prepared.info[at + 3u];
    if ((flags & 1u) == 0u)
        return NO_SAMPLE;
    uint depth = min((mode >> 7) & 3u, 2u), epoch = prepared.info[at + 2u] >> 16;
    uint mx = (win & 31u) << 3, my = ((win >> 5) & 31u) << 3;
    {
        uint i = ord - (meta & (TEXEL_LIMIT - 1u));
        uint u = (uint(draw.rows[row].base[3]) + i * uint(draw.rows[row].step[3])) >> 12;
        uint v = (uint(draw.rows[row].base[4]) + i * uint(draw.rows[row].step[4])) >> 12;
        if ((flags & 16u) != 0u && (mode & 4096u) == 0u && (((flags >> 5) ^ i) & 1u) != 0u &&
            (u & (15u >> depth)) == 0u)
            --u;
        u = ((u & ~mx) | ((win >> 7) & mx)) & 255u;
        v = ((v & ~my) | ((win >> 12) & my)) & 255u;
        uint x = (((mode & 15u) * 64u) + (u >> (2u - depth))) & 1023u, y = ((mode & 16u) * 16u + v) & 511u;
        uint line = depth == 0u ? ((y & 63u) * 4u + ((x & 15u) >> 2)) : ((y & 31u) * 8u + ((x & 31u) >> 2));
        // Resolve addressing once. The low byte identifies the line for
        // shading. Its high bits hold the outgoing tag, or all ones if
        // a later command invalidates this sample before the batch ends.
        uint tag = depth == 0u ? ((y >> 6) * 64u + (x >> 4)) : ((y >> 5) * 32u + (x >> 5));
        scratch.data[INPUTS + ord] = line | (epoch == draw.color ? tag << 8 : 0xffffff00u);
        // Capture the live and incoming cache words before the shade pass writes VRAM.
        uint pos = y * 1024u + x, pair = (pos & ~3u) >> 1;
        uint lo = words[pair], hi = words[pair + 1u];
        snapshot = uvec2(lo, hi);
        uint word = (((pos & 2u) == 0u ? lo : hi) >> ((pos & 1u) * 16u)) & 65535u;
        // The incoming cache stays read-only until the shade dispatch.
        uint prior = CACHE.texels[4u * line + (x & 3u)];
        if (depth != 2u) {
            uint shift = (depth == 0u ? (u & 3u) * 4u : (u & 1u) * 8u);
            uint mask = depth == 0u ? 15u : 255u,
                 palette = scratch.data[PALETTE_OFFSETS + prepared.info[at + 8u]];
            word = scratch.data[palette + ((word >> shift) & mask)];
            prior = scratch.data[palette + ((prior >> shift) & mask)];
        }
        scratch.data[COLORS + ord] = word | (prior << 16u);
        bool miss = epoch != 0u || tag != CACHE.tags[line];
        return line | (miss ? 256u : 0u);
    }
}

void main() {
    uint laneId = gl_LocalInvocationID.x;
    uint ord = gl_GlobalInvocationID.x;
    uvec2 snapshot;
    uint key = prepareTexel(ord, snapshot);
    lineKeys[laneId] = key;
    barrier();
    if (key == NO_SAMPLE)
        return;
    uint line = key & 255u;
    if ((key & 256u) != 0u && (laneId == 0u || lineKeys[(laneId + 31u) & 31u] != key))
        atomicMin(scratch.data[FIRST_MISS + line], ord);
    // Ignore the miss bit when deciding which sample ends a run. A missing
    // neighbor must terminate line zero as well.
    if (laneId == 31u || (lineKeys[(laneId + 1u) & 31u] & ~256u) != line) {
        // Only a run's last lane can win LAST_SAMPLE. Capture its four
        // source pixels before any shade invocation can overwrite VRAM.
        scratch.data[CACHE_WORDS + 2u * ord] = snapshot.x;
        scratch.data[CACHE_WORDS + 2u * ord + 1u] = snapshot.y;
        atomicMax(scratch.data[LAST_SAMPLE + line], ord + 1u);
    }
}

#elif defined(TIMING_SHADE)
void finalCache(uint line) {
    uint last = scratch.data[LAST_SAMPLE + line];
    if (last == 0u) {
        if (draw.color != 0u)
            CACHE.tags[line] = 0xffffffffu;
        return;
    }
    uint ord = last - 1u, entry = scratch.data[INPUTS + ord];
    if (ord >= scratch.data[FIRST_MISS + line]) {
        uint lo = scratch.data[CACHE_WORDS + 2u * ord], hi = scratch.data[CACHE_WORDS + 2u * ord + 1u];
        CACHE.texels[4u * line] = lo & 65535u;
        CACHE.texels[4u * line + 1u] = lo >> 16u;
        CACHE.texels[4u * line + 2u] = hi & 65535u;
        CACHE.texels[4u * line + 3u] = hi >> 16u;
    }
    CACHE.tags[line] = entry >= 0xffffff00u ? 0xffffffffu : (entry >> 8);
}
uint resolved(uint ord) {
    uint line = scratch.data[INPUTS + ord] & 255u;
    uint pair = scratch.data[COLORS + ord];
    return (ord < scratch.data[FIRST_MISS + line] ? pair >> 16u : pair) & 65535u;
}
void main() {
    // Each row stays in one lane group for its entire linked list.
    // Short spans can share the invocation group without sharing a word.
    const uint ROWS_PER_GROUP = 4u;
    const uint LANES = 32u / ROWS_PER_GROUP;
    uint groups = (draw.mask + ROWS_PER_GROUP - 1u) / ROWS_PER_GROUP;
    if (gl_WorkGroupID.x >= groups) {
        finalCache((gl_WorkGroupID.x - groups) * 32u + gl_LocalInvocationID.x);
        return;
    }
    uint row = gl_WorkGroupID.x * ROWS_PER_GROUP + gl_LocalInvocationID.x / LANES;
    if (row >= draw.mask)
        return;
    uint link = draw.heads[row];
    while (link != 0u) {
        uint r = link - 1u, meta = prepared.info[r], at = header(meta >> ORDINAL_BITS);
        Style style = Style(prepared.info[at + 1u], prepared.info[at + 2u], prepared.info[at + 3u],
                            prepared.info[at + 5u]);
        bool textured = (style.flags & 1u) != 0u;
        uint start = draw.rows[r].address, end = start + draw.rows[r].width;
        uint first = start >> 1;
        uint word = first + ((gl_LocalInvocationID.x - first) & (LANES - 1u));
        uint depth = min((style.mode >> 7u) & 3u, 2u);
        for (; word < (end + 1u) / 2u; word += LANES) {
            uint x = word * 2u;
            uint lo, hi;
            bool blendLo, blendHi;
            bool writeLo = x >= start && shadeSource(r, x - start, x, depth, textured, style, 0u, lo, blendLo);
            bool writeHi = x + 1u < end && shadeSource(r, x + 1u - start, x + 1u, depth, textured, style, 0u, hi, blendHi);
            // This invocation owns both halves. Opaque covered pairs can replace
            // the word directly when the guest has disabled destination mask tests.
            if (writeLo && writeHi && (style.mask & 2u) == 0u && !blendLo && !blendHi) {
                uint setMask = (style.mask & 1u) * 0x80008000u;
                words[word] = lo | (hi << 16u) | setMask;
            } else if (writeLo || writeHi) {
                // Both mask tests and blends see their own original half.
                uint dst = words[word], a = dst & 65535u, b = dst >> 16u;
                if (writeLo) a = composeColor(a, lo, blendLo, style);
                if (writeHi) b = composeColor(b, hi, blendHi, style);
                words[word] = a | (b << 16u);
            }
        }
        link = draw.rows[r].transparent;
    }
}
#endif
