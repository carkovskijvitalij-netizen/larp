#!/usr/bin/env python3
"""Fail-closed source backport: 1.1.11 plus selected RC.3 modules and local A1/A3.
No pager or shader translator changes. Run only on the pinned source revision."""
from pathlib import Path
import subprocess, re, json

BASE = "0ef11a7f9bc6d7fec6b21563cac09da3394b3fbc"
DONOR = "e142346ef83965c3fccb651859a118b2a3f15e08"
G = "crates/larp-gpu/src/"
H = "crates/larp-hle/src/"
L = "crates/larp-loader/src/"
C = "crates/larp-core/src/"
S = "crates/larp-game/src/"
A = "apps/larp/src/"
changed = set()

def git(*args):
    return subprocess.check_output(["git", *args], encoding="utf-8")
def read(p):
    return Path(p).read_text(encoding="utf-8")
def donor(p):
    return git("show", DONOR+":"+p)
def write(p, s):
    Path(p).parent.mkdir(parents=True, exist_ok=True)
    Path(p).write_text(s, encoding="utf-8", newline="\n")
    changed.add(p)
def copy(p):
    write(p, donor(p))
def one(p, old, new, count=1):
    s=read(p)
    assert s.count(old)==count, (p, old[:180], s.count(old), count)
    write(p, s.replace(old,new))
def section(p, start, end):
    s=donor(p)
    a=s.index(start)
    return s[a:s.index(end,a)]
def before(p, anchor, text):
    one(p,anchor,text+anchor)
def after(p, anchor, text):
    one(p,anchor,anchor+text)
def hunks(p, pattern, minimum=1):
    # Select only the upstream hunks containing the named addition.
    d=git("diff","--no-ext-diff","--unified=2",BASE,DONOR,"--",p)
    hs=re.split(r"(?m)^@@ [^\n]* @@[^\n]*\n",d)[1:]
    selected=[]
    for h in hs:
        lines=h.splitlines(keepends=True)
        added="".join(l[1:] for l in lines if l.startswith("+"))
        if not re.search(pattern,added,re.M): continue
        old="".join(l[1:] for l in lines if l.startswith((" ","-")))
        new="".join(l[1:] for l in lines if l.startswith((" ","+")))
        assert old, (p,"empty hunk")
        selected.append((old,new))
    assert len(selected)>=minimum,(p,pattern,len(selected))
    for old,new in selected:
        one(p,old,new)
    print("selected",p,len(selected))

# Reserve reclamation, with stable arena indices and fence checks.
copy(G+"staging.rs")
hunks(G+"heapfeed.rs",r"pub\(crate\) fn trim_uploads")
hunks(G+"shadow.rs",r"pub\(crate\) fn trim_uploads|host_ram_ok\(" ,2)
hunks(G+"host.rs",r"fn host_ram_floor_mb|crate::shadow::trim_uploads",2)
# A1: aggregate consecutive staging references; keep original submission order.
p=G+"staging.rs"
one(p,"    pub(crate) fn taken(&mut self, arena: Option<usize>, number: u64) {\n",
"    pub(crate) fn taken(&mut self, arena: Option<usize>, number: u64) {\n        self.taken_many(arena, 1, number);\n    }\n\n    pub(crate) fn taken_many(&mut self, arena: Option<usize>, pieces: u32, number: u64) {\n")
one(p,"usage.waiting = usage.waiting.saturating_sub(1);","usage.waiting = usage.waiting.saturating_sub(pieces);")
# Idle spare trimming under RAM pressure, never the current or in-flight arena.
one(p,"fn expired(&mut self, finished: u64, now: u64) -> bool {","fn expired(&mut self, finished: u64, now: u64) -> bool {")
one(p,"now.saturating_sub(*self.idle_since.get_or_insert(now)) >= IDLE_MS",
"now.saturating_sub(*self.idle_since.get_or_insert(now)) >= IDLE_MS")
p=G+"heapfeed.rs"
after(p,"    queued: Vec<Queued>,\n","    spare_queued: Vec<Queued>,\n")
after(p,"    queued: Vec::new(),\n","    spare_queued: Vec::new(),\n")
before(p,"/// Drains queued fed-heap copies",'''// Local A1: bookkeeping only; no upload is omitted or reordered.
const SPARE_QUEUED_MAX_BYTES: usize = 1 << 20;
static BATCH_CUTS: AtomicU64 = AtomicU64::new(0);
static BATCH_GROUPS: AtomicU64 = AtomicU64::new(0);

fn visit_batches<I: IntoIterator<Item=Option<usize>>>(items: I, mut f: impl FnMut(Option<usize>, u32)) {
    let mut current = None;
    let mut count = 0u32;
    for arena in items {
        if count != 0 && (current != arena || count == u32::MAX) {
            f(current, count);
            count = 0;
        }
        current = arena;
        count += 1;
    }
    if count != 0 { f(current, count); }
}

fn drain_queued(feed: &mut Feed, number: u64) -> Vec<Queued> {
    let spare = std::mem::take(&mut feed.spare_queued);
    let queued = std::mem::replace(&mut feed.queued, spare);
    let mut cuts = 0u64;
    let mut groups = 0u64;
    visit_batches(queued.iter().map(|q| q.arena), |arena, n| {
        feed.staging.taken_many(arena, n, number);
        if arena.is_some() { cuts += u64::from(n); groups += 1; }
    });
    BATCH_CUTS.fetch_add(cuts, Ordering::Relaxed);
    BATCH_GROUPS.fetch_add(groups, Ordering::Relaxed);
    queued
}

pub(crate) fn recycle_queued(queued: Vec<Queued>) {
    debug_assert!(queued.is_empty());
    if queued.capacity().saturating_mul(std::mem::size_of::<Queued>()) > SPARE_QUEUED_MAX_BYTES { return; }
    if let Ok(mut feed) = FEED.try_lock() && queued.capacity() > feed.spare_queued.capacity() {
        feed.spare_queued = queued;
    }
}

#[cfg(test)]
#[test]
fn local_a1_preserves_arena_counts_and_order() {
    let mut result = Vec::new();
    visit_batches([Some(0), Some(0), None, Some(1), Some(1), Some(0)], |a,n| result.push((a,n)));
    assert_eq!(result, [(Some(0),2),(None,1),(Some(1),2),(Some(0),1)]);
}

''')
one(p,"        let queued = std::mem::take(&mut feed.queued);\n        for q in &queued {\n            feed.staging.taken(q.arena, number);\n        }",
"        let queued = drain_queued(&mut feed, number);",2)
one(p,"pub(crate) fn send(host: &crate::host::Host, number: u64) {\n    let (queued, buffer)",
"pub(crate) fn send(host: &crate::host::Host, number: u64) {\n    let (mut queued, buffer)")
one(p,"    for q in queued {\n        if q.arena.is_none() {\n            crate::host::retire(q.buffer);\n        }\n    }\n}",
"    for q in queued.drain(..) {\n        if q.arena.is_none() {\n            crate::host::retire(q.buffer);\n        }\n    }\n    recycle_queued(queued);\n}")
after(p,"pub(crate) fn report(frames: f64) {\n",'''    let cuts = BATCH_CUTS.swap(0, Ordering::Relaxed);
    let groups = BATCH_GROUPS.swap(0, Ordering::Relaxed);
    if cuts != 0 && frames > 0.0 {
        tracing::info!("local A1: arena bookkeeping per frame: {:.1} original cuts, {:.1} batch updates", cuts as f64 / frames, groups as f64 / frames);
    }
''')
p=G+"host.rs"
one(p,"            if let Some((queued, _buffer)) = heap {\n                for q in queued {","            if let Some((mut queued, _buffer)) = heap {\n                for q in queued.drain(..) {")
one(p,"                        retired_up.push(q.buffer);\n                    }\n                }\n            }","                        retired_up.push(q.buffer);\n                    }\n                }\n                crate::heapfeed::recycle_queued(queued);\n            }")

# Residency: priorities, not a changed stream budget or a larger alias pool.
copy(G+"residency.rs")
after(G+"lib.rs","mod shadow;\n","mod residency;\nmod sessionwatch;\n")
hunks(G+"resource.rs",r"crate::residency::",3)
hunks(G+"poolheap.rs",r"crate::residency::alias_pool")
hunks(G+"host.rs",r"crate::residency::set_",7)
after(G+"heaps.rs","    crate::hostmem::heap_of_pieces(kind.place(), HEAP);\n",'''    crate::residency::set_heap(device, &heap, if kind == Kind::Card { crate::residency::Priority::Critical } else { crate::residency::Priority::Low });
''')
for f in ["mvfg.rs","sharpen.rs","dlssfg.rs"]:
    hunks(G+f,r"crate::residency::set_resource")

# Texture format conversion only, including upstream differential tests.
copy("crates/larp-formats/src/texture.rs")
copy("crates/larp-formats/tests/detile_bench.rs")

# Range allocator: exact build guard, original checked prologue, recursive lock.
hunks(S+"hooks.rs",r"pub struct RangeAllocator|pub range_allocator:|range_allocator: Some",3)
hunks(A+"hooks.rs",r"pub fn range_allocator")
after(A+"run.rs","    crate::hooks::capacities(&hash, image.base());\n","    crate::hooks::range_allocator(&hash, image.base());\n")

# Session Watch + commit charge, using 1.1.11's existing host accessor.
copy(G+"sessionwatch.rs")
one(G+"sessionwatch.rs","crate::host::host_if_initialized()","crate::host::host()")
one(G+"host.rs",'#[cfg(feature = "diagnostics")]\npub(crate) fn private_bytes()', 'pub(crate) fn private_bytes()')
before(G+"host.rs","/// The process's private memory that is in the PC's physical memory",section(G+"host.rs","/// The system's commit charge and its limit","/// The process's private memory that is in the PC's physical memory"))
after(G+"host.rs","        crate::hostmem::second();\n",'''        crate::sessionwatch::second(elapsed.as_secs_f64(), fps, gpu, draws);
        if self.logged.elapsed() >= std::time::Duration::from_secs(5) {
            tracing::info!("local session memory{}", commit_fields(private_bytes(), system_commit()));
        }
''')

# FOV, post-processing and weather: use upstream guarded hooks; retain old GPU
# settings, old shader translator and old graphics-preset behaviour.
for f in ["fov.rs","screenfx.rs","weather.rs"]:
    copy(H+f)
after(H+"lib.rs","pub mod firstperson;\n","pub mod fov;\npub mod screenfx;\npub mod weather;\n")
before(H+"vehicle.rs","/// Where the local player sits:",section(H+"vehicle.rs","/// Lets [`seat`]","/// Where the local player sits:"))
p=S+"settings.rs"
after(p,"    FirstPerson,\n",section(p,"    /// The title's vignette","    /// Display language for"))
after(p,'            Target::FirstPerson => Some("off"),\n', '''            Target::Vignette | Target::FilmGrain | Target::LensFlares => Some("on"),
            Target::Fov(_) => Some("the title's own"),
            Target::WeatherFix => Some("off"),
''')
after(p,"            | Target::FirstPerson\n","            | Target::Vignette | Target::FilmGrain | Target::LensFlares | Target::Fov(_) | Target::WeatherFix\n")
before(p,"/// A size as one number",section(p,"/// The gameplay views","/// A size as one number"))
before(p,"const fn field(",section(p,"/// Horizontal degrees at 16:9;","const fn field("))
before(p,'    Setting {\n        key: "scaling_mode",',section(p,'    fov("fov_third_on_foot"','    Setting {\n        key: "scaling_mode",'))
p=H+"settings.rs"
one(p,"Target::HudPlacement | Target::HudScale | Target::Reflex =>","Target::HudPlacement | Target::HudScale | Target::Reflex | Target::Fov(_) =>")
one(p,"Target::NvapiCvv => match text.trim().to_ascii_lowercase().as_str() {","Target::NvapiCvv | Target::Vignette | Target::FilmGrain | Target::LensFlares | Target::WeatherFix => match text.trim().to_ascii_lowercase().as_str() {")
after(p,"        Target::FirstPerson => crate::firstperson::set(value == Some(1.0)),\n",'''        Target::Vignette => crate::screenfx::set(crate::screenfx::Effect::Vignette, value == Some(0.0)),
        Target::FilmGrain => crate::screenfx::set(crate::screenfx::Effect::FilmGrain, value == Some(0.0)),
        Target::LensFlares => crate::screenfx::set(crate::screenfx::Effect::LensFlares, value == Some(0.0)),
        Target::Fov(view) => crate::fov::set(view, value.map(|v| v as f32)),
        Target::WeatherFix => crate::weather::set(value.map(|v| v >= 0.5)),
''')
one(p,"        Target::Language | Target::FirstPerson | Target::Field { .. } | Target::OutputSize { .. } => String::new(),",'''        Target::WeatherFix => crate::weather::status(),
        Target::Language | Target::FirstPerson | Target::Vignette | Target::FilmGrain | Target::LensFlares | Target::Fov(_) | Target::Field { .. } | Target::OutputSize { .. } => String::new(),''')
one(p,"            | Target::FirstPerson\n            | Target::Language","            | Target::FirstPerson | Target::Vignette | Target::FilmGrain | Target::LensFlares | Target::Fov(_) | Target::WeatherFix\n            | Target::Language",2)
after(A+"run.rs","    crate::hooks::first_person(&hash, image.base());\n",'''    // These upstream hooks check the mapped build before touching its code.
    unsafe { larp_hle::screenfx::install(&hash, image.base()) };
    unsafe { larp_hle::fov::install(&hash, image.base()) };
    unsafe { larp_hle::weather::install(&hash, image.base(), image.info().size_of_image as usize) };
''')
before(H+"modules/xgamesave.rs","        // The old version is garbage now;","        crate::weather::saved(&self.name);\n")

# Extended DualSense: upstream HID, trigger effects, haptics, rumble and touchpad.
for f in ["haptics.rs","playstation.rs","ps5_trigger.rs","touchpad.rs"]:
    copy(H+"modules/gameinput/"+f)
for f in ["ps5_rumble.rs","vehicle_notch.rs"]:
    copy(L+f)
p=L+"lib.rs"
write(p,read(p)+"\npub mod ps5_rumble;\npub mod vehicle_notch;\n")
copy(C+"switch.rs")
# The donor switch helper logs invalid values via tracing.
before("crates/larp-core/Cargo.toml","tracing-subscriber.workspace = true","tracing.workspace = true\n")
p="Cargo.lock"
s=read(p); a=s.index('name = "larp-core"'); b=s.index("[[package]]",a)
chunk=s[a:b]; assert '"tracing-subscriber",' in chunk and '"tracing",' not in chunk
write(p,s[:a]+chunk.replace('"tracing-subscriber",','"tracing",\n "tracing-subscriber",')+s[b:])
after(C+"lib.rs","pub mod i18n;\n","pub mod switch;\n")
before(H+"runtime.rs","/// Original file of each title image",section(H+"runtime.rs","/// The `SizeOfImage`","/// Original file of each title image"))
# Map touchpad support (do not replace the existing mouse/keyboard driver).
copy(H+"mapmouse.rs")
# Preserve the old HUD implementation: RC.3's experimental virtual HUD
# hook is irrelevant to touchpad navigation and has no counterpart in 1.1.11.
one(H+"mapmouse.rs", section(H+"mapmouse.rs", "    if larp_gpu::hud_layout::virtual_hud()", "    BASE.store(base, Ordering::Release);"), "")
# Keep the old abort behaviour; new map code adds a contextual error.
one(H+"mapmouse.rs",'crate::hook_return_lost("the map camera hook (mapmouse)");','{ tracing::error!("map camera hook lost its return address"); std::process::abort(); }')
p=H+"modules/gameinput.rs"
hunks(p,r"mod haptics|pub fn set_dualsense_lightbar|pub fn shutdown|playstation::hooks_enabled|playstation::pads_into|pub\(super\) fn stop_xinput_rumble",5)
# Reuse the donor's actual touchpad capability query instead of disabling it.
before(H+"modules/gameinput.rs", "/// Stops rumble and releases DualSense adaptive trigger resistance", section(H+"modules/gameinput.rs", "/// Whether PlayStation capacitive touchpad world-map navigation", "/// Stops rumble and releases DualSense adaptive trigger resistance"))
# Keep old input menu handling. Add release of hardware effects on the normal exit.
after(A+"run.rs",'    println!("title exited with {code}");\n',"    larp_hle::modules::gameinput::shutdown();\n")
p="crates/larp-hle/Cargo.toml"
before(p,"windows-sys = {",'''windows = { workspace = true, features = [
    "Win32_Foundation", "Win32_Media_Audio", "Win32_System_Com",
    "Win32_System_Com_StructuredStorage", "Win32_System_Variant",
    "Win32_UI_Shell", "Win32_UI_Shell_Common", "Win32_UI_Shell_PropertiesSystem",
] }
''')
# Update only the HLE dependency edge in lockfile (windows already pinned).
p="Cargo.lock"
s=read(p); a=s.index('name = "larp-hle"'); b=s.index("[[package]]",a)
chunk=s[a:b]; assert '"windows-sys",' in chunk and '"windows",' not in chunk
write(p,s[:a]+chunk.replace('"windows-sys",','"windows",\n "windows-sys",')+s[b:])

# The F10 menu gains the requested options within the original layout.
p=H+"settings/extra.rs"
one(p,'    Start { key: "ds_triggers", store: Store::Menu, values: OFF_ON, first: Some("LARP_DS_TRIGGERS") },\n',section(p,'    Start {\n        key: "ds_triggers",','    Start { key: "mfg_unlocker",'))
before(p,'    println!("settings       menu: {} at the next start -> {}", o.key, name(o.values[to].1));',section(p,'    if o.key == "ds_trigger_strength" {','    println!("settings       menu: {} at the next start -> {}", o.key, name(o.values[to].1));'))
p=H+"settings/look.rs"
after(p,'            ("look.section.image", &["gamma", "exposure"]),\n', '''            ("look.section.effects", &["vignette", "film_grain", "lens_flares"]),
            ("look.section.fov", &["fov_third_on_foot", "fov_third_vehicle", "fov_first_on_foot", "fov_first_vehicle"]),
            ("look.section.weather", &["weather_fix"]),
''')
one(p,'&["+prompts", "+ds_triggers"]','&["+prompts", "+ds_triggers", "+ds_trigger_strength", "+ds_lightbar", "+ds_haptics", "+haptics_gain"]')
p=A+"run.rs"
one(p,"fn(&str) -> Option<&'static str>); 8]","fn(&str) -> Option<&'static str>); 12]")
one(p,'        ("ds_triggers", "LARP_DS_TRIGGERS", |v| (v == "1").then_some("1")),', '''        ("ds_triggers", "LARP_DS_TRIGGERS", |v| match v { "1" => Some("1"), "0" => Some("0"), _ => None }),
        ("ds_trigger_strength", "LARP_DS_TRIGGER_STRENGTH", |v| match v { "medium" => Some("medium"), "weak" => Some("weak"), "off" => Some("off"), _ => None }),
        ("ds_lightbar", "LARP_DS_LIGHTBAR", |v| match v { "off"=>Some("off"), "blue"=>Some("blue"), "red"=>Some("red"), "amber"=>Some("amber"), "magenta"=>Some("magenta"), "white"=>Some("white"), _=>None }),
        ("ds_haptics", "LARP_DS_HAPTICS", |v| match v { "1"=>Some("1"), "0"=>Some("0"), _=>None }),
        ("haptics_gain", "LARP_HAPTICS_GAIN_DB", |v| match v { "0"=>Some("0"), "4"=>Some("4"), "6"=>Some("6"), "10"=>Some("10"), "12"=>Some("12"), "14"=>Some("14"), _=>None }),''')
# Merge only localization keys of the new controls, keep all old translations.
for f in Path("locales").glob("*.json"):
    p=str(f).replace("\\","/")
    old=json.loads(read(p)); new=json.loads(donor(p))
    if not isinstance(old,dict) or not isinstance(new,dict): continue
    for k,v in new.items():
        if any(x in k.lower() for x in ("fov","vignette","film_grain","lens_flare","weather","lightbar","haptics","trigger_strength","intensity","section.effects")):
            old.setdefault(k,v)
    write(p,json.dumps(old,ensure_ascii=False,indent=2)+"\n")

# Source-level invariant: preserve pager, shader code, shader replacements.
protected = ["crates/larp-gpu/src/pager.rs", "crates/larp-shader", "shaders"]
assert not git("diff",BASE,"--",*protected).strip(), "protected code changed"
print("Backport source files:", len(changed))
print("\n".join(sorted(changed)))
