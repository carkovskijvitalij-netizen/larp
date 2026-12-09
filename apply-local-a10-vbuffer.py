from pathlib import Path
import re
p=Path("shaders/replace/6d7fe7745ab9c6d8.compute.hlsl")
s=p.read_text(encoding="utf-8")
assert "[WaveSize(32)]" in s and "[numthreads(32, 1, 1)]" in s
old="countbits((WaveGetLaneIndex() >= 32u) ? 4294967295u : ((1u << (WaveGetLaneIndex() & 31u)) - 1u))"
assert s.count(old)==7, s.count(old)
s=s.replace(old,"WaveGetLaneIndex()")
for n in ("_29460","_29510"):
 old=f"countbits(WaveActiveBallot(0u != {n}).x) != 0u"
 assert s.count(old)==1
 s=s.replace(old,f"WaveActiveAnyTrue(0u != {n})")
p.write_text(s,encoding="utf-8",newline="\n")
print("A10-S: eliminate seven lane-index popcounts and two ballot popcounts, full Wave32 only")
