#include <metal_stdlib>
using namespace metal;

vertex float4 screen_vertex(uint index [[vertex_id]]) {
    const float2 points[] = {float2(-1,-1), float2(3,-1), float2(-1,3)};
    return float4(points[index], 0, 1);
}
