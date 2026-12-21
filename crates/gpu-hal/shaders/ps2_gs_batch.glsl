// Mirrors gs/batch.rs. Keep SSBO access dynamic even above byte 65535.
#include "ps2_gs_swizzle.glsl"
layout(std430,binding=0) buffer LocalMemory { uint words[]; };
const uint HEADER=CRTC+6u;
#ifdef METAL_GS
layout(std140,binding=1) uniform Pass
#else
layout(push_constant) uniform Pass
#endif
{ uvec4 dispatchInfo; };
const uint RECORDS=HEADER+2u+32u*4u;
const uint STRIDE=42u;
const uint BINS=RECORDS+4096u*STRIDE+256u*(512u+2048u);

uvec2 xy(uint v) { return uvec2(v&65535u,v>>16); }
uint firstRecord() { return RECORDS+dispatchInfo.x*STRIDE; }
uvec2 origin() {
    return xy(dispatchInfo.z)+gl_WorkGroupID.xy*16u;
}
uint tileStart() {
    return BINS+((dispatchInfo.y+31u)/32u)*(gl_WorkGroupID.y*(dispatchInfo.w&65535u)+gl_WorkGroupID.x);
}
