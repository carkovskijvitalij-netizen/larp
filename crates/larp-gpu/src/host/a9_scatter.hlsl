ByteAddressBuffer src : register(t0);
ByteAddressBuffer ranges : register(t1);
RWByteAddressBuffer dst : register(u0);
cbuffer C : register(b0) { uint count; };
[numthreads(64,1,1)]
void main(uint3 g:SV_GroupID,uint3 t:SV_GroupThreadID) {
    if(g.x>=count) return;
    uint4 r=ranges.Load4(g.x*16);
    for(uint i=t.x;i<r.z;i+=64) dst.Store(r.y+i*4,src.Load(r.x+i*4));
}
