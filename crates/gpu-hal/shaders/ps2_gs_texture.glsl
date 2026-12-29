// Words 30..36 contain TEX0, CLAMP, TEXA and TEXCLUT. A texture or
// palette can have a non-page-aligned block base. Each lookup goes
// through the version of local memory visible when the draw was issued.
uint textureWord(uint r,uint address) {
    uint mapBase=words[r+41u];
    if(mapBase!=0u) address=words[mapBase+(address>>11)]+(address&2047u);
    return words[address];
}
uint expand16(uint c) {
    return ((c&31u)<<3)|((c&992u)<<6)|((c&31744u)<<9)|((c&32768u)<<16);
}
uint pack16(uint c) {
    return ((c>>3)&31u)|((c>>6)&992u)|((c>>9)&31744u)|((c>>16)&32768u);
}
uint rawTexture(uint r, uint base,uint width,uint fmt,uvec2 uv) {
    uint x=uv.x,y=uv.y;
    if(fmt==19u || fmt==20u) {
        bool four=fmt==20u;
        uint page=(y/(four?128u:64u))*max(width>>1,1u)+x/128u;
        uint bx=(x&127u)/(four?32u:16u), by=(y/(16u))&(four?7u:3u);
        uint u=four?by:bx, v=four?bx:by;
        uint block=(u&1u)+2u*(v&1u)+2u*(u&2u)+4u*(v&2u)+4u*(u&4u);
        uint sx=x^((((y>>1)^(y>>2))&1u)<<2);
        uint col=(y&12u)*4u+(sx&1u)+(sx&6u)*2u+(y&1u)*2u;
        uint shift=four ? (x&24u)+(y&2u)*2u : (x&8u)*2u+(y&2u)*4u;
        uint address=((base+page*32u+block)*64u+col)&1048575u;
        return (textureWord(r,address)>>shift)&(four ? 15u : 255u);
    }
    bool depth=(fmt&48u)==48u;
    if(depth) fmt&=15u;
    uint address=(base*64u+gsAddress(0u,width,fmt,x,y))&1048575u;
    uint value=textureWord(r,depth?address^1536u:address);
    if(fmt==27u) return value>>24;
    if(fmt==36u || fmt==44u) return (value>>(fmt==44u?28:24))&15u;
    if(fmt==2u || fmt==10u) return (value>>((x&8u)*2u))&65535u;
    return fmt==1u ? value&0xffffffu : value;
}
uint texel(uint r,uvec2 uv) {
    uint t=words[r+30u], hi=words[r+31u], fmt=(t>>20)&63u;
    uint value=rawTexture(r,t&16383u,(t>>14)&63u,fmt,uv);
    if(fmt==19u || fmt==20u || fmt==27u || fmt==36u || fmt==44u) {
        uint idx=value+((hi>>24)&31u)*16u;
        uint clut=words[r+36u], width=1u;
        fmt=(hi>>19)&15u;
        if((hi&0x800000u)!=0u) {
            width=clut&63u;
            uv=uvec2(((clut>>6)&63u)*16u+idx,(clut>>12)&1023u);
        } else {
            idx=(idx&~24u)|((idx&8u)<<1)|((idx&16u)>>1);
            uv=uvec2(idx%16u,idx/16u);
        }
        value=rawTexture(r,(hi>>5)&16383u,width,fmt,uv);
    }
    if((fmt&48u)==48u) fmt&=15u;
    bool narrow=fmt==2u || fmt==10u;
    if(narrow || fmt==1u) {
        uint a=words[r+34u];
        if((a&32768u)!=0u && value==0u) a=0u;
        else if(narrow && (value&32768u)!=0u) a=words[r+35u];
        return ((narrow?expand16(value):value)&0xffffffu)|(a<<24);
    }
    return value;
}
uint axis(uint r, int coord, uint i) {
    uint mode=(words[r+32u]>>(2u*i))&3u;
    int size=1<<(((words[r+30u]>>26)|(words[r+31u]<<6))>>(i*4u)&15u);
    uint region=i==0u?words[r+32u]>>4:(words[r+32u]>>24)|(words[r+33u]<<8);
    int lo=int(region&1023u), hi=int((region>>10)&1023u);
    if(mode==0u) return uint(coord&(size-1));
    if(mode==1u) return uint(clamp(coord,0,size-1));
    if(mode==2u) return uint(min(max(coord,lo),hi));
    return uint((coord&lo)|hi);
}
uint fromChannels(uvec4 c) {
    return c.x|(c.y<<8)|(c.z<<16)|(c.w<<24);
}
uint sampleTexture(uint r,ivec2 fixedCoord,uint src) {
    bool linear=(words[r+4u]&262144u)!=0u;
    if(linear) fixedCoord=max(fixedCoord,ivec2(-2147483640))-8;
    uvec2 w=linear ? uvec2(fixedCoord)&15u : uvec2(0);
    ivec2 pos=fixedCoord>>4;
    // Resolve each contributing coordinate once. At a clamped edge
    // both neighbors can name one texel. Give the first its full weight
    // before forming the products, keeping the single final rounding.
    uvec2 first=uvec2(axis(r,pos.x,0u),axis(r,pos.y,1u));
    uvec2 next=first;
    if(w.x!=0u) next.x=axis(r,pos.x+1,0u);
    if(w.y!=0u) next.y=axis(r,pos.y+1,1u);
    if(next.x==first.x) w.x=0u;
    if(next.y==first.y) w.y=0u;
    uint columns=w.x==0u?1u:2u;
    uint taps=w.y==0u?columns:columns*2u;
    uvec4 color=uvec4(0);
    for(uint j=0u;j<taps;j++) {
        bool right=(j&(columns-1u))!=0u, bottom=j>=columns;
        uvec2 uv=uvec2(right?next.x:first.x,bottom?next.y:first.y);
        uint weight=(right?w.x:16u-w.x)*(bottom?w.y:16u-w.y);
        color+=rgba(texel(r,uv))*weight;
    }
    color>>=8;
    uint mode=(words[r+31u]>>2)&7u;
    uvec4 v=rgba(src), result=v*color/128u;
    if(mode>>1==1u) result=color;
    if(mode>>1>=2u) {
        result.xyz+=v.w;
        result.w=color.w+(mode>>1==2u?v.w:0u);
    }
    if((mode&1u)==0u) result.w=v.w;
    return fromChannels(min(result,uvec4(255)));
}
