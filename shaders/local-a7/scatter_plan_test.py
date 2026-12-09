"""A7 scatter-copy prototype: validate exactly the eligible batch.
Not connected to live rendering; normal CopyBufferRegion remains active.
"""
import unittest
import random

def plan(ranges, source_bytes, destination_bytes):
    # Byte offsets, lengths. Both buffers must be distinct/nonaliasing;
    # the caller must verify resource identity, states and queue fences.
    if not (0 <= source_bytes <= 2**32 and 0 <= destination_bytes <= 2**32):
        return None
    if len(ranges) > 65535:
        return None
    out = []
    for src, dst, size in ranges:
        if min(src, dst, size) < 0 or not size or (src | dst | size) & 3:
            return None
        if src + size > source_bytes or dst + size > destination_bytes:
            return None
        out.append((src // 4, dst // 4, size // 4, 0))
    end = 0
    for _, dst, size, _ in sorted(out, key=lambda r:r[1]):
        if dst < end:
            return None
        end = dst + size
    return out

class Tests(unittest.TestCase):
    def test_refusals(self):
        for r in [[(0,0,0)], [(1,0,4)], [(0,1,4)], [(0,0,3)], [(0,0,8),(8,4,4)], [(60,0,8)], [(0,60,8)]]:
            self.assertIsNone(plan(r,64,64))
    def test_oracle(self):
        rng=random.Random(7)
        for _ in range(1000):
            src=bytes(rng.randrange(256) for _ in range(512))
            old=bytes(rng.randrange(256) for _ in range(512))
            ranges=[(rng.randrange(0,125)*4,d*16,rng.randrange(1,5)*4) for d in rng.sample(range(32),12)]
            packed=plan(ranges,512,512)
            self.assertIsNotNone(packed)
            baseline=bytearray(old)
            result=bytearray(old)
            for s,d,n in ranges:
                baseline[d:d+n]=src[s:s+n]
            for s,d,n,_ in reversed(packed):
                for i in range(n):
                    result[(d+i)*4:(d+i+1)*4]=src[(s+i)*4:(s+i+1)*4]
            self.assertEqual(result,baseline)
if __name__ == "__main__":
    unittest.main()
