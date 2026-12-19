// Each ordinal is one covered texel in guest command and scanline order.
// The batch builder excludes writes that would change a later source and
// excludes equal cache tags that would refer to different physical addresses.
// A slot therefore reads its incoming cached word up to its first miss,
// then reads VRAM for the rest of the batch. Its last sample supplies the
// outgoing four-word cache line.
const uint FIRST_MISS = MASKS, LAST_SAMPLE = FIRST_MISS + 256u;

#ifndef TIMING_BIN
// LAST_SAMPLE stores one-based ordinal in the upper half. Keep the
// physical tag even on invalidation, since save states include stale data.
const uint TAG_MASK = 511u, INDEXED4 = 512u, SNAPSHOT = 1024u;
// Word twelve of a geometry command supplies all four tag flags.
const uint INVALID = 2048u, REFILL = 4096u;
#endif
const uint CACHE_WORDS = LAST_SAMPLE + 256u;

uint header(uint cmd) { return 4096u + 16u * cmd; }
#ifndef TIMING_BIN
// Matches row_command in raster/ordered.rs. The five high bits carry
// shade state and must never become part of the command address.
uint rowHeader(uint meta) { return header((meta >> ORDINAL_BITS) & 2047u); }
#endif
// The prefix pass prepares textured colors in parallel. Untextured
// spans interpolate during the ordered pass. Only blending and mask
// checks depend on prior writes to the destination.
const uint COVERED = 1u << 16u;
uvec3 interpolate(uint r, uint i, out uvec3 stepRGB) {
    // Preserve wrapping fixed-point interpolation, then shift as signed.
    uvec3 base = uvec3(draw.rows[r].base[0], draw.rows[r].base[1], draw.rows[r].base[2]);
    stepRGB = uvec3(draw.rows[r].step[0], draw.rows[r].step[1], draw.rows[r].step[2]);
    return base + i * stepRGB;
}
int ditherBias(uint at, uint flags) {
    // The 4x4 PS1 matrix, biased by four, has the bit pattern
    // (x0 xor y0, y0, x1 xor y1). No per-lane table lookup.
    uint y = at >> 10u, xy = at ^ y;
    uint value = ((xy & 1u) << 2u) | ((y & 1u) << 1u) | ((xy >> 1u) & 1u);
    return (flags & 8u) == 0u ? 0 : int(value) - 4;
}
uint packColor(ivec3 rgb5) {
    uvec3 channels = uvec3(clamp(rgb5, 0, 31));
    return channels.r | (channels.g << 5) | (channels.b << 10);
}
uint quantize(ivec3 rgb, uint at, uint flags) {
    return packColor((rgb + ditherBias(at, flags)) >> 3);
}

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
    uint colors[4];
    for (uint k = 0u; k < 4u; ++k) {
        uint i = 2u * (id + k * 32u);
        colors[k] = CACHE.palette[i] | (CACHE.palette[i+1u] << 16u);
    }
    for (uint link = draw.mode; link != 0u;) {
        uint cmd = link - 1u;
        link = INFO(header(cmd) + 9u);
        uint at = header(cmd), flags = INFO(at + 5u);
        if ((flags & 0x80000000u) != 0u) {
            prefix = 0xffffffffu;
            tail = prefix;
        }
        uint depth = (INFO(at + 1u) >> 7) & 3u;
        if ((flags & 1u) == 0u || depth >= 2u)
            continue;
        uint clut = INFO(at + 4u), size = depth == 0u ? 16u : 256u;
        uint n = depth == 1u && tail != clut ? 256u : (prefix != clut ? 16u : 0u);
        uint base = ((clut >> 6) & 511u) * 1024u + (clut & 63u) * 16u;
        for (uint i = id; i < n/2u; i += 32u)
            colors[i / 32u] = words[lane(base, i*2u) >> 1u];
        prefix = clut;
        if (n == 256u)
            tail = clut;
        uint saved = PALETTES + 8u * ((INFO(at + 12u) >> 13u) & 1023u);
        for (uint i = id; i < size/2u; i += 32u)
            scratch.data[saved + i] = colors[i / 32u];
    }
    if (id == 0u) {
        CACHE.prefix = prefix;
        CACHE.tail = tail;
    }
    for (uint k = 0u; k < 4u; ++k) {
        uint i = 2u * (id + k * 32u);
        CACHE.palette[i] = colors[k] & 65535u;
        CACHE.palette[i+1u] = colors[k] >> 16u;
    }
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
#ifndef PREFIX_SHUFFLE
shared uint lineKeys[32];
#endif
uint texturedColor(uint texel, uint row, uint i, uint flags) {
    // A nontransparent source can modulate to black. Preserve its
    // coverage independently of both the quantized color and STP.
    if (texel == 0u) return 0u;
    if ((flags & 2u) != 0u) return COVERED | texel;
    ivec3 color = ivec3(uvec3(texel, texel >> 5, texel >> 10) & 31u);
    ivec3 vertex;
    if ((flags & 64u) != 0u) {
        vertex = ivec3(uvec3(flags >> 8u, flags >> 16u, flags >> 24u) & 255u);
    } else {
        uvec3 stepRGB;
        vertex = ivec3(interpolate(row, i, stepRGB)) >> 12;
    }
    // Incorporate the integer dither at 4-bit fractional precision.
    // The product needs at most 25 signed bits, including extreme gradients.
    int bias = ditherBias(draw.rows[row].address + i, flags);
    ivec3 rgb5 = (color * vertex + bias * 16) >> 7;
    return COVERED | (texel & 32768u) | packColor(rgb5);
}
uint paletteColor(uint base, uint index) {
    uint pair = scratch.data[base + (index >> 1u)];
    return (pair >> ((index & 1u) * 16u)) & 65535u;
}
uint prepareTexel(uint ord, out uvec3 snapshot, out uint outgoingTag) {
    if (ord >= draw.window)
        return NO_SAMPLE;
    // Consecutive textured rows need no binary search. Each bit after
    // lane zero marks a span start. Count the starts through this lane.
    uint group = gl_WorkGroupID.x, anchor = header(draw.clut) + 2u * group;
    uint row = INFO(anchor), starts = INFO(anchor + 1u);
    if ((starts & 1u) == 0u) {
        uint throughLane = 0xffffffffu >> (31u - gl_LocalInvocationID.x);
        row += uint(bitCount(starts & throughLane));
    } else {
        // A gap (e.g. untextured shading) breaks the direct mapping.
        // Search only rows covered by this group, as in the serial lookup.
        uint upper = (group + 1u) * 32u < draw.window ? INFO(anchor + 2u) + 1u : draw.count;
        while (row + 1u < upper) {
            uint m = row + (upper - row) / 2u;
            if ((INFO(m) & (TEXEL_LIMIT - 1u)) <= ord)
                row = m;
            else
                upper = m;
        }
    }
    uint meta = INFO(row), at = rowHeader(meta);
    // Word ten holds prefix-only flags and an optional constant RGB.
    // Word five remains the original command for palette and mask handling.
    uint flags = INFO(at + 10u);
    if ((flags & 1u) == 0u)
        return NO_SAMPLE;
    uint ax = INFO(at + 11u), ay = INFO(at + 12u);
    uint wordShift = (ax >> 10u) & 3u;
    {
        uint i = ord - (meta & (TEXEL_LIMIT - 1u));
        uint u = (uint(draw.rows[row].base[3]) + i * uint(draw.rows[row].step[3])) >> 12;
        uint v = (uint(draw.rows[row].base[4]) + i * uint(draw.rows[row].step[4])) >> 12;
        if ((flags & 16u) != 0u && (((flags >> 5) ^ i) & 1u) != 0u &&
            (u & ((ax >> 12u) & 15u)) == 0u)
            --u;
        // TexturePage::shader_address folds the replaced bits into the
        // origin. The low three U bits always survive window replacement,
        // so the corrected U also selects the index within a packed word.
        uint x = (ax + ((u >> wordShift) & (ax >> 16u))) & 1023u;
        uint y = (ay & 511u) | (v & (ay >> 24u));
        uint line = wordShift == 2u ? ((y & 63u) * 4u + ((x & 15u) >> 2)) : ((y & 31u) * 8u + ((x & 31u) >> 2));
        // Before the first clear a line can still come from the incoming
        // cache. After it, sampling VRAM is sufficient until the batch ends.
        uint tag = wordShift == 2u ? ((y >> 6) * 64u + (x >> 4)) : ((y >> 5) * 32u + (x >> 5));
        outgoingTag = tag | (ay & (INDEXED4 | SNAPSHOT | INVALID | REFILL));
        bool beforeClear = (ay & REFILL) == 0u;
        // Every sample needs just the packed word containing its texel.
        // Keep that word and its index until the run boundary is known.
        uint pos = y * 1024u + x, index = pos >> 1u;
        uint packedWord = words[index];
        snapshot = uvec3(index, packedWord, 0u);
        uint word = (packedWord >> ((pos & 1u) * 16u)) & 65535u;
        // The alternate color occupies 17 bits. Preserve the compact
        // snapshot address above it, leaving LAST_SAMPLE in issue order.
        uint slot = (ay & SNAPSHOT) != 0u ? ord + INFO(at + 13u) : 0u;
        snapshot.z = slot;
        uint shift = wordShift == 2u ? (u & 3u) * 4u : (u & 1u) * 8u;
        uint mask = wordShift == 2u ? 15u : 255u;
        uint palette = PALETTES + 8u * ((ay >> 13u) & 1023u);
        if (wordShift != 0u)
            word = paletteColor(palette, (word >> shift) & mask);
        uint fresh = texturedColor(word, row, i, flags);
        if (!beforeClear) {
            if ((ay & SNAPSHOT) != 0u) scratch.data[INPUTS + ord] = slot << 17u;
            scratch.data[COLORS + ord] = fresh;
            return line;
        }
        bool miss = tag != CACHE.tags[line];
        uint alternate = slot << 17u;
        uint selector = 0u;
        if (!miss) {
            uint prior = CACHE.texels[4u * line + (x & 3u)];
            if (wordShift != 0u)
                prior = paletteColor(palette, (prior >> shift) & mask);
            if (prior != word) {
                selector = line + 1u;
                alternate |= texturedColor(prior, row, i, flags);
            }
        }
        if (selector != 0u || (ay & SNAPSHOT) != 0u)
            scratch.data[INPUTS + ord] = alternate;
        scratch.data[COLORS + ord] = fresh | (selector << 17u);
        return line | (miss ? 256u : 0u);
    }
}

void main() {
    uint laneId = gl_LocalInvocationID.x;
    uint ord = gl_GlobalInvocationID.x;
    uvec3 snapshot;
    uint outgoingTag;
    uint key = prepareTexel(ord, snapshot, outgoingTag);
#ifdef PREFIX_SHUFFLE
    // Subgroup order need not match the 32 logical lanes. A missing,
    // inactive or nonconsecutive neighbor always ends a run. Extra
    // min/max candidates preserve the same first miss and last sample.
    uint id = gl_SubgroupInvocationID;
    uint left = id == 0u ? id : id - 1u;
    uint right = id + 1u < gl_SubgroupSize ? id + 1u : id;
    uvec4 live = subgroupBallot(true);
    uint entry = (laneId << 10u) | key;
    uint a = subgroupShuffle(entry, left);
    uint b = subgroupShuffle(entry, right);
    uint prev = subgroupBallotBitExtract(live, left) && (a >> 10u) + 1u == laneId
        ? a & 1023u : NO_SAMPLE;
    uint next = subgroupBallotBitExtract(live, right) && (b >> 10u) == laneId + 1u
        ? b & 1023u : NO_SAMPLE;
#else
    lineKeys[laneId] = key;
    barrier();
#endif
    if (key == NO_SAMPLE)
        return;
    uint line = key & 255u;
#ifdef PREFIX_SHUFFLE
    if ((key & 256u) != 0u && prev != key)
#else
    if ((key & 256u) != 0u && (laneId == 0u || lineKeys[(laneId + 31u) & 31u] != key))
#endif
        atomicMin(scratch.data[FIRST_MISS + line], ord);
    // Ignore the miss bit when deciding which sample ends a run. A missing
    // neighbor must terminate line zero as well.
#ifdef PREFIX_SHUFFLE
    if ((next & ~256u) != line) {
#else
    if (laneId == 31u || (lineKeys[(laneId + 1u) & 31u] & ~256u) != line) {
#endif
        // Only pages that can be overwritten need a copy before shading.
        // Each candidate uses its own slot until atomicMax picks the winner.
        if ((outgoingTag & SNAPSHOT) != 0u) {
            uint sibling = words[snapshot.x ^ 1u];
            uint slot = CACHE_WORDS + 2u * snapshot.z;
            bool lower = (snapshot.x & 1u) == 0u;
            scratch.data[slot] = lower ? snapshot.y : sibling;
            scratch.data[slot + 1u] = lower ? sibling : snapshot.y;
        }
        // A batch has fewer than 65536 texels. Its one-based ordinals
        // fit in the high half, so the last sample wins with its own tag.
        atomicMax(scratch.data[LAST_SAMPLE + line], ((ord + 1u) << 16u) | outgoingTag);
    }
}

#elif defined(TIMING_SHADE)
// Six independent 5-bit channels in a pair of RGB555 pixels. Keep each
// top bit out of the addition so a carry cannot enter the next channel.
const uint RGB = 0x7fff7fffu;
uint addSaturated(uint a, uint b) {
    const uint TOP = 0x42104210u;
    uint low = (a & (RGB ^ TOP)) + (b & (RGB ^ TOP));
    uint high = (a ^ b) & TOP;
    uint overflow = (a & b & TOP) | (low & high);
    // For each overflow, subtract bit 0 from bit 5 to set the whole lane.
    uint saturated = (overflow << 1u) - (overflow >> 4u);
    return (low ^ high) | saturated;
}
uint blendPair(uint dst, uint src, uint mode) {
    if (mode == 0u) {
        // Floor the average independently, dropping the low bit of each XOR.
        return (src & dst & RGB) + (((src ^ dst) & 0x7bde7bdeu) >> 1u);
    }
    if (mode == 2u)
        return RGB ^ addSaturated(~dst, src);
    if (mode == 3u)
        src = (src >> 2u) & 0x1ce71ce7u;
    return addSaturated(dst, src);
}

void finalCache(uint line) {
    uint last = scratch.data[LAST_SAMPLE + line];
    if (last == 0u) {
        if (draw.color != 0u)
            CACHE.tags[line] = 0xffffffffu;
        return;
    }
    uint ord = (last >> 16u) - 1u, tag = last & TAG_MASK;
    if ((last & REFILL) != 0u || ord >= scratch.data[FIRST_MISS + line]) {
        uint lo, hi;
        if ((last & SNAPSHOT) != 0u) {
            uint slot = CACHE_WORDS + 2u * (scratch.data[INPUTS + ord] >> 17u);
            lo = scratch.data[slot];
            hi = scratch.data[slot + 1u];
        } else {
            // Undo the tag/line split for the winning sample. Each 4-pixel
            // line lies wholly inside a page with no destination writes.
            bool indexed4 = (last & INDEXED4) != 0u;
            uint x = indexed4 ? (tag & 63u) * 8u + (line & 3u) * 2u
                              : (tag & 31u) * 16u + (line & 7u) * 2u;
            uint y = indexed4 ? (tag & ~63u) + (line >> 2u)
                              : (tag & ~31u) + (line >> 3u);
            uint base = y * 512u + x;
            lo = words[base];
            hi = words[base + 1u];
        }
        CACHE.texels[4u * line] = lo & 65535u;
        CACHE.texels[4u * line + 1u] = lo >> 16u;
        CACHE.texels[4u * line + 2u] = hi & 65535u;
        CACHE.texels[4u * line + 3u] = hi >> 16u;
    }
    CACHE.tags[line] = (last & INVALID) != 0u ? 0xffffffffu : tag;
}
uint resolveAlternate(uint ord, uint entry) {
    uint selector = entry >> 17u;
    if (selector != 0u && ord < scratch.data[FIRST_MISS + selector - 1u])
        return scratch.data[INPUTS + ord] & 0x1ffffu;
    return entry;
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
        uint r = link - 1u, meta = INFO(r);
        // Mask, semi-transparency, dither and texture selection live in
        // the row index. Opaque pixels need no dependent header loads.
        uint shade = meta >> 27u;
        uint ordinal = meta & (TEXEL_LIMIT - 1u);
        uint start = draw.rows[r].address, end = start + draw.rows[r].width;
        uint first = start >> 1;
        uint word = first + ((gl_LocalInvocationID.x - first) & (LANES - 1u));
        bool textured = (shade & 16u) != 0u;
        const uint BOTH = 0x00010001u;
        uint semi = (shade & 4u) != 0u ? BOTH : 0u;
        uint checkMask = (shade & 2u) != 0u ? BOTH : 0u;
        uint forceMask = (shade & 1u) * 0x80008000u;
        // Untextured rows share the same plane for every packed word.
        // Dithered flat colors still depend on the pixel coordinates.
        uvec3 baseRGB = uvec3(0u), stepRGB = uvec3(0u);
        bool constantColor = false;
        uint flatPair = 0u;
        if (!textured) {
            baseRGB = interpolate(r, 0u, stepRGB);
            constantColor = (shade & 8u) == 0u && all(equal(stepRGB, uvec3(0u)));
            if (constantColor)
                flatPair = quantize(ivec3(baseRGB) >> 12, start, shade) * BOTH;
        }
        for (; word < (end + 1u) / 2u; word += LANES) {
            uint x = word * 2u;
            uint src, coverage, blend;
            bool writeLo = x >= start, writeHi = x + 1u < end;
            if (textured) {
                // Do not fetch an uncovered half from an adjacent span.
                uint ord = ordinal + x - start;
                uint a = writeLo ? scratch.data[COLORS + ord] : 0u;
                uint b = writeHi ? scratch.data[COLORS + ord + 1u] : 0u;
                if (((a | b) >> 17u) != 0u) {
                    a = resolveAlternate(ord, a);
                    b = resolveAlternate(ord + 1u, b);
                }
                // Bits 0 and 16 select each covered half. Source STP
                // controls semi-transparency before forceMask is applied.
                coverage = ((a >> 16u) & 1u) | (b & COVERED);
                src = (a & 65535u) | (b << 16u);
                blend = (src >> 15u) & semi;
            } else {
                // Unsigned arithmetic wraps. For an odd start, adding one
                // step to the unused lower half recovers the first vertex.
                src = flatPair;
                if (!constantColor) {
                    uvec3 vertex = baseRGB + (x - start) * stepRGB;
                    uint lo = quantize(ivec3(vertex) >> 12, x, shade);
                    uint hi = quantize(ivec3(vertex + stepRGB) >> 12, x + 1u, shade);
                    src = lo | (hi << 16u);
                }
                coverage = uint(writeLo) | (uint(writeHi) << 16u);
                blend = semi;
            }
            // Adjacent lanes can have different coverage. Converge on one
            // store, reading VRAM only for pairs that need the old word.
            if (coverage != 0u) {
                src |= forceMask;
                if (coverage != BOTH || (blend | checkMask) != 0u) {
                    uint dst = words[word];
                    coverage &= ~((dst >> 15u) & checkMask);
                    blend &= coverage;
                    if (blend != 0u) {
                        uint mode = INFO(rowHeader(meta) + 1u);
                        uint mixed = blendPair(dst, src, (mode >> 5u) & 3u);
                        uint channels = blend * 32767u;
                        src = (src & ~channels) | (mixed & channels);
                    }
                    uint mask = coverage * 65535u;
                    src = (src & mask) | (dst & ~mask);
                }
                words[word] = src;
            }
        }
        link = draw.rows[r].transparent;
    }
}
#endif
