// Local A7 experimental scatter copy. One group per validated, disjoint
// range, offsets/count in uint32 words. Source and destination must be
// distinct buffers, no aliased backing memory, and no concurrent writers.
// Host must provide UAV/SRV states and fences before dispatch and before
// consumers. This prototype is NOT called by the live renderer.
ByteAddressBuffer Source : register(t0);
StructuredBuffer<uint4> Ranges : register(t1);
RWByteAddressBuffer Destination : register(u0);
cbuffer Config : register(b0) {
    uint RangeCount;
    uint SourceWords;
    uint DestinationWords;
    uint Reserved;
};
[numthreads(64,1,1)]
void main(uint3 group : SV_GroupID, uint3 lane : SV_GroupThreadID) {
    if (group.x >= RangeCount) return;
    uint4 r = Ranges[group.x];
    if (r.x > SourceWords || r.y > DestinationWords) return;
    if (r.z > SourceWords - r.x || r.z > DestinationWords - r.y) return;
    for (uint i = lane.x; i < r.z; i += 64) {
        Destination.Store((r.y + i) * 4, Source.Load((r.x + i) * 4));
    }
}
