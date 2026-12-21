// Metal and baseline Vulkan have no common native f64 type. The GS
// reference rounds each barycentric division, product and sum to 53 bits,
// then truncates integers or rounds STQ to binary32. Even an exact rational
// quotient can differ by one at a depth or alpha boundary. Use two uint
// limbs (low first), a leading bit at 52 and an unbiased binary exponent.
// Inputs are bounded integer coordinates and finite binary32 attributes.
struct Wide { uvec2 m; int e; bool neg; };

uvec2 leftBits(uvec2 v, int n) {
    if(n==0) return v;
    if(n>=32) return uvec2(0u,v.x<<(n-32));
    return uvec2(v.x<<n,(v.y<<n)|(v.x>>(32-n)));
}
uvec2 rightBits(uvec2 v, int n) {
    if(n==0) return v;
    if(n>=64) return uvec2(0);
    if(n>=32) return uvec2(v.y>>(n-32),0);
    return uvec2((v.x>>n)|(v.y<<(32-n)),v.y>>n);
}
uvec2 jam(uvec2 v, int n) {
    if(n>=64) return uvec2(uint((v.x|v.y)!=0u),0);
    uvec2 a=rightBits(v,n);
    a.x|=uint(any(notEqual(leftBits(a,n),v)));
    return a;
}
uvec2 plusBits(uvec2 a, uvec2 b) {
    uint lo=a.x+b.x;
    return uvec2(lo,a.y+b.y+uint(lo<a.x));
}
uvec2 minusBits(uvec2 a, uvec2 b) {
    return uvec2(a.x-b.x,a.y-b.y-uint(a.x<b.x));
}
Wide whole(uint x) {
    int e=findMSB(x);
    return Wide(leftBits(uvec2(x,0),52-e),e,false);
}
Wide singleValue(uint bits) {
    uint expBits=(bits>>23)&255u;
    Wide v=whole((bits&8388607u)|(expBits==0u?0u:8388608u));
    v.e+=int(max(expBits,1u))-150;
    v.neg=(bits>>31)!=0u;
    return v;
}
// Three guard bits, with a sticky low bit. Ties round to even.
Wide rounded(uvec2 v, int e, bool neg) {
    uint up=uint((v.x&7u)+((v.x>>3)&1u)>4u);
    v=plusBits(rightBits(v,3),uvec2(up,0));
    if(v.y>=2097152u) { v=rightBits(v,1); e++; }
    return Wide(v,e,neg);
}
Wide sumWide(Wide a, Wide b) {
    if(a.m.y==0u) return b;
    if(b.m.y==0u) return a;
    if(a.e<b.e || (a.e==b.e && (a.m.y<b.m.y || (a.m.y==b.m.y && a.m.x<b.m.x)))) {
        Wide tmp=a; a=b; b=tmp;
    }
    uvec2 x=leftBits(a.m,3), y=jam(leftBits(b.m,3),a.e-b.e);
    uvec2 m=a.neg==b.neg ? plusBits(x,y) : minusBits(x,y);
    int shift=55-(m.y!=0u ? findMSB(m.y)+32 : findMSB(m.x));
    if(shift<0) m=jam(m,1);
    else m=leftBits(m,shift);
    return rounded(m,a.e-shift,a.neg);
}
uvec2 productBits(uint a,uint b) {
    uint h,l;
    umulExtended(a,b,h,l);
    return uvec2(l,h);
}
Wide productWide(Wide a, Wide b) {
    uvec2 low=productBits(a.m.x,b.m.x);
    uvec2 mid=plusBits(plusBits(productBits(a.m.x,b.m.y),productBits(a.m.y,b.m.x)),uvec2(low.y,0));
    uvec2 top=plusBits(productBits(a.m.y,b.m.y),uvec2(mid.y,0));
    int carry=int(top.y>=512u);
    // Discard 49 or 50 bits, retaining a sticky bit for the whole tail.
    uvec2 m=leftBits(top,15-carry);
    m.x|=mid.x>>(17+carry);
    m.x|=uint((low.x|(mid.x<<(15-carry)))!=0u);
    return rounded(m,a.e+b.e+carry,a.neg!=b.neg);
}
// Generate 13 quotient bits per step. The estimate has <1 unit error.
// Recover the exact signed residual modulo 2^32 (denominator < 2^30).
uint digit(inout uint rem, uint d) {
    uint q=uint(float(rem)*8192.0/float(d));
    int delta=int((rem<<13)-q*d);
    if(delta<0) { q--; delta+=int(d); }
    if(delta>=int(d)) { q++; delta-=int(d); }
    rem=uint(delta);
    return q;
}
Wide ratio(uint n,uint d) {
    if(n==0u) return whole(0u);
    int e=findMSB(n)-findMSB(d);
    if(e>0) d<<=e;
    else n<<=-e;
    if(n<d) { n<<=1; e--; }
    uint rem=n-d;
    uvec2 m=uvec2(1,0);
    for(int i=0;i<4;i++) {
        m=leftBits(m,13);
        m.x|=digit(rem,d);
    }
    m=leftBits(m,3);
    m.x|=rem*2u>d ? 5u : (rem*2u==d ? 4u : 0u);
    return rounded(m,e,false);
}
struct Weights { Wide b; Wide c; };
Wide interpolateWide(Weights w,Wide a,Wide b,Wide c) {
    Wide minusA=Wide(a.m,a.e,!a.neg);
    return sumWide(sumWide(a,productWide(w.b,sumWide(b,minusA))),
                   productWide(w.c,sumWide(c,minusA)));
}
uint integerAt(Weights w,uint a,uint b,uint c) {
    if(a==b && a==c) return a;
    Wide v=interpolateWide(w,whole(a),whole(b),whole(c));
    if(v.neg || v.e<0) return 0u;
    return v.e>=32 ? 0xffffffffu : rightBits(v.m,52-v.e).x;
}
uint toSingle(Wide v) {
    uint sign=v.neg?0x80000000u:0u;
    if(v.m.y==0u || v.e < -150) return sign;
    if(v.e>127) return sign|0x7f800000u;
    uint m=jam(v.m,26+max(-126-v.e,0)).x;
    m=(m>>3)+uint((m&7u)+((m>>3)&1u)>4u);
    return sign|((uint(max(v.e+126,0))<<23)+m);
}
int project(uint coord, uint q, uint scale) {
    Wide v=singleValue(coord), divisor=singleValue(q);
    if(v.m.y==0u) return 0;
    // Multiplication by texture size and 16 is an exact exponent shift.
    if(divisor.m.y==0u || v.e+int(scale)>127)
        return v.neg!=divisor.neg ? int(0x80000000u) : 2147483647;
    Wide quotient=ratio(rightBits(v.m,29).x,rightBits(divisor.m,29).x);
    quotient.e+=v.e+int(scale)-divisor.e;
    if(quotient.e< -1) return 0;
    quotient.neg=v.neg!=divisor.neg;
    Wide result=singleValue(toSingle(quotient));
    if(result.e>=31) return result.neg ? int(0x80000000u) : 2147483647;
    int fixedValue=int(rightBits(result.m,52-result.e).x);
    return result.neg ? -fixedValue : fixedValue;
}
