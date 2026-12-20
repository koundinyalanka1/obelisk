uint distanceRGB(uvec3 a, uvec3 b) {
    uvec3 delta = max(a, b) - min(a, b);
    return max(delta.r, max(delta.g, delta.b));
}

uvec3 filtered(ivec2 outPixel) {
    bool scaled = (display.w & DOUBLE_SIZE) != 0u;
    ivec2 p = scaled ? outPixel / 2 : outPixel;
    ivec2 limit = ivec2((display.w >> 8) & 4095u, display.w >> 20) - 1;
    uvec3 center = fieldPixel(p, limit);
    if ((display.w & (SMOOTH | EDGES)) == 0u)
        return center;

    // Choose the two neighbours on this subpixel's side of the source.
    ivec2 side = (outPixel & 1) * 2 - 1;
    ivec2 dx = ivec2(side.x, 0), dy = ivec2(0, side.y);
    uvec3 a = fieldPixel(clamp(p + dx, ivec2(0), limit), limit);
    uvec3 b = fieldPixel(clamp(p + dy, ivec2(0), limit), limit);
    uvec3 c = fieldPixel(clamp(p - dx, ivec2(0), limit), limit);
    uvec3 d = fieldPixel(clamp(p - dy, ivec2(0), limit), limit);

    // Round only supported corners. Protect straight edges, isolated
    // pixels, and the ends of one-pixel-wide lines.
    if ((display.w & EDGES) != 0u && distanceRGB(a, b) <= 9u &&
        distanceRGB(a, center) > 16u && distanceRGB(a, c) > 16u &&
        distanceRGB(b, d) > 16u)
        return (center * 2u + (a + b) * 3u + 4u) >> 3;

    // One RGB555 step expands to 8 or 9. A gate on the whole colour
    // avoids bleeding individual channels across artwork and text.
    if ((display.w & SMOOTH) != 0u) {
        uvec3 sum = center * 4u;
        sum += distanceRGB(a, center) <= 9u ? a : center;
        sum += distanceRGB(b, center) <= 9u ? b : center;
        sum += distanceRGB(c, center) <= 9u ? c : center;
        sum += distanceRGB(d, center) <= 9u ? d : center;
        center = (sum + 4u) >> 3;
    }
    return center;
}
