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
bool lessBits(uvec2 a, uvec2 b) {
    return a.y<b.y || (a.y==b.y && a.x<b.x);
}
ivec2 mul64(int a, int b) {
    int hi, lo;
    imulExtended(a, b, hi, lo);
    return ivec2(lo, hi);
}
ivec2 sub64(ivec2 a, ivec2 b) {
    uint ua=uint(a.x), ub=uint(b.x);
    return ivec2(int(ua-ub), a.y-b.y-int(ua<ub));
}
int sign64(ivec2 v) {
    return v.y<0 ? -1 : ((v.y>0 || v.x!=0) ? 1 : 0);
}
uvec2 abs64(ivec2 v) {
    if(v.y>=0) return uvec2(uint(v.x),uint(v.y));
    uint lo=uint(v.x);
    return uvec2(0u-lo,uint(-v.y)-uint(lo!=0u));
}
Wide whole(uint x) {
    if(x==0u) return Wide(uvec2(0u),0,false);
    int e=findMSB(x);
    return Wide(leftBits(uvec2(x,0),52-e),e,false);
}
Wide whole64(uvec2 x) {
    if(x.y==0u) return whole(x.x);
    int e=findMSB(x.y)+32;
    return Wide(leftBits(x,52-e),e,false);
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
Wide ratio64(uvec2 n, uvec2 d) {
    if((n.x|n.y)==0u) return whole(0u);
    if((n.y|d.y)==0u && max(n.x,d.x)<(1u<<29)) return ratio(n.x,d.x);
    Wide nw=whole64(n), dw=whole64(d);
    int e=nw.e-dw.e;
    uvec2 nm=nw.m, dm=dw.m;
    if(lessBits(nm,dm)) { nm=leftBits(nm,1); e--; }
    uvec2 rem=minusBits(nm,dm), m=uvec2(1u,0u);
    for(int i=0;i<55;i++) {
        rem=leftBits(rem,1);
        m=leftBits(m,1);
        if(!lessBits(rem,dm)) { rem=minusBits(rem,dm); m.x|=1u; }
    }
    if((rem.x|rem.y)!=0u) m.x|=1u;
    return rounded(m,e,false);
}
// Barycentric weights eb/den and ec/den with their exact numerators. The
// rounded 53-bit weights are built only when a value needs the slow path.
struct Weights { Wide b; Wide c; uvec2 eb; uvec2 ec; uvec2 den; vec3 f; bool ready; bool fringe; };
float wideFloat(uvec2 v) { return float(v.y)*4294967296.0+float(v.x); }
Weights weightsOf(uvec2 eb, uvec2 ec, uvec2 den) {
    float scale=1.0/wideFloat(den);
    return Weights(whole(0u),whole(0u),eb,ec,den,vec3(wideFloat(eb)*scale,wideFloat(ec)*scale,scale),false,false);
}
Weights noWeights() {
    return Weights(whole(0u),whole(0u),uvec2(0u),uvec2(0u),uvec2(1u,0u),vec3(0.0),true,false);
}
void ready(inout Weights w) {
    if(w.ready) return;
    w.b=ratio64(w.eb,w.den);
    w.c=ratio64(w.ec,w.den);
    w.ready=true;
}
uvec2 timesWord(uvec2 x, uint y) {
    uvec2 p=productBits(x.x,y);
    return uvec2(p.x,p.y+x.y*y);
}
// e*(b-a) modulo 2^64.
uvec2 weighted(uvec2 e, uint a, uint b) {
    uvec2 t=timesWord(e,b>=a?b-a:a-b);
    return b>=a?t:minusBits(uvec2(0u),t);
}
// floor((carry*2^16 + eb*b + ec*c)/den) for weights in the triangle, a carry
// and den below 2^30 and den, and b and c within 16 bits and a sign. The
// remainder replaces the carry. The estimate is less than one off, so 32 bits
// hold the remainder before its correction.
int digit16(Weights w, int b, int c, inout uint carry) {
    int den=int(w.den.x);
    int q=int(floor(float(carry)*w.f.z*65536.0+w.f.x*float(b)+w.f.y*float(c)));
    int r=int((carry<<16)+w.eb.x*uint(b)+w.ec.x*uint(c)-w.den.x*uint(q));
    if(r<0) { r+=den; q--; }
    else if(r>=den) { r-=den; q++; }
    carry=uint(r);
    return q;
}
float signedFloat(uvec2 v) { return float(int(v.y))*4294967296.0+float(v.x); }
int wideBits(uvec2 v) { return v.y!=0u ? findMSB(v.y)+33 : findMSB(v.x)+1; }
// floor(V) and V*den - floor(V)*den for V = a + (eb*(b-a) + ec*(c-a)) / den,
// a convex combination of a, b and c within [lo, hi]. Both are computed
// modulo 2^64 from float estimates. When (hi-lo)*den < 2^63, a remainder
// in [0, den) with a floor in [lo, hi] can only be the exact pair.
bool floorOf(Weights w, uint a, uint b, uint c, uint lo, uint hi, out uint k, out uvec2 r) {
    if(w.den.y==0u && w.den.x<1073741824u) {
        // Divide the high and the low halves of the differences in turn.
        uint carry=0u;
        k=a;
        if(hi>65535u) k+=uint(digit16(w,int(b>>16)-int(a>>16),int(c>>16)-int(a>>16),carry))<<16;
        k+=uint(digit16(w,int(b&65535u)-int(a&65535u),int(c&65535u)-int(a&65535u),carry));
        r=uvec2(carry,0u);
        return true;
    }
    uvec2 x=plusBits(plusBits(timesWord(w.den,a),weighted(w.eb,a,b)),weighted(w.ec,a,c));
    float fa=float(a);
    float guess=fa+w.f.x*(float(b)-fa)+w.f.y*(float(c)-fa);
    k=clamp(uint(clamp(guess,0.0,4294967040.0)),lo,hi);
    r=minusBits(x,timesWord(w.den,k));
    int step=int(clamp(floor(signedFloat(r)*w.f.z),-1048576.0,1048576.0));
    uvec2 moved=timesWord(w.den,uint(abs(step)));
    r=step<0?plusBits(r,moved):minusBits(r,moved);
    k+=uint(step);
    if(int(r.y)<0) { r=plusBits(r,w.den); k--; }
    else if(!lessBits(r,w.den)) { r=minusBits(r,w.den); k++; }
    return findMSB(hi-lo)+1+wideBits(w.den)<=63 && int(r.y)>=0 && lessBits(r,w.den)
        && k>=lo && k<=hi;
}
// The reference's five f64 roundings move V by less than 8*m*2^-53 =
// m*2^-50 for values no larger than m < 2^bits. Truncating V gives the
// same integer unless V lies within that margin of one.
bool exactInteger(Weights w, uint a, uint b, uint c, out uint value) {
    value=a;
    // A zero weight or difference makes that product exactly zero.
    bool flatB=a==b || (w.eb.x|w.eb.y)==0u, flatC=a==c || (w.ec.x|w.ec.y)==0u;
    if(flatB && flatC) return true;
    uint lo=min(a,min(b,c)), hi=max(a,max(b,c)), k;
    uvec2 r;
    if(!floorOf(w,a,b,c,lo,hi,k,r)) return false;
    uvec2 margin=plusBits(rightBits(w.den,50-(findMSB(hi)+1)),uvec2(1u,0u));
    value=k;
    return !lessBits(r,margin) && !lessBits(minusBits(w.den,r),margin);
}
// Binary32 STQ values of one sign, normal and within eight binades, are
// integers below 2^31 in units of the smallest exponent's last place. V is
// then at least 2^23 units, so binary32 rounds it at bit p = len(V) - 24.
// The reference rounds each f64 step, so a V within the error margin of a
// rounding midpoint, or exactly on one, takes the slow path.
bool exactSingle(Weights w, uint a, uint b, uint c, out uint value) {
    value=a;
    uvec3 e=(uvec3(a,b,c)>>23)&255u;
    uint lowE=min(e.x,min(e.y,e.z)), highE=max(e.x,max(e.y,e.z));
    if(lowE==0u || highE==255u || highE-lowE>7u || ((a^b)|(a^c))>>31!=0u) return false;
    uvec3 m=((uvec3(a,b,c)&8388607u)|8388608u)<<(e-lowE);
    bool flatB=m.x==m.y || (w.eb.x|w.eb.y)==0u, flatC=m.x==m.z || (w.ec.x|w.ec.y)==0u;
    if(flatB && flatC) return true;
    uint lo=min(m.x,min(m.y,m.z)), hi=max(m.x,max(m.y,m.z)), k;
    uvec2 r;
    if(!floorOf(w,m.x,m.y,m.z,lo,hi,k,r)) return false;
    uvec2 margin=plusBits(rightBits(w.den,49-(findMSB(hi)+1)),uvec2(1u,0u));
    uint p=uint(findMSB(k)-23);
    bool up;
    if(p==0u) {
        uvec2 twice=leftBits(r,1);
        up=!lessBits(twice,w.den);
        if(lessBits(up?minusBits(twice,w.den):minusBits(w.den,twice),leftBits(margin,1))) return false;
    } else {
        uint low=k&((1u<<p)-1u), mid=1u<<(p-1u);
        if(low==mid && lessBits(r,margin)) return false;
        if(low==mid-1u && lessBits(minusBits(w.den,r),margin)) return false;
        up=low>=mid;
    }
    uint mant=(k>>p)+uint(up), exponent=lowE+p;
    if(mant==16777216u) { mant=8388608u; exponent++; }
    if(exponent>=255u) return false;
    value=(a&0x80000000u)|(exponent<<23)|(mant&8388607u);
    return true;
}
Wide interpolateWide(Weights w,Wide a,Wide b,Wide c) {
    Wide minusA=Wide(a.m,a.e,!a.neg);
    return sumWide(sumWide(a,productWide(w.b,sumWide(b,minusA))),
                   productWide(w.c,sumWide(c,minusA)));
}
uint integerAt(inout Weights w,uint a,uint b,uint c) {
    if(a==b && a==c) return a;
    uint fast;
    // The integer shortcut assumes a convex combination. On the
    // fringe use the signed weights from the original triangle.
    if(!w.fringe && exactInteger(w,a,b,c,fast)) return fast;
    ready(w);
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
