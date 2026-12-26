// Mirrors gs/batch.rs. Keep SSBO access dynamic even above byte 65535.
#include "ps2_gs_swizzle.glsl"
// Local memory, then the bins and the pages that a pass keeps, then the regions
// that the host writes. The host passes the address of anything in a region.
layout(std430,binding=0) buffer LocalMemory { uint words[]; };
#ifdef METAL_GS
layout(std140,binding=1) uniform Pass
#else
layout(push_constant) uniform Pass
#endif
{ uvec4 dispatchInfo; };
const uint STRIDE=42u;
const uint BINS=1048576u;
const uint SLOTS=3145728u;

// Flag of a triangle whose edge products fit in 32 bits. See near() in
// gs/batch.rs.
const uint NEAR=2097152u;

uvec2 xy(uint v) { return uvec2(v&65535u,v>>16); }
int cross32(ivec2 d, ivec2 q) { return d.x*q.y-d.y*q.x; }
ivec2 nearVertex(uint r, uint n) {
    int v=int(words[r+9u+n]);
    return ivec2((v<<16)>>16,v>>16);
}
// The corners of a NEAR triangle and the edges that start there, turned so
// that the inside is on their positive side. `area` is doubled.
struct Triangle { ivec2 a; ivec2 b; ivec2 c; ivec2 ab; ivec2 bc; ivec2 ca; int area; };
Triangle nearTriangle(uint r) {
    ivec2 a=nearVertex(r,0u), b=nearVertex(r,1u), c=nearVertex(r,2u);
    int area=cross32(b-a,c-a), turn=area<0?-1:1;
    return Triangle(a,b,c,(b-a)*turn,(c-b)*turn,(a-c)*turn,area*turn);
}
uint firstRecord() { return dispatchInfo.x; }
uvec2 origin() {
    return xy(dispatchInfo.z)+gl_WorkGroupID.xy*16u;
}
uint tileStart() {
    return BINS+((dispatchInfo.y+31u)/32u)*(gl_WorkGroupID.y*(dispatchInfo.w&16383u)+gl_WorkGroupID.x);
}
