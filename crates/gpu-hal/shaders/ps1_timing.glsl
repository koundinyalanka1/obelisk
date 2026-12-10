// The host excludes all earlier writes to a later texture source. This lets
// 256 independent PS1 cache slots resolve their own ordered access streams.
// Each access ordinal is a pixel in the original command/scanline order.
const uint BOUNDARIES = MASKS + 1024u*256u, ORIGINAL = BOUNDARIES + 64u*256u;

uint header(uint cmd) { return 4096u + 16u*cmd; }
uint depthOf(uint entry) { return min((prepared.info[header(entry >> 21)+1u] >> 7) & 3u, 2u); }

uint cacheTag(uint entry) {
    uint x = entry & 1023u, y = (entry >> 10) & 511u;
    return depthOf(entry) == 0u ? ((y>>6)*64u + (x>>4)) : ((y>>5)*32u + (x>>5));
}

#ifdef TIMING_BIN
// One workgroup allocation holds the 256 masks or the palette tags.
// Keep its type distinct from the 256-word std430 storage arrays.
shared uint tileState[258];
void palettes(uint id) {
    if (id == 0u) { tileState[256] = draw.prefix; tileState[257] = draw.tail; }
    barrier();
    uint prefix = tileState[256], tail = tileState[257];
    uint colors[8];
    for (uint k=0u; k<8u; ++k) colors[k] = draw.palette[id + k*32u];
    uint saved = 0u, savedSize = 0u;
    for (uint cmd=0u; cmd<draw.clut; ++cmd) {
        uint at = header(cmd), flags = prepared.info[at+5u];
        if ((flags & 0x80000000u) != 0u) { prefix = 0xffffffffu; tail = prefix; }
        uint depth = (prepared.info[at+1u] >> 7) & 3u;
        if ((flags & 1u) == 0u || depth >= 2u) continue;
        uint clut = prepared.info[at+4u], size = depth == 0u ? 16u : 256u;
        uint n = depth == 1u && tail != clut ? 256u : (prefix != clut ? 16u : 0u);
        uint base = ((clut >> 6) & 511u)*1024u + (clut & 63u)*16u;
        for (uint i=id; i<n; i+=32u) colors[i/32u] = loadPixel(lane(base,i));
        prefix = clut;
        if (n == 256u) tail = clut;
        if (n != 0u || savedSize < size) {
            saved = PALETTES + cmd*256u;
            savedSize = size;
            for (uint i=id; i<size; i+=32u) scratch.data[saved+i] = colors[i/32u];
        }
        if (id == 0u) {
            scratch.data[PALETTE_OFFSETS+cmd] = saved;
            prepared.info[at+7u] = n * prepared.info[header(cmd)+8u+7u];
        }
    }
    if (id == 0u) { draw.prefix = prefix; draw.tail = tail; }
    for (uint k=0u; k<8u; ++k) draw.palette[id+k*32u] = colors[k];
}

void main() {
    uint tile = gl_WorkGroupID.x, id = gl_LocalInvocationID.x;
    if (tile == (draw.window+31u)/32u) {
        palettes(id);
        return;
    }
    for (uint line=id; line<256u; line+=32u) tileState[line] = 0u;
    barrier();
    uint ordinal = tile*32u+id;
    if (ordinal < draw.window) {
        uint first = 0u, end = draw.count;
        while (first+1u < end) {
            uint mid = (first+end)/2u;
            if ((prepared.info[mid] & 32767u) <= ordinal) first = mid;
            else end = mid;
        }
        uint meta = prepared.info[first], cmd = meta >> 15;
        uint at = header(cmd), flags = prepared.info[at+5u];
        if ((flags & 1u) != 0u) {
            uint i = ordinal - (meta & 32767u), mode = prepared.info[at+1u], win = prepared.info[at+3u];
            uint depth = min((mode >> 7) & 3u,2u);
            uint u = (uint(draw.rows[first].base[3])+i*uint(draw.rows[first].step[3])) >> 12;
            uint v = (uint(draw.rows[first].base[4])+i*uint(draw.rows[first].step[4])) >> 12;
            if ((flags & 16u) != 0u && (mode & 4096u) == 0u &&
                (((flags >> 5) ^ i) & 1u) != 0u && (u & (15u >> depth)) == 0u) --u;
            uint mx = (win & 31u) << 3, my = ((win >> 5) & 31u) << 3;
            u = ((u & ~mx) | ((win >> 7) & mx)) & 255u;
            v = ((v & ~my) | ((win >> 12) & my)) & 255u;
            uint x = (((mode & 15u)*64u) + (u >> (2u-depth))) & 1023u;
            uint y = ((mode & 16u)*16u + v) & 511u;
            uint line = depth == 0u ? ((y&63u)*4u + ((x&15u)>>2)) : ((y&31u)*8u + ((x&31u)>>2));
            scratch.data[INPUTS+ordinal] = (y*1024u+x) | ((u&3u)<<19) | (cmd<<21);
            atomicOr(tileState[line], 1u<<id);
        }
    }
    barrier();
    for (uint line=id; line<256u; line+=32u) scratch.data[MASKS+tile*256u+line] = tileState[line];
}

#elif defined(TIMING_PREFIX)
// Record the previous access to each slot at 512-pixel boundaries. Once a
// slot refills, its words come from the most recent VRAM line. Until then its
// incoming contents can differ from VRAM. Independent draws keep sources stable.
void main() {
    uint line = gl_GlobalInvocationID.x, initial = draw.tags[line], last = 0u;
    scratch.data[ORIGINAL+line] = initial;
    for (uint i=0u; i<4u; ++i) scratch.data[ORIGINAL+256u+4u*line+i] = draw.texels[4u*line+i];
    bool live = false;
    uint tiles = (draw.window+31u)/32u;
    for (uint tile=0u; tile<tiles; ++tile) {
        if ((tile & 15u) == 0u) scratch.data[BOUNDARIES+(tile/16u)*256u+line] = last | (live ? 0x80000000u : 0u);
        uint mask = scratch.data[MASKS+tile*256u+line];
        if (mask == 0u) continue;
        if (!live && last == 0u) {
            uint entry = scratch.data[INPUTS+tile*32u+uint(findLSB(mask))];
            live = cacheTag(entry) != initial;
            if (!live) {
                live = true;
                for (uint i=0u; i<4u; ++i)
                    live = live && draw.texels[4u*line+i] == loadPixel((entry & 0x7fffcu)+i);
            }
        }
        last = tile*32u + uint(findMSB(mask)) + 1u;
        while (!live && mask != 0u) {
            uint entry = scratch.data[INPUTS+tile*32u+uint(findLSB(mask))];
            uint cmd = entry >> 21;
            live = cacheTag(entry) != initial || (prepared.info[header(cmd)+2u] >> 16) != 0u;
            mask &= mask-1u;
        }
    }
}

#elif defined(TIMING_RESOLVE)
void main() {
    uint line = gl_GlobalInvocationID.x & 255u, slice = gl_GlobalInvocationID.x >> 8u;
    bool split = draw.mode > 1u;
    uint tag = split ? scratch.data[ORIGINAL+line] : draw.tags[line], epoch = 0u;
    uint seed = split ? scratch.data[BOUNDARIES+slice*256u+line] : 0u;
    uint address = 0u;
    if (seed != 0u) {
        uint entry = scratch.data[INPUTS+(seed & 0x7fffffffu)-1u];
        tag = cacheTag(entry);
        epoch = prepared.info[header(entry >> 21)+2u] >> 16;
        address = entry & 0x7fffcu;
    }
    uint cache[4];
    for (uint i=0u; i<4u; ++i) {
        if (!split) cache[i] = draw.texels[line*4u+i];
        else if ((seed & 0x80000000u) != 0u) cache[i] = loadPixel(address+i);
        else cache[i] = scratch.data[ORIGINAL+256u+line*4u+i];
    }
    uint previous = 0xffffffffu, cost = 0u, missCost = 0u, cmdEpoch = 0u, palette = 0u;
    uint groups = (draw.window+31u)/32u;
    uint end = split ? min(groups,(slice+1u)*16u) : groups;
    for (uint tile=slice*16u; tile<end; ++tile) {
        uint mask = scratch.data[MASKS+tile*256u+line];
        while (mask != 0u) {
            uint bit = uint(findLSB(mask));
            mask &= mask-1u;
            uint ordinal = tile*32u+bit;
            uint entry = scratch.data[INPUTS+ordinal];
            uint pos = entry & 0x7ffffu;
            uint depth = depthOf(entry), cmd = entry >> 21;
            uint at = header(cmd);
            if (previous != cmd) {
                if (cost != 0u) atomicAdd(prepared.info[header(previous)+6u],cost);
                cost = 0u;
                previous = cmd;
                cmdEpoch = prepared.info[at+2u] >> 16;
                missCost = prepared.info[header(cmd)+8u+6u];
                if (depth < 2u) palette = scratch.data[PALETTE_OFFSETS+cmd];
            }
            uint newTag = cacheTag(entry);
            if (epoch != cmdEpoch || tag != newTag) {
                epoch = cmdEpoch;
                tag = newTag;
                for (uint i=0u; i<4u; ++i) cache[i] = loadPixel((pos & ~3u)+i);
                cost += missCost;
            }
            uint word = cache[pos&3u], u = (entry >> 19) & 3u;
            uint index = depth == 0u ? ((word >> (u*4u)) & 15u) : ((word >> ((u&1u)*8u)) & 255u);
            scratch.data[COLORS+ordinal] = depth == 2u ? word : scratch.data[palette+index];
        }
    }
    if (cost != 0u) atomicAdd(prepared.info[header(previous)+6u],cost);
    if (slice+1u == draw.mode) {
        draw.tags[line] = epoch == draw.color ? tag : 0xffffffffu;
        for (uint i=0u; i<4u; ++i) draw.texels[line*4u+i] = cache[i];
    }
}
#elif defined(TIMING_SHADE)
shared uint rowSkipped;
void main() {
    uint link = draw.heads[gl_WorkGroupID.x];
    while (link != 0u) {
        uint r = link-1u, meta = prepared.info[r], at = header(meta >> 15);
        Style style = Style(prepared.info[at+1u], prepared.info[at+2u], prepared.info[at+3u],prepared.info[at+5u]);
        bool textured = (style.flags & 1u) != 0u;
        uint start = draw.rows[r].address, end = start + draw.rows[r].width;
        uint first = start >> 1;
        uint word = first + ((gl_LocalInvocationID.x - first) & 31u);
        uint skipped = 0u;
        for (; word < (end+1u)/2u; word+=32u) {
            uint x = word*2u;
            if (x >= start && !shade(r,x-start,x,0u,textured,style,0u)) ++skipped;
            if (x+1u < end && !shade(r,x+1u-start,x+1u,0u,textured,style,0u)) ++skipped;
        }
        if (textured) {
            if (gl_LocalInvocationID.x == 0u) rowSkipped = 0u;
            barrier();
            if (skipped != 0u) atomicAdd(rowSkipped,skipped);
            barrier();
            if (gl_LocalInvocationID.x == 0u) {
                uint rate = header(meta >> 15)+8u;
                uint n = end-start;
                uint write = prepared.info[rate] + prepared.info[rate+1u]*(n-rowSkipped) + prepared.info[rate+2u]*rowSkipped;
                uint cost = max(max(write, prepared.info[rate+3u]), prepared.info[rate+4u]+prepared.info[rate+5u]*n);
                atomicAdd(prepared.info[at+6u],cost);
            }
        }
        link = draw.rows[r].transparent;
    }
}
#endif
