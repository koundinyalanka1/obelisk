// Shared by draw and scanout. Base counts pages and width counts 64 pixels.
const uint CRTC=1048576u;

uint gsAddress(uint base, uint width, uint fmt, uint x, uint y) {
    bool halfWord=fmt==2u || fmt==10u;
    uint page=(y/(halfWord?64u:32u))*max(width,1u)+x/64u;
    uint bx=(x%64u)/(halfWord?16u:8u), by=(y/8u)%(halfWord?8u:4u);
    uint u=halfWord?by:bx, v=halfWord?bx:by;
    uint block=(u&1u)+2u*(v&1u)+2u*(u&2u)+4u*(v&2u)+4u*(u&4u);
    if(fmt==10u)
        block=(by&1u)+2u*(bx&1u)+(by&4u)+4u*(by&2u)+8u*(bx&2u);
    uint column=(y&6u)*8u+(x&1u)+(x&6u)*2u+(y&1u)*2u;
    return ((base+page)*2048u+64u*block+column)&1048575u;
}
