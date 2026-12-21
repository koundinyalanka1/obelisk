// Mirrors gs/batch.rs. Keep SSBO access dynamic even above byte 65535.
#include "ps2_gs_swizzle.glsl"
layout(std430,binding=0) buffer LocalMemory { uint words[]; };
const uint HEADER=CRTC+6u;
const uint RECORDS=HEADER+4u;
const uint BINS=RECORDS+4096u*16u;

uvec2 xy(uint v) { return uvec2(v&65535u,v>>16); }
uvec2 origin() {
    return uvec2(words[HEADER+1u],words[HEADER+2u])+gl_WorkGroupID.xy*16u;
}
uint tileStart() {
    return BINS+((words[HEADER]+31u)/32u)*(gl_WorkGroupID.y*words[HEADER+3u]+gl_WorkGroupID.x);
}
