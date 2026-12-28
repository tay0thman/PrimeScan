// Finds long thin things of any section in blocks of sorted points, with the
// same steps as in lines.rs: from a point, the direction with points all along
// it is followed for as long as it goes on. What goes along with it on all of
// its length is its section.

struct Job {
    blocks: u32,
    n: u32,
    cells: u32,
    space: u32,
    candidates: u32,
    strands: u32,
    // Lowest place in a block, and the edge of a cell.
    lo: f32,
    cell: f32,
    // One of the two level directions of the building.
    main: vec2<f32>,
    pad0: u32,
    pad1: u32,
}

// One pass over the points.
struct Pass {
    // Least length of a strand.
    least: f32,
    // Every one of so many points is tried, and which of them.
    skip: u32,
    turn: u32,
    // Cells along the edge of the places that share one candidate.
    size: u32,
}

struct Candidate {
    // On the line, next to the point it was found from.
    p: vec3<f32>,
    from_: f32,
    d: vec3<f32>,
    to: f32,
    point: u32,
    block: u32,
    // 0 waiting, 1 to be looked at now, 2 done
    state: u32,
    pad: u32,
}

struct Strand {
    start: vec3<f32>,
    covered: f32,
    end: vec3<f32>,
    clutter: f32,
    size: vec2<f32>,
    points: u32,
    block: u32,
}

struct Counts {
    points: atomic<u32>,
    candidates: atomic<u32>,
    chosen: atomic<u32>,
    strands: atomic<u32>,
    lost: atomic<u32>,
    looked: atomic<u32>,
    // Candidates nobody looked at.
    left: atomic<u32>,
    pad: u32,
}

@group(0) @binding(0) var<uniform> job: Job;
@group(0) @binding(1) var<storage, read> first: array<u32>;
@group(0) @binding(2) var<storage, read> points: array<vec4<u32>>;
@group(0) @binding(3) var<storage, read_write> counts: Counts;
// Points on something that was found, or inside of a surface.
@group(0) @binding(4) var<storage, read_write> used: array<atomic<u32>>;
// Points that need not be tried in this pass.
@group(0) @binding(5) var<storage, read_write> tried: array<atomic<u32>>;
// How far a line through a point can go. It only gets shorter.
@group(0) @binding(6) var<storage, read_write> reach_: array<f32>;
@group(0) @binding(7) var<storage, read_write> list: array<u32>;
@group(0) @binding(8) var<storage, read_write> candidates: array<Candidate>;
@group(0) @binding(9) var<storage, read_write> places: array<atomic<u32>>;
@group(0) @binding(10) var<storage, read_write> strands: array<Strand>;
@group(0) @binding(11) var<storage, read_write> starts: array<vec4<u32>, 3>;
// What was used before this wave. Those that are looked at together must not
// see each other's marks, or every run would end differently.
@group(0) @binding(12) var<storage, read> marks: array<u32>;
@group(1) @binding(0) var<uniform> now: Pass;

// Half the size of the largest section, for most things and for trays.
const NARROW: f32 = 0.2;
const WIDE: f32 = 0.55;
// Points this close to a line are on it, at first.
const TUBE: f32 = 0.022;
const STEP: f32 = 0.02;

fn at(i: u32) -> vec3<f32> {
    return bitcast<vec3<f32>>(points[i].xyz);
}

fn is_free(i: u32) -> bool {
    return ((marks[i / 32u] >> (i % 32u)) & 1u) == 0u;
}

// Which block a point is in.
fn block_of(i: u32) -> u32 {
    var lo = 0u;
    var hi = job.blocks;
    while hi - lo > 1u {
        let mid = (lo + hi) / 2u;
        if first[mid * job.cells] <= i {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    return lo;
}

fn cell_in(p: vec3<f32>) -> vec3<u32> {
    let c = vec3<i32>(floor((p - job.lo) / job.cell));
    return vec3<u32>(clamp(c, vec3<i32>(0), vec3<i32>(i32(job.n) - 1)));
}

// ---------------------------------------------------------------------------
// The inner parts of flat surfaces are no thin things.

@compute @workgroup_size(1)
fn start_points() {
    let n = min(first[job.blocks * job.cells], job.space);
    atomicStore(&counts.points, n);
    starts[0] = groups((n + 63u) / 64u);
}

@compute @workgroup_size(64)
fn drop_surfaces(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let i = (w.x + w.y * 65535u) * 64u + l;
    if i >= atomicLoad(&counts.points) {
        return;
    }
    reach_[i] = 100.0;
    let n = direction(points[i].w);
    if all(n == vec3<f32>(0.0)) {
        return;
    }
    const FROM: f32 = 0.065;
    const TO: f32 = 0.105;
    let p = at(i);
    let hint = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 0.0, 1.0), abs(n.z) < 0.9);
    let a = normalize(cross(n, hint));
    let b = cross(a, n);
    let base = block_of(i) * job.cells;
    let lo = cell_in(p - TO);
    let hi = cell_in(p + TO);
    let half = 0.8661 * job.cell;
    var sides = 0u;
    var on = 0u;
    var off = 0u;
    for (var x = lo.x; x <= hi.x; x++) {
        for (var y = lo.y; y <= hi.y; y++) {
            for (var z = lo.z; z <= hi.z; z++) {
                let m = (vec3<f32>(vec3<u32>(x, y, z)) + 0.5) * job.cell + job.lo - p;
                if abs(dot(m, n)) > 0.02 + half {
                    continue;
                }
                let cell = base + (x * job.n + y) * job.n + z;
                let end = min(first[cell + 1u], job.space);
                for (var j = first[cell]; j < end; j++) {
                    let d = at(j) - p;
                    let h = abs(dot(d, n));
                    let u = dot(d, a);
                    let v = dot(d, b);
                    let r = u * u + v * v;
                    if r > TO * TO || h > 0.02 {
                        continue;
                    }
                    if h > 0.0055 {
                        off += 1u;
                        continue;
                    }
                    on += 1u;
                    if r > FROM * FROM {
                        // Eighths of the circle, without its angle.
                        let k = u32(u < 0.0) + 2u * u32(v < 0.0) + 4u * u32(abs(u) < abs(v));
                        sides |= 1u << k;
                    }
                }
            }
        }
    }
    if sides == 255u && on > 8u * off {
        atomicOr(&used[i / 32u], 1u << (i % 32u));
    }
}

// ---------------------------------------------------------------------------
// Which points are tried in this round.

@compute @workgroup_size(64)
fn select_points(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let i = (w.x + w.y * 65535u) * 64u + l;
    if i >= atomicLoad(&counts.points) || i % now.skip != now.turn {
        return;
    }
    let bit = 1u << (i % 32u);
    if ((atomicLoad(&used[i / 32u]) | atomicLoad(&tried[i / 32u])) & bit) != 0u
        || reach_[i] < 0.8 * now.least
    {
        return;
    }
    // Only from inside of the tile: the neighbors find the others.
    if any(at(i) < vec3<f32>(-0.05)) || any(at(i) > vec3<f32>(4.05)) {
        return;
    }
    let to = atomicAdd(&counts.looked, 1u);
    if to < arrayLength(&list) {
        list[to] = i;
    }
}

@compute @workgroup_size(1)
fn start_round() {
    atomicStore(&counts.looked, 0u);
    atomicStore(&counts.candidates, 0u);
}

@compute @workgroup_size(1)
fn start_tracks() {
    starts[1] = groups(min(atomicLoad(&counts.looked), arrayLength(&list)));
}

@compute @workgroup_size(1)
fn start_wave() {
    let n = min(atomicLoad(&counts.candidates), job.candidates);
    starts[1] = groups((n + 63u) / 64u);
    atomicStore(&counts.chosen, 0u);
}

@compute @workgroup_size(1)
fn start_sections() {
    starts[2] = groups(atomicLoad(&counts.chosen));
}

// ---------------------------------------------------------------------------
// Following a line.

const CREW: u32 = 64u;
const NEAR: u32 = 512u;
const FAR: f32 = 0.16;
const HALF: u32 = 8u;
const GAP: u32 = 5u;
const MORE: f32 = 0.3;
// Steps of 2 cm along the longest line: 10 m.
const WORDS: u32 = 16u;
const FINE: f32 = 1048576.0;

struct Track {
    p: vec3<f32>,
    d: vec3<f32>,
    from_: f32,
    to: f32,
}

var<workgroup> around: array<vec4<f32>, NEAR>;
var<workgroup> filled: u32;
var<workgroup> best_key: atomic<u32>;
var<workgroup> track: Track;
var<workgroup> beginning: vec3<f32>;
var<workgroup> go_on: u32;
var<workgroup> ok: u32;
var<workgroup> seen: array<atomic<u32>, WORDS>;
var<workgroup> next_: vec2<f32>;
// Number, place along, place across, and their products.
var<workgroup> sums: array<atomic<i32>, 9>;

var<private> own: array<i32, 9>;

// Points around the start: slot k gets the point k * step of all rows.
fn collect(p: vec3<f32>, base: u32, l: u32) {
    let lo = cell_in(p - FAR);
    let hi = cell_in(p + FAR);
    var total = 0u;
    for (var x = lo.x; x <= hi.x; x++) {
        for (var y = lo.y; y <= hi.y; y++) {
            let row = base + (x * job.n + y) * job.n;
            total += first[row + hi.z + 1u] - first[row + lo.z];
        }
    }
    let step = max((total + NEAR - 1u) / NEAR, 1u);
    if l == 0u {
        filled = min((total + step - 1u) / step, NEAR);
    }
    var k = l;
    var before = 0u;
    for (var x = lo.x; x <= hi.x; x++) {
        for (var y = lo.y; y <= hi.y; y++) {
            let row = base + (x * job.n + y) * job.n;
            let from_ = first[row + lo.z];
            let size = first[row + hi.z + 1u] - from_;
            while k < NEAR && k * step < before + size {
                let i = min(from_ + k * step - before, job.space - 1u);
                let d = at(i) - p;
                around[k] = vec4<f32>(d, select(0.0, 1.0, dot(d, d) < FAR * FAR && is_free(i)));
                k += CREW;
            }
            before += size;
        }
    }
}

// Direction in which most of the way has points on both sides.
fn choose_direction(seed: u32, l: u32) {
    let n = workgroupUniformLoad(&filled);
    var s = random(seed + l * 7919u);
    var d = vec3<f32>(0.0);
    for (var t = 0u; t < 8u && n > 0u; t++) {
        let q = around[s % n];
        let long = length(q.xyz);
        if q.w > 0.0 && long > 0.7 * FAR {
            d = q.xyz / long;
            break;
        }
        s = random(s + 1u);
    }
    var score = 0.0;
    if any(d != vec3<f32>(0.0)) {
        var bins = 0u;
        var off = 0.0;
        var count = 0.0;
        for (var k = 0u; k < n; k++) {
            let q = around[k];
            let t = dot(q.xyz, d);
            let o = q.xyz - d * t;
            let o2 = dot(o, o);
            if q.w > 0.0 && o2 < 0.015 * 0.015 {
                bins |= 1u << min(u32(max((t / FAR + 1.0) * f32(HALF), 0.0)), 2u * HALF - 1u);
                off += o2;
                count += 1.0;
            }
        }
        let a = countOneBits(bins & 0xffu);
        let b = countOneBits(bins >> 8u);
        // At the end of a line, one side is enough.
        if max(a, b) >= 7u && min(a, b) >= 5u || max(a, b) == 8u {
            score = f32(a + b) - 3e4 * off / max(count, 1.0);
        }
    }
    let key = select(0u, (u32(max(score, 0.001) * 1.0e6) << 6u) | l, score != 0.0);
    atomicMax(&best_key, key);
    workgroupBarrier();
    if key != 0u && atomicLoad(&best_key) == key {
        track.d = d;
        beginning = d;
        ok = 1u;
    }
    workgroupBarrier();
}

fn clear_seen(l: u32) {
    if l < WORDS {
        atomicStore(&seen[l], 0u);
    }
    if l < 9u {
        atomicStore(&sums[l], 0);
    }
    for (var i = 0u; i < 9u; i++) {
        own[i] = 0;
    }
}

const MARK: u32 = 0u;
const FIT: u32 = 1u;
const TRIED: u32 = 2u;

// Free points close to the line between two places on it.
fn along(kind: u32, base: u32, from_: f32, to: f32, a: f32, b: f32, reach: f32, l: u32) {
    let t = track;
    let parts = u32(max(ceil((to - from_) / 0.2), 1.0));
    let step = (to - from_) / f32(parts);
    let wide = reach * sqrt(max(vec3<f32>(1.0) - t.d * t.d, vec3<f32>(0.0)));
    let size = vec3<u32>(ceil((abs(t.d) * step + 2.0 * wide) / job.cell)) + 1u;
    let box_ = size.x * size.y * size.z;
    let half = 0.8661 * job.cell;
    let last = i32(job.n) - 1;
    for (var item = l; item < parts * box_; item += CREW) {
        let t0 = from_ + f32(item / box_) * step;
        let t1 = from_ + f32(item / box_ + 1u) * step;
        let low = min(t.p + t.d * t0, t.p + t.d * t1) - wide;
        let turn = vec3<u32>(item / (size.y * size.z) % size.x, item / size.z % size.y, item % size.z);
        let c = vec3<i32>(floor((low - job.lo) / job.cell)) + vec3<i32>(turn);
        if any(c < vec3<i32>(0)) || any(c > vec3<i32>(last)) {
            continue;
        }
        let m = (vec3<f32>(c) + 0.5) * job.cell + job.lo - t.p;
        if length(m - t.d * dot(m, t.d)) > reach + half {
            continue;
        }
        let cell = base + (u32(c.x) * job.n + u32(c.y)) * job.n + u32(c.z);
        let end = min(first[cell + 1u], job.space);
        for (var i = first[cell]; i < end; i++) {
            let d = at(i) - t.p;
            let s = dot(d, t.d);
            let o = d - t.d * s;
            if s < t0 || s >= t1 || dot(o, o) >= reach * reach || !is_free(i) {
                continue;
            }
            if kind == MARK {
                let k = min(u32((s - from_) / STEP), WORDS * 32u - 1u);
                atomicOr(&seen[k / 32u], 1u << (k % 32u));
            } else if kind == TRIED {
                atomicOr(&tried[i / 32u], 1u << (i % 32u));
            } else if s >= a && s <= b {
                let q = s - (a + b) / 2.0;
                own[0] += 1;
                own[1] += i32(round(q * 65536.0));
                own[2] += i32(round(q * q * 65536.0));
                own[3] += i32(round(o.x * FINE));
                own[4] += i32(round(o.y * FINE));
                own[5] += i32(round(o.z * FINE));
                own[6] += i32(round(o.x * q * FINE));
                own[7] += i32(round(o.y * q * FINE));
                own[8] += i32(round(o.z * q * FINE));
            }
        }
    }
}

fn is_seen(k: u32) -> bool {
    return ((atomicLoad(&seen[k / 32u]) >> (k % 32u)) & 1u) == 1u;
}

// From `zero`, up to where the points end.
fn ends(zero: u32, bins: u32) -> vec2<u32> {
    var hi = zero;
    var none = 0u;
    for (var k = zero; k < bins && none <= GAP; k++) {
        if is_seen(k) {
            hi = k;
            none = 0u;
        } else {
            none += 1u;
        }
    }
    var lo = zero;
    none = 0u;
    for (var k = zero; k > 0u && none <= GAP; k--) {
        if is_seen(k - 1u) {
            lo = k - 1u;
            none = 0u;
        } else {
            none += 1u;
        }
    }
    return vec2<u32>(lo, hi);
}

// The line moved and turned to the points on it.
fn fitted(a: f32, b: f32) -> bool {
    let n = f32(atomicLoad(&sums[0]));
    if n < 2.0 {
        return false;
    }
    let s = f32(atomicLoad(&sums[1])) / 65536.0 / n;
    let o = vec3<f32>(
        f32(atomicLoad(&sums[3])),
        f32(atomicLoad(&sums[4])),
        f32(atomicLoad(&sums[5])),
    ) / FINE / n;
    let ss = f32(atomicLoad(&sums[2])) / 65536.0 - n * s * s;
    if ss < 1e-4 {
        return false;
    }
    let so = vec3<f32>(
        f32(atomicLoad(&sums[6])),
        f32(atomicLoad(&sums[7])),
        f32(atomicLoad(&sums[8])),
    ) / FINE - o * s * n;
    let p = track.p + track.d * (s + (a + b) / 2.0) + o;
    let d = normalize(track.d + so / ss);
    if !(length(p - track.p) < 20.0) {
        return false;
    }
    let moved = dot(track.p - p, d);
    track.p = p;
    track.d = d;
    track.from_ = a + moved;
    track.to = b + moved;
    return true;
}

// Follows the line in `track` for as long as there are points on it.
fn follow(base: u32, l: u32) {
    for (var round_ = 0u; round_ < 24u; round_++) {
        if workgroupUniformLoad(&go_on) == 0u {
            break;
        }
        clear_seen(l);
        workgroupBarrier();
        let start = track.from_ - MORE;
        let end = min(track.to + MORE, start + STEP * f32(WORDS * 32u));
        along(MARK, base, start, end, 0.0, 0.0, TUBE, l);
        workgroupBarrier();
        if l == 0u {
            let bins = u32(ceil((end - start) / STEP));
            let e = ends(min(u32(max(-start / STEP, 0.0)), bins - 1u), bins);
            next_ = vec2<f32>(start + f32(e.x) * STEP, start + f32(e.y + 1u) * STEP);
        }
        let to = workgroupUniformLoad(&next_);
        along(FIT, base, start, end, to.x, to.y, TUBE, l);
        for (var i = 0u; i < 9u; i++) {
            atomicAdd(&sums[i], own[i]);
        }
        workgroupBarrier();
        if l == 0u {
            let grown = max(track.from_ - to.x, to.y - track.to);
            if !fitted(to.x, to.y) || dot(track.d, beginning) < 0.95 {
                // A surface, or a bend.
                ok = 0u;
                go_on = 0u;
            } else if grown < STEP / 2.0 {
                go_on = 0u;
            }
        }
    }
}

@compute @workgroup_size(CREW)
fn find_tracks(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let k = w.x + w.y * 65535u;
    let i = list[k];
    let base = block_of(i) * job.cells;
    if l == 0u {
        go_on = u32(k < atomicLoad(&counts.looked));
    }
    if workgroupUniformLoad(&go_on) == 0u {
        return;
    }
    let p = at(i);
    collect(p, base, l);
    workgroupBarrier();
    choose_direction(i, l);
    if workgroupUniformLoad(&ok) == 0u {
        if l == 0u {
            reach_[i] = 0.0;
        }
        return;
    }
    if l == 0u {
        track.p = p;
        track.from_ = -FAR;
        track.to = FAR;
    }
    workgroupBarrier();
    follow(base, l);
    if l == 0u {
        let long = select(0.0, track.to - track.from_, ok == 1u);
        reach_[i] = long;
        if long >= 0.8 * now.least {
            let to = atomicAdd(&counts.candidates, 1u);
            if to < job.candidates {
                let s = dot(p - track.p, track.d);
                let q = track.p + track.d * s;
                candidates[to] = Candidate(
                    q, track.from_ - s, track.d, track.to - s, i, base / job.cells, 0u, 0u,
                );
            } else {
                atomicAdd(&counts.lost, 1u);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Where lines are close together only the longest one goes ahead, as if they
// were looked at one after the other.

fn place_of(block: u32, p: vec3<f32>) -> u32 {
    let size = now.size;
    let along_ = (job.n + size - 1u) / size;
    let c = cell_in(p) / size;
    return ((block * along_ + c.x) * along_ + c.y) * along_ + c.z;
}

// Of those that are about as long, one that goes in a direction of the
// building: on something flat, others go across at an angle. Of two that are
// the same in that, any one, but always the same.
fn key_of(g: u32) -> u32 {
    let c = candidates[g];
    let on = max(abs(dot(c.d.xy, job.main)), abs(dot(c.d.xy, vec2<f32>(-job.main.y, job.main.x))));
    let on_ = max(on, abs(c.d.z));
    let off = sqrt(max(1.0 - on_ * on_, 0.0));
    let straight = 15u - min(u32(off / 0.004), 15u);
    let long = u32(min(c.to - c.from_, 12.7) * 5.0);
    return (long << 26u) | (straight << 22u) | (random(c.point) >> 10u);
}

@compute @workgroup_size(64)
fn compete(@builtin(workgroup_id) w: vec3<u32>, @builtin(local_invocation_index) l: u32) {
    let g = (w.x + w.y * 65535u) * 64u + l;
    if g >= min(atomicLoad(&counts.candidates), job.candidates) || candidates[g].state != 0u {
        return;
    }
    let c = candidates[g];
    let key = key_of(g);
    let step = 0.7 * f32(now.size) * job.cell;
    let n = u32(ceil((c.to - c.from_) / step));
    var last = NONE;
    for (var k = 0u; k <= n; k++) {
        let place = place_of(c.block, c.p + c.d * min(c.from_ + f32(k) * step, c.to));
        if place != last {
            atomicMax(&places[place], key);
        }
        last = place;
    }
}

@compute @workgroup_size(64)
fn choose(@builtin(workgroup_id) w: vec3<u32>, @builtin(local_invocation_index) l: u32) {
    let g = (w.x + w.y * 65535u) * 64u + l;
    if g >= min(atomicLoad(&counts.candidates), job.candidates) || candidates[g].state != 0u {
        return;
    }
    let c = candidates[g];
    let key = key_of(g);
    let step = 0.7 * f32(now.size) * job.cell;
    let n = u32(ceil((c.to - c.from_) / step));
    let side = across_line(c.d);
    let up = cross(c.d, side);
    for (var k = 0u; k <= n; k++) {
        let p = c.p + c.d * min(c.from_ + f32(k) * step, c.to);
        for (var a = -1; a <= 1; a++) {
            for (var b = -1; b <= 1; b++) {
                let q = p + (side * f32(a) + up * f32(b)) * 0.06;
                if atomicLoad(&places[place_of(c.block, q)]) > key {
                    return;
                }
            }
        }
    }
    candidates[g].state = 1u;
    let to = atomicAdd(&counts.chosen, 1u);
    list[to] = g;
}

@compute @workgroup_size(64)
fn settle(@builtin(workgroup_id) w: vec3<u32>, @builtin(local_invocation_index) l: u32) {
    let g = (w.x + w.y * 65535u) * 64u + l;
    if g >= min(atomicLoad(&counts.candidates), job.candidates) {
        return;
    }
    let i = candidates[g].point;
    let gone = atomicLoad(&used[i / 32u]) | atomicLoad(&tried[i / 32u]);
    if candidates[g].state != 0u || ((gone >> (i % 32u)) & 1u) == 1u {
        candidates[g].state = 2u;
    } else if now.size == 3u {
        atomicAdd(&counts.left, 1u);
    }
}

// ---------------------------------------------------------------------------
// What goes along with a line, and how large it is across.

const FINES: u32 = 40u;
const LEVELS: u32 = 256u;
const PIECES: u32 = 100u;

// For each cell of the section, the steps along the line with points in it.
var<workgroup> steps: array<atomic<u32>, 6400>;
var<workgroup> on_line: array<atomic<u32>, 4>;
var<workgroup> lasting: array<atomic<u32>, 50>;
var<workgroup> mine: array<atomic<u32>, 50>;
var<workgroup> level: array<atomic<u32>, 512>;
var<workgroup> middle: array<atomic<i32>, 500>;
var<workgroup> tally: array<atomic<u32>, 4>;
var<workgroup> range: array<f32, 4>;
var<workgroup> outcome: u32;
var<workgroup> changed: atomic<u32>;
var<workgroup> made: Strand;

const NOTHING: u32 = 1u;
const TOO_WIDE: u32 = 2u;
const FOUND: u32 = 3u;

const STEPS: u32 = 0u;
const SORT: u32 = 1u;
const KEEP: u32 = 2u;
const TAKE: u32 = 3u;

fn across_line(d: vec3<f32>) -> vec3<f32> {
    if abs(d.z) > 0.9 {
        return normalize(vec3<f32>(1.0, 0.0, 0.0) - d * d.x);
    }
    return normalize(vec3<f32>(-d.y, d.x, 0.0));
}

fn has(cell: u32) -> bool {
    return ((atomicLoad(&mine[cell / 32u]) >> (cell % 32u)) & 1u) == 1u;
}

// Goes through the points around the line.
fn through(kind: u32, base: u32, wide: f32, l: u32) {
    let t = track;
    let side = across_line(t.d);
    let up = cross(t.d, side);
    let fine = 2.0 * wide / f32(FINES);
    let step = max(0.04, (t.to - t.from_) / 127.0);
    let reach = 1.3 * wide;
    let parts = u32(max(ceil((t.to - t.from_) / 0.2), 1.0));
    let part = (t.to - t.from_) / f32(parts);
    let room = reach * sqrt(max(vec3<f32>(1.0) - t.d * t.d, vec3<f32>(0.0)));
    let size = vec3<u32>(ceil((abs(t.d) * part + 2.0 * room) / job.cell)) + 1u;
    let box_ = size.x * size.y * size.z;
    let half = 0.8661 * job.cell;
    let last = i32(job.n) - 1;
    for (var item = l; item < parts * box_; item += CREW) {
        let t0 = t.from_ + f32(item / box_) * part;
        let t1 = t.from_ + f32(item / box_ + 1u) * part;
        let low = min(t.p + t.d * t0, t.p + t.d * t1) - room;
        let turn = vec3<u32>(item / (size.y * size.z) % size.x, item / size.z % size.y, item % size.z);
        let c = vec3<i32>(floor((low - job.lo) / job.cell)) + vec3<i32>(turn);
        if any(c < vec3<i32>(0)) || any(c > vec3<i32>(last)) {
            continue;
        }
        let m = (vec3<f32>(c) + 0.5) * job.cell + job.lo - t.p;
        if abs(dot(m, side)) > wide + half || abs(dot(m, up)) > wide + half {
            continue;
        }
        let cell = base + (u32(c.x) * job.n + u32(c.y)) * job.n + u32(c.z);
        let end = min(first[cell + 1u], job.space);
        for (var i = first[cell]; i < end; i++) {
            let d = at(i) - t.p;
            let s = dot(d, t.d);
            if s < t0 || s >= t1 || !is_free(i) {
                continue;
            }
            let q = vec2<f32>(dot(d, side), dot(d, up));
            if kind == TAKE {
                // With what is right next to it, or that would be found again.
                if s >= next_.x - 0.02 && s <= next_.y + 0.02
                    && q.x > range[0] - 0.012 && q.x < range[1] + 0.012
                    && q.y > range[2] - 0.012 && q.y < range[3] + 0.012
                {
                    atomicOr(&used[i / 32u], 1u << (i % 32u));
                }
                continue;
            }
            let v = (q + wide) / fine;
            if any(v < vec2<f32>(1.0)) || any(v >= vec2<f32>(f32(FINES) - 1.0)) {
                continue;
            }
            let x = u32(v.x);
            let y = u32(v.y);
            let place = x * FINES + y;
            if kind == STEPS {
                let k = min(u32((s - t.from_) / step), 127u);
                atomicOr(&steps[4u * place + k / 32u], 1u << (k % 32u));
                if dot(q, q) < TUBE * TUBE {
                    atomicOr(&on_line[k / 32u], 1u << (k % 32u));
                }
                continue;
            }
            if !has(place) {
                if kind == SORT
                    && (has(place - FINES - 1u) || has(place - FINES) || has(place - FINES + 1u)
                        || has(place - 1u) || has(place + 1u)
                        || has(place + FINES - 1u) || has(place + FINES) || has(place + FINES + 1u))
                {
                    atomicAdd(&tally[1], 1u);
                }
                continue;
            }
            if kind == KEEP {
                atomicOr(&tried[i / 32u], 1u << (i % 32u));
                continue;
            }
            atomicAdd(&tally[0], 1u);
            let h = vec2<u32>(clamp((q / wide + 1.0) / 2.0 * f32(LEVELS), vec2(0.0), vec2(255.0)));
            atomicAdd(&level[h.x], 1u);
            atomicAdd(&level[LEVELS + h.y], 1u);
            let k = min(u32((s - t.from_) / 0.1), PIECES - 1u);
            let o = d - t.d * s;
            atomicAdd(&middle[5u * k], i32(round(o.x * 262144.0)));
            atomicAdd(&middle[5u * k + 1u], i32(round(o.y * 262144.0)));
            atomicAdd(&middle[5u * k + 2u], i32(round(o.z * 262144.0)));
            atomicAdd(&middle[5u * k + 3u], i32(round((s - t.from_ - 0.1 * f32(k)) * 262144.0)));
            atomicAdd(&middle[5u * k + 4u], 1);
            let b = min(u32((s - t.from_) / STEP), WORDS * 32u - 1u);
            atomicOr(&seen[b / 32u], 1u << (b % 32u));
        }
    }
}

// Where a share of the points lies below, along one side.
fn share_below(offset: u32, share: f32, wide: f32) -> f32 {
    let want = share * f32(atomicLoad(&tally[0]));
    var sum = 0.0;
    for (var k = 0u; k < LEVELS; k++) {
        let n = f32(atomicLoad(&level[offset + k]));
        if n > 0.0 && sum + n >= want {
            let inside = (want - sum) / n;
            return ((f32(k) + inside) / f32(LEVELS) * 2.0 - 1.0) * wide;
        }
        sum += n;
    }
    return wide;
}

// Moves the line into the middle of the section.
fn center_line() {
    var n = 0.0;
    var ms = 0.0;
    var mo = vec3<f32>(0.0);
    var ss = 0.0;
    var so = vec3<f32>(0.0);
    for (var turn = 0u; turn < 2u; turn++) {
        for (var k = 0u; k < PIECES; k++) {
            let c = f32(atomicLoad(&middle[5u * k + 4u]));
            if c == 0.0 {
                continue;
            }
            let o = vec3<f32>(
                f32(atomicLoad(&middle[5u * k])),
                f32(atomicLoad(&middle[5u * k + 1u])),
                f32(atomicLoad(&middle[5u * k + 2u])),
            ) / 262144.0 / c;
            let s = f32(atomicLoad(&middle[5u * k + 3u])) / 262144.0 / c + 0.1 * f32(k);
            if turn == 0u {
                n += 1.0;
                ms += s;
                mo += o;
            } else {
                ss += (s - ms) * (s - ms);
                so += (o - mo) * (s - ms);
            }
        }
        if turn == 0u {
            if n < 2.0 {
                return;
            }
            ms /= n;
            mo /= n;
        }
    }
    if ss < 1e-6 {
        return;
    }
    let p = track.p + track.d * (ms + track.from_) + mo;
    let d = normalize(track.d + so / ss);
    let moved = dot(track.p - p, d);
    track.p = p;
    track.d = d;
    track.from_ += moved;
    track.to += moved;
}

// The longest part without a gap, as first and last step.
fn longest() -> vec2<u32> {
    var best = vec2<u32>(0u, 0u);
    var from_ = NONE;
    var last = 0u;
    for (var k = 0u; k < WORDS * 32u; k++) {
        if !is_seen(k) {
            continue;
        }
        if from_ == NONE || k - last > 7u {
            from_ = k;
        }
        last = k;
        if last + 1u - from_ > best.y - best.x {
            best = vec2<u32>(from_, last + 1u);
        }
    }
    return best;
}

fn clear_section(l: u32) {
    for (var i = l; i < 6400u; i += CREW) {
        atomicStore(&steps[i], 0u);
    }
    for (var i = l; i < 512u; i += CREW) {
        atomicStore(&level[i], 0u);
    }
    for (var i = l; i < 500u; i += CREW) {
        atomicStore(&middle[i], 0);
    }
    if l < 50u {
        atomicStore(&lasting[l], 0u);
        atomicStore(&mine[l], 0u);
    }
    if l < 4u {
        atomicStore(&on_line[l], 0u);
        atomicStore(&tally[l], 0u);
    }
    if l < WORDS {
        atomicStore(&seen[l], 0u);
    }
}

fn section(base: u32, wide: f32, l: u32) {
    if l == 0u {
        outcome = 0u;
    }
    for (var turn = 0u; turn < 3u; turn++) {
        clear_section(l);
        workgroupBarrier();
        through(STEPS, base, wide, l);
        workgroupBarrier();
        // Cells with points on most of the length.
        var need = 0u;
        for (var i = 0u; i < 4u; i++) {
            need += countOneBits(atomicLoad(&on_line[i]));
        }
        let fine = 2.0 * wide / f32(FINES);
        for (var c = l; c < FINES * FINES; c += CREW) {
            let x = c / FINES;
            let y = c % FINES;
            if x == 0u || y == 0u || x == FINES - 1u || y == FINES - 1u {
                continue;
            }
            var self_ = 0u;
            var all_ = 0u;
            for (var i = 0u; i < 4u; i++) {
                self_ += countOneBits(atomicLoad(&steps[4u * c + i]));
            }
            if f32(self_) < 0.12 * f32(need) {
                continue;
            }
            for (var i = 0u; i < 4u; i++) {
                var together = 0u;
                for (var a = x - 1u; a <= x + 1u; a++) {
                    for (var b = y - 1u; b <= y + 1u; b++) {
                        together |= atomicLoad(&steps[4u * (a * FINES + b) + i]);
                    }
                }
                all_ += countOneBits(together);
            }
            if f32(all_) >= 0.55 * f32(need) {
                atomicOr(&lasting[c / 32u], 1u << (c % 32u));
                let m = (vec2<f32>(f32(x), f32(y)) + 0.5) * fine - wide;
                if length(m) < TUBE + fine / 2.0 {
                    atomicOr(&mine[c / 32u], 1u << (c % 32u));
                }
            }
        }
        workgroupBarrier();
        // Everything that hangs together around the line.
        for (var i = 0u; i < 60u; i++) {
            if l == 0u {
                atomicStore(&changed, 0u);
            }
            workgroupBarrier();
            for (var c = l; c < FINES * FINES; c += CREW) {
                if ((atomicLoad(&lasting[c / 32u]) >> (c % 32u)) & 1u) == 0u || has(c) {
                    continue;
                }
                if has(c - FINES - 1u) || has(c - FINES) || has(c - FINES + 1u) || has(c - 1u)
                    || has(c + 1u) || has(c + FINES - 1u) || has(c + FINES) || has(c + FINES + 1u)
                {
                    atomicOr(&mine[c / 32u], 1u << (c % 32u));
                    atomicStore(&changed, 1u);
                }
            }
            workgroupBarrier();
            if l == 0u {
                go_on = atomicLoad(&changed);
            }
            if workgroupUniformLoad(&go_on) == 0u {
                break;
            }
        }
        through(SORT, base, wide, l);
        workgroupBarrier();
        if l < 4u {
            range[l] = share_below(LEVELS * (l / 2u), select(0.03, 0.97, l % 2u == 1u), wide);
        }
        workgroupBarrier();
        if l == 0u {
            let edge = wide - 2.0 * fine;
            if atomicLoad(&tally[0]) < 8u {
                outcome = NONE;
            } else if range[0] < -edge || range[1] > edge || range[2] < -edge || range[3] > edge {
                outcome = TOO_WIDE;
            } else if turn < 2u {
                center_line();
            }
        }
        if workgroupUniformLoad(&outcome) != 0u {
            return;
        }
    }
    if l == 0u {
        // Where its points begin and end.
        let part = longest();
        let from_ = track.from_ + f32(part.x) * STEP;
        let to = track.from_ + f32(part.y) * STEP;
        next_ = vec2<f32>(from_, to);
        let long = to - from_;
        var on = 0u;
        for (var k = part.x; k < part.y; k++) {
            on += u32(is_seen(k));
        }
        let covered = f32(on) / f32(max(part.y - part.x, 1u));
        let size = vec2<f32>(range[1] - range[0], range[3] - range[2]);
        if long < now.least || long < 2.5 * max(size.x, size.y) || covered < 0.6 {
            outcome = NOTHING;
        } else {
            outcome = FOUND;
            let side = across_line(track.d);
            let up = cross(track.d, side);
            let m = track.p + side * (range[0] + range[1]) / 2.0 + up * (range[2] + range[3]) / 2.0;
            // Points do not reach the ends of their steps.
            made.start = m + track.d * (from_ + STEP / 4.0);
            made.end = m + track.d * (to - STEP / 4.0);
            made.size = size;
            made.covered = covered;
            made.points = atomicLoad(&tally[0]);
            made.clutter = f32(atomicLoad(&tally[1])) / f32(max(made.points, 1u));
        }
    }
    workgroupBarrier();
}

@compute @workgroup_size(CREW)
fn look_across(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let k = w.x + w.y * 65535u;
    let c = candidates[list[k]];
    let block = c.block;
    let base = block * job.cells;
    if l == 0u {
        go_on = u32(k < atomicLoad(&counts.chosen));
        ok = go_on;
        track = Track(c.p, c.d, -FAR, FAR);
        beginning = c.d;
    }
    if workgroupUniformLoad(&go_on) == 0u {
        return;
    }
    // Others may have taken some of its points since.
    follow(base, l);
    if l == 0u && track.to - track.from_ < 0.8 * now.least {
        ok = 0u;
    }
    if workgroupUniformLoad(&ok) == 0u {
        return;
    }
    let before = track;
    workgroupBarrier();
    section(base, NARROW, l);
    var wide = NARROW;
    // Only trays are that wide, and those are long.
    if workgroupUniformLoad(&outcome) == TOO_WIDE && now.least >= 1.0 {
        if l == 0u {
            track = before;
        }
        workgroupBarrier();
        wide = WIDE;
        section(base, WIDE, l);
    }
    let end = workgroupUniformLoad(&outcome);
    if end == FOUND {
        through(TAKE, base, wide, l);
        if l == 0u {
            let to = atomicAdd(&counts.strands, 1u);
            if to < job.strands {
                made.block = block;
                strands[to] = made;
            } else {
                atomicAdd(&counts.lost, 1u);
            }
        }
        return;
    }
    if end != NONE {
        through(KEEP, base, wide, l);
    }
    workgroupBarrier();
    if l == 0u {
        track = before;
    }
    workgroupBarrier();
    along(TRIED, base, before.from_, before.to, 0.0, 0.0, 0.015, l);
}
