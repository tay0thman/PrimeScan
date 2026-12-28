// Finds straight pieces of round pipe in blocks of sorted points. The same
// steps as in tubes.rs: a guess around every spot where the surface curves,
// then the best ones are followed first.

struct Job {
    blocks: u32,
    n: u32,
    cells: u32,
    space: u32,
    // Cells of space around the tile, and cells along the tile.
    rim: u32,
    core: u32,
    guesses: u32,
    tubes: u32,
    // Lowest place in a block, and the edge of a cell.
    lo: f32,
    cell: f32,
    pad0: f32,
    pad1: f32,
    main: array<vec4<f32>, 3>,
}

struct Guess {
    origin: vec3<f32>,
    score: f32,
    axis: vec3<f32>,
    radius: f32,
    cell: u32,
    // 0 waiting, 1 to be followed now, 2 done
    state: u32,
    // Wrong pieces it was compared with.
    compared: u32,
    pad1: u32,
}

struct Tube {
    origin: vec3<f32>,
    from_: f32,
    axis: vec3<f32>,
    to: f32,
    radius: f32,
    block: u32,
    // 1 if it is one, 0 if it looked like one at first.
    good: u32,
    cell: u32,
}

struct Counts {
    candidates: atomic<u32>,
    chosen: atomic<u32>,
    guesses: atomic<u32>,
    tubes: atomic<u32>,
    waiting: atomic<u32>,
    lost: atomic<u32>,
}

@group(0) @binding(0) var<uniform> job: Job;
@group(0) @binding(1) var<storage, read> first: array<u32>;
@group(0) @binding(2) var<storage, read> points: array<vec4<u32>>;
@group(0) @binding(3) var<storage, read_write> counts: Counts;
@group(0) @binding(4) var<storage, read_write> list: array<u32>;
@group(0) @binding(5) var<storage, read_write> guesses: array<Guess>;
@group(0) @binding(6) var<storage, read_write> places: array<atomic<u32>>;
@group(0) @binding(7) var<storage, read_write> used: array<atomic<u32>>;
@group(0) @binding(8) var<storage, read_write> tubes: array<Tube>;
// Pieces in each block that are no pipes: how many, then `LISTED` for each.
@group(0) @binding(10) var<storage, read_write> wrong: array<atomic<u32>>;
// How many groups to start: for the guesses, and for those to be followed.
@group(0) @binding(9) var<storage, read_write> starts: array<vec4<u32>, 2>;
// Wave, and cells along the edge of the places that share one guess.
@group(1) @binding(0) var<uniform> wave: vec4<u32>;

const SIDES: u32 = 24u;
const BLOCKS: u32 = 256u;
const LISTED: u32 = 8192u;
const RADIUS_LOW: f32 = 0.018;
const RADIUS_HIGH: f32 = 0.34;

// Two directions square to an axis, the second one as upright as possible.
fn side_of(axis: vec3<f32>) -> vec3<f32> {
    let hint = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 0.0, 1.0), abs(axis.z) < 0.9);
    return normalize(cross(axis, hint));
}

fn longest_arc(sectors: u32) -> u32 {
    let full = (1u << SIDES) - 1u;
    let up = ((sectors << 1u) | (sectors >> (SIDES - 1u))) & full;
    let down = ((sectors << (SIDES - 1u)) | (sectors >> 1u)) & full;
    let filled = sectors | (up & down);
    if filled == full {
        return SIDES;
    }
    var run = filled;
    var n = 0u;
    while run != 0u {
        run &= ((run << 1u) | (run >> (SIDES - 1u))) & full;
        n += 1u;
    }
    return n;
}

// ---------------------------------------------------------------------------
// Cells in which the surface curves.

fn index3(w: vec3<u32>, groups_: vec3<u32>) -> u32 {
    return w.x + w.y * groups_.x;
}

@compute @workgroup_size(64)
fn find_curved(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(num_workgroups) groups_: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let k = index3(w, groups_) * 64u + l;
    let all = job.core * job.core * job.core;
    if k >= all * job.blocks {
        return;
    }
    let block = k / all;
    let i = k % all;
    let at = vec3<u32>(i / (job.core * job.core), i / job.core % job.core, i % job.core) + job.rim;
    let base = block * job.cells;
    let cell = base + (at.x * job.n + at.y) * job.n + at.z;
    let own = vec2<u32>(first[cell], first[cell + 1u]);
    if own.y - own.x < 3u || own.y > job.space {
        return;
    }
    var vague = 0u;
    for (var j = own.x; j < own.y; j++) {
        vague += u32(points[j].w == NO_DIRECTION);
    }
    if 2u * vague < own.y - own.x {
        // Sums of direction times direction.
        var a = vec3<f32>(0.0);
        var b = vec3<f32>(0.0);
        for (var x = at.x - 1u; x <= at.x + 1u; x++) {
            for (var y = at.y - 1u; y <= at.y + 1u; y++) {
                let row = base + (x * job.n + y) * job.n + at.z;
                for (var j = first[row - 1u]; j < first[row + 2u]; j++) {
                    let n = direction(points[j].w);
                    a += n * n;
                    b += n.xxy * n.yzz;
                }
            }
        }
        let sum = a.x + a.y + a.z;
        if sum < 12.0 {
            return;
        }
        let pairs = a.x * a.y - b.x * b.x + a.x * a.z - b.y * b.y + a.y * a.z - b.z * b.z;
        if pairs <= 0.01 * sum * sum {
            return;
        }
    }
    let to = atomicAdd(&counts.candidates, 1u);
    if to < arrayLength(&list) {
        list[to] = cell;
    }
}

// ---------------------------------------------------------------------------
// A guess for each of them.

const MOST: u32 = 160u;
const THREADS: u32 = 64u;
const TRIES: u32 = 3u;

var<workgroup> spot: array<vec3<f32>, MOST>;
var<workgroup> way: array<vec3<f32>, MOST>;
var<workgroup> picked: u32;
var<workgroup> center: vec3<f32>;
// Direction the points spread in, and the one no surface faces.
var<workgroup> longest: vec3<f32>;
var<workgroup> hollow: vec3<f32>;
var<workgroup> known: u32;
var<workgroup> best_key: atomic<u32>;

// Eigenvectors of a symmetric matrix with diagonal `d` and `o` = xy, xz, yz.
struct Eigen {
    values: vec3<f32>,
    vectors: mat3x3<f32>,
}

fn eigen(d0: vec3<f32>, o: vec3<f32>) -> Eigen {
    var m = mat3x3<f32>(vec3(d0.x, o.x, o.y), vec3(o.x, d0.y, o.z), vec3(o.y, o.z, d0.z));
    var v = mat3x3<f32>(vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0), vec3(0.0, 0.0, 1.0));
    for (var round = 0u; round < 18u; round++) {
        let k = round % 3u;
        let p = select(0u, 1u, k == 2u);
        let q = select(2u, 1u, k == 0u);
        let off = m[p][q];
        if abs(off) < 1e-12 {
            continue;
        }
        let theta = (m[q][q] - m[p][p]) / (2.0 * off);
        let t = select(-1.0, 1.0, theta >= 0.0) / (abs(theta) + sqrt(theta * theta + 1.0));
        let c = 1.0 / sqrt(t * t + 1.0);
        let s = t * c;
        for (var i = 0u; i < 3u; i++) {
            let a = m[i][p];
            let b = m[i][q];
            m[i][p] = c * a - s * b;
            m[i][q] = s * a + c * b;
        }
        let a = m[p];
        let b = m[q];
        m[p] = c * a - s * b;
        m[q] = s * a + c * b;
        let x = v[p];
        let y = v[q];
        v[p] = c * x - s * y;
        v[q] = s * x + c * y;
    }
    return Eigen(vec3<f32>(m[0][0], m[1][1], m[2][2]), v);
}

// The points around a cell, evenly thinned to `MOST`.
fn pick(cell: u32, reach: u32, l: u32) {
    if cell == NONE {
        if l == 0u {
            picked = 0u;
        }
        return;
    }
    let block = cell / job.cells;
    let i = cell % job.cells;
    let n = job.n;
    let at = vec3<u32>(i / (n * n), i / n % n, i % n);
    let lo = at - min(at, vec3<u32>(reach));
    let hi = min(at + reach, vec3<u32>(n - 1u));
    let base = block * job.cells;
    var total = 0u;
    for (var x = lo.x; x <= hi.x; x++) {
        for (var y = lo.y; y <= hi.y; y++) {
            let row = base + (x * n + y) * n;
            total += first[row + hi.z + 1u] - first[row + lo.z];
        }
    }
    let step = max((total + MOST - 1u) / MOST, 1u);
    if l == 0u {
        picked = min((total + step - 1u) / step, MOST);
    }
    var k = l;
    var before = 0u;
    for (var x = lo.x; x <= hi.x; x++) {
        for (var y = lo.y; y <= hi.y; y++) {
            let row = base + (x * n + y) * n;
            let from_ = first[row + lo.z];
            let size = first[row + hi.z + 1u] - from_;
            while k < MOST && k * step < before + size {
                let p = points[from_ + k * step - before];
                spot[k] = bitcast<vec3<f32>>(p.xyz);
                way[k] = direction(p.w);
                k += THREADS;
            }
            before += size;
        }
    }
}

struct Circle {
    x: f32,
    y: f32,
    r: f32,
    ok: bool,
}

fn circle(a: vec2<f32>, b: vec2<f32>, c: vec2<f32>, da: vec2<f32>, db: vec2<f32>) -> Circle {
    let d = b - a;
    if any(da != vec2<f32>(0.0)) && any(db != vec2<f32>(0.0)) {
        let det = da.x * db.y - da.y * db.x;
        if abs(det) < 0.2 {
            return Circle(0.0, 0.0, 0.0, false);
        }
        let s = (d.x * db.y - d.y * db.x) / det;
        let t = (d.x * da.y - d.y * da.x) / det;
        let r = (abs(s) + abs(t)) / 2.0;
        return Circle(a.x + s * da.x, a.y + s * da.y, r, abs(abs(s) - abs(t)) < 0.004 + 0.06 * r);
    }
    let e = c - a;
    let det = 2.0 * (d.x * e.y - d.y * e.x);
    if abs(det) < 0.0004 {
        return Circle(0.0, 0.0, 0.0, false);
    }
    let d2 = dot(d, d);
    let e2 = dot(e, e);
    let x = (e.y * d2 - d.y * e2) / det;
    let y = (d.x * e2 - e.x * d2) / det;
    return Circle(a.x + x, a.y + y, length(vec2<f32>(x, y)), true);
}

struct Try {
    score: f32,
    origin: vec3<f32>,
    axis: vec3<f32>,
    radius: f32,
}

// Direction of the surface at a picked point, seen along `axis`. Points whose
// surface looks along it do not count.
struct Flat {
    p: vec2<f32>,
    turn: vec2<f32>,
    ok: bool,
}

fn flat_at(i: u32, axis: vec3<f32>, side: vec3<f32>, up: vec3<f32>) -> Flat {
    let n = way[i];
    let d = spot[i] - center;
    var out = Flat(vec2<f32>(dot(d, side), dot(d, up)), vec2<f32>(0.0), true);
    if any(n != vec3<f32>(0.0)) {
        if abs(dot(n, axis)) > 0.35 {
            out.ok = false;
        } else {
            out.turn = normalize(vec2<f32>(dot(n, side), dot(n, up)));
        }
    }
    return out;
}

fn attempt(axis: vec3<f32>, seed: u32, best: ptr<function, Try>) {
    const NEAR: f32 = 0.004;
    let side = side_of(axis);
    let up = cross(side, axis);
    var chosen: array<Flat, 3>;
    var s = seed;
    for (var k = 0u; k < 3u; k++) {
        chosen[k].ok = false;
        for (var t = 0u; t < 6u && !chosen[k].ok; t++) {
            s = random(s + 1u);
            chosen[k] = flat_at(s % picked, axis, side, up);
        }
        if !chosen[k].ok {
            return;
        }
    }
    let c = circle(chosen[0].p, chosen[1].p, chosen[2].p, chosen[0].turn, chosen[1].turn);
    if !c.ok || c.r < RADIUS_LOW || c.r > RADIUS_HIGH {
        return;
    }
    var on = 0u;
    var inside = 0u;
    var sides = 0u;
    var count = 0u;
    for (var i = 0u; i < picked; i++) {
        let f = flat_at(i, axis, side, up);
        if !f.ok {
            continue;
        }
        count += 1u;
        let d = f.p - vec2<f32>(c.x, c.y);
        let rho = max(length(d), 1e-9);
        if abs(rho - c.r) < NEAR {
            if all(f.turn == vec2<f32>(0.0)) || abs(dot(d, f.turn)) > 0.92 * rho {
                on += 1u;
                sides |= 1u << sector(d.x, d.y, SIDES);
            }
        } else if rho < c.r - 2.0 * NEAR {
            inside += 1u;
        }
    }
    if count < 12u || on < 10u || 4u * inside > on {
        return;
    }
    let arc = longest_arc(sides);
    if arc < 3u {
        return;
    }
    let score = f32(min(arc, 12u)) + 6.0 * f32(on) / f32(count) - 6.0 * f32(inside) / f32(on);
    if score > (*best).score {
        *best = Try(score, center + side * c.x + up * c.y, axis, c.r);
    }
}

@compute @workgroup_size(THREADS)
fn guess(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let k = w.x + w.y * 65535u;
    let cell = select(NONE, list[k], k < atomicLoad(&counts.candidates));
    var overall_best = Try(0.0, vec3<f32>(0.0), vec3<f32>(0.0), 0.0);
    for (var reach = 1u; reach <= 2u; reach++) {
        pick(cell, reach, l);
        workgroupBarrier();
        if l == 0u {
            var middle = vec3<f32>(0.0);
            for (var i = 0u; i < picked; i++) {
                middle += spot[i];
            }
            middle /= f32(max(picked, 1u));
            var turns = array<vec3<f32>, 2>(vec3<f32>(0.0), vec3<f32>(0.0));
            var spread = array<vec3<f32>, 2>(vec3<f32>(0.0), vec3<f32>(0.0));
            var count = 0u;
            for (var i = 0u; i < picked; i++) {
                let d = spot[i] - middle;
                let n = way[i];
                count += u32(any(n != vec3<f32>(0.0)));
                turns[0] += n * n;
                turns[1] += n.xxy * n.yzz;
                spread[0] += d * d;
                spread[1] += d.xxy * d.yzz;
            }
            center = middle;
            known = count;
            let t = eigen(turns[0], turns[1]);
            var least = 0u;
            least = select(least, 1u, t.values[1] < t.values[least]);
            least = select(least, 2u, t.values[2] < t.values[least]);
            hollow = t.vectors[least];
            let e = eigen(spread[0] * 1000.0, spread[1] * 1000.0);
            var most = 0u;
            most = select(most, 1u, e.values[1] > e.values[most]);
            most = select(most, 2u, e.values[2] > e.values[most]);
            longest = e.vectors[most];
        }
        workgroupBarrier();
        let turned = known >= 12u;
        let thin = 2u * known < picked;
        if picked >= 12u && (turned || thin) {
            for (var k = 0u; k < TRIES; k++) {
                let j = k * THREADS + l;
                let seed = random(random(cell * 8u + reach) + j);
                // Which of the directions this one tries.
                var kind = j % 4u;
                if !thin {
                    kind = j % 2u;
                } else if !turned {
                    kind = 2u + j % 2u;
                }
                var axis = hollow;
                if kind == 1u {
                    let pair = random(random(cell * 8u + reach + 4u) + j / 16u);
                    let c = cross(way[pair % picked], way[random(pair) % picked]);
                    if dot(c, c) < 0.15 {
                        continue;
                    }
                    axis = normalize(c);
                } else if kind == 2u {
                    axis = longest;
                } else if kind == 3u {
                    axis = job.main[j / 4u % 3u].xyz;
                }
                attempt(axis, seed, &overall_best);
            }
        }
        workgroupBarrier();
    }
    // The best one of all.
    let key = (u32(overall_best.score * 1.0e6) << 6u) | l;
    atomicMax(&best_key, key);
    workgroupBarrier();
    if atomicLoad(&best_key) == key && overall_best.score > 0.0 {
        let to = atomicAdd(&counts.guesses, 1u);
        if to < job.guesses {
            let b = overall_best;
            guesses[to] = Guess(b.origin, b.score, normalize(b.axis), b.radius, cell, 0u, 0u, 0u);
        } else {
            atomicAdd(&counts.lost, 1u);
        }
    }
}

// ---------------------------------------------------------------------------
// The best guesses of their surroundings go first.

fn place_of(cell: u32) -> u32 {
    let size = wave.y;
    let along = (job.core + size - 1u) / size;
    let i = cell % job.cells;
    let n = job.n;
    let at = (vec3<u32>(i / (n * n), i / n % n, i % n) - job.rim) / size;
    return (cell / job.cells * along + at.x) * along * along + at.y * along + at.z;
}

fn key_of(g: u32) -> u32 {
    return u32(guesses[g].score * 1.0e8);
}

@compute @workgroup_size(64)
fn compete(@builtin(global_invocation_id) id: vec3<u32>) {
    let g = id.x + id.y * 65535u * 64u;
    if g >= min(atomicLoad(&counts.guesses), job.guesses) || guesses[g].state != 0u {
        return;
    }
    atomicMax(&places[place_of(guesses[g].cell)], key_of(g));
}

@compute @workgroup_size(64)
fn choose(@builtin(global_invocation_id) id: vec3<u32>) {
    let g = id.x + id.y * 65535u * 64u;
    if g >= min(atomicLoad(&counts.guesses), job.guesses) || guesses[g].state != 0u {
        return;
    }
    if atomicLoad(&places[place_of(guesses[g].cell)]) == key_of(g) {
        guesses[g].state = 1u;
        let to = atomicAdd(&counts.chosen, 1u);
        list[to] = g;
    }
}

@compute @workgroup_size(1)
fn start_guesses() {
    starts[0] = groups(min(atomicLoad(&counts.candidates), arrayLength(&list)));
}

// Work per guess, 64 at a time.
@compute @workgroup_size(1)
fn start_wave() {
    starts[0] = groups((min(atomicLoad(&counts.guesses), job.guesses) + 63u) / 64u);
    atomicStore(&counts.chosen, 0u);
    atomicStore(&counts.waiting, 0u);
}

@compute @workgroup_size(1)
fn start_follow() {
    starts[1] = groups(atomicLoad(&counts.chosen));
}

// Those that lie on a pipe that was found, or on something that was looked at
// already, need not be followed.
@compute @workgroup_size(64)
fn settle(@builtin(global_invocation_id) id: vec3<u32>) {
    let g = id.x + id.y * 65535u * 64u;
    if g >= min(atomicLoad(&counts.guesses), job.guesses) {
        return;
    }
    let own = guesses[g];
    if own.state != 0u {
        guesses[g].state = 2u;
        return;
    }
    var taken = 0u;
    let a = first[own.cell];
    let b = first[own.cell + 1u];
    for (var i = a; i < b; i++) {
        taken += (atomicLoad(&used[i / 32u]) >> (i % 32u)) & 1u;
    }
    var gone = 2u * (b - a - taken) < b - a;
    let block = own.cell / job.cells;
    let n = min(atomicLoad(&wrong[block]), LISTED);
    for (var i = own.compared; i < n && !gone; i++) {
        let t = tubes[atomicLoad(&wrong[BLOCKS + block * LISTED + i])];
        let d = own.origin - t.origin;
        let at = dot(d, t.axis);
        gone = at > t.from_ && at < t.to
            && length(d - t.axis * at) < 0.015
            && abs(own.radius / t.radius - 1.0) < 0.2
            && abs(dot(own.axis, t.axis)) > 0.98;
    }
    if gone {
        guesses[g].state = 2u;
    } else {
        guesses[g].compared = n;
        atomicAdd(&counts.waiting, 1u);
    }
}

// ---------------------------------------------------------------------------
// Following a guess.

const NEAR: f32 = 0.006;
const SLICE: f32 = 0.05;
const MAX_SLICES: u32 = 320u;
const HALF: u32 = 150u;
const GAP: u32 = 6u;
const RINGS: u32 = 11u;
const RING: f32 = 0.004;
const BEYOND: f32 = 0.042;
const MOST_SECTORS: u32 = 144u;
const TERMS: u32 = 22u;
const CREW: u32 = 256u;
// Sums are whole numbers, so that it does not matter who adds what. These are
// the steps for the parts of the matrix, for distances, and for turns.
const EVEN: f32 = 65536.0;
const FINE: f32 = 16777216.0;
const ROUGH: f32 = 4096.0;

struct Line {
    origin: vec3<f32>,
    axis: vec3<f32>,
    side: vec3<f32>,
    up: vec3<f32>,
    radius: f32,
    from_: f32,
    to: f32,
}

var<workgroup> line: Line;
var<workgroup> go_on: u32;
// One of so many points is enough to correct the line.
var<workgroup> every: u32;
var<workgroup> found: u32;
var<workgroup> on: array<atomic<u32>, MAX_SLICES>;
var<workgroup> inner: array<atomic<u32>, MAX_SLICES>;
var<workgroup> around: array<atomic<u32>, MAX_SLICES>;
var<workgroup> rings: array<atomic<u32>, 1584>;
var<workgroup> sums: array<atomic<i32>, TERMS>;
var<workgroup> looks_flat: array<atomic<u32>, 5>;
var<workgroup> ends: vec2<f32>;

var<private> own: array<i32, TERMS>;

const FIT: u32 = 0u;
const SLICES: u32 = 1u;
const PROFILE: u32 = 2u;
const SHAPE: u32 = 3u;
const TAKE: u32 = 4u;

fn is_on(n: vec3<f32>, outward: vec3<f32>) -> bool {
    return all(n == vec3<f32>(0.0)) || abs(dot(n, outward)) > 0.906;
}

fn sectors() -> u32 {
    return clamp(u32(TAU * line.radius / 0.01), 48u, MOST_SECTORS);
}

// Looks at the points up to `beyond` outside of a stretch of the pipe.
fn visit(kind: u32, block: u32, from_: f32, to: f32, beyond: f32, near: f32, l: u32) {
    let skip = select(1u, every, kind == FIT);
    let c = line;
    let reach = c.radius + beyond;
    let parts = u32(max(ceil((to - from_) / 0.2), 1.0));
    let step = (to - from_) / f32(parts);
    let wide = reach * sqrt(max(vec3<f32>(1.0) - c.axis * c.axis, vec3<f32>(0.0)));
    let last = i32(job.n) - 1;
    let base = block * job.cells;
    let around_ = sectors();
    // Half of its length, so that all numbers are about as large.
    let long = max(abs(from_), abs(to));
    // Cells of a box around each part of the stretch. All threads work on a
    // cell of their own at the same time.
    let size = vec3<u32>(ceil((abs(c.axis) * step + 2.0 * wide) / job.cell)) + 1u;
    let box_ = size.x * size.y * size.z;
    // How far below the surface points still count, unless all of the inside
    // does.
    let deep = max(near, 1.5 * RING);
    // Farthest that a point in a cell is from its center.
    let half = 0.8661 * job.cell;
    for (var item = l; item < parts * box_; item += CREW) {
        let t0 = from_ + f32(item / box_) * step;
        let t1 = from_ + f32(item / box_ + 1u) * step;
        let low = min(c.origin + c.axis * t0, c.origin + c.axis * t1) - wide;
        let turn = vec3<u32>(item / (size.y * size.z) % size.x, item / size.z % size.y, item % size.z);
        let at = vec3<i32>(floor((low - job.lo) / job.cell)) + vec3<i32>(turn);
        if any(at < vec3<i32>(0)) || any(at > vec3<i32>(last)) {
            continue;
        }
        // Only cells that the surface can go through, or the inside.
        let m = (vec3<f32>(at) + 0.5) * job.cell + job.lo - c.origin;
        let far = length(m - c.axis * dot(m, c.axis));
        if far > reach + half || kind != SLICES && kind != TAKE && far < c.radius - deep - half {
            continue;
        }
        let cell = base + (u32(at.x) * job.n + u32(at.y)) * job.n + u32(at.z);
        let end = min(first[cell + 1u], job.space);
        for (var i = first[cell] + item % skip; i < end; i += skip) {
            let raw = points[i];
            let d = bitcast<vec3<f32>>(raw.xyz) - c.origin;
            let t = dot(d, c.axis);
            if t < t0 || t >= t1 {
                continue;
            }
            let u = dot(d, c.side);
            let v = dot(d, c.up);
            let rho = max(sqrt(u * u + v * v), 1e-9);
            if rho >= reach {
                continue;
            }
            let cos_ = u / rho;
            let sin_ = v / rho;
            let off = rho - c.radius;
            if kind == TAKE {
                atomicOr(&used[i / 32u], 1u << (i % 32u));
                continue;
            }
            if kind == PROFILE {
                let ring = round(off / RING);
                if ring >= -1.0 && ring < f32(RINGS) {
                    let s = sector(u, v, around_);
                    atomicAdd(&rings[s * RINGS + u32(max(ring, 0.0))], 1u);
                }
                continue;
            }
            if kind == SLICES {
                let slice = min(u32((t - from_) / SLICE), MAX_SLICES - 1u);
                if abs(off) < NEAR {
                    let n = direction(raw.w);
                    if is_on(n, c.side * cos_ + c.up * sin_) {
                        atomicAdd(&on[slice], 1u);
                        atomicOr(&around[slice], 1u << sector(u, v, SIDES));
                    }
                } else if off < -2.0 * NEAR {
                    atomicAdd(&inner[slice], 1u);
                }
                continue;
            }
            if abs(off) >= near {
                continue;
            }
            let n = direction(raw.w);
            let outward = c.side * cos_ + c.up * sin_;
            if !is_on(n, outward) {
                continue;
            }
            if kind == SHAPE {
                // Averages per side go through the table of rings, in
                // steps of 1 micron.
                let s = sector(u, v, SIDES);
                atomicAdd(&rings[2u * s], 1u);
                atomicAdd(&rings[2u * s + 1u], u32(i32(round(off * 1.0e6)) + 6000));
                if any(n != vec3<f32>(0.0)) {
                    let turn = dot(n, outward);
                    own[0] += i32(round((1.0 - min(turn * turn, 1.0)) * ROUGH));
                    own[1] += 1;
                }
                continue;
            }
            let f = 1.0 - (off / near) * (off / near);
            let weight = f * f;
            let far_ = t / long;
            let line_ = array<f32, 5>(cos_, sin_, far_ * cos_, far_ * sin_, 1.0);
            var m = 0u;
            for (var r = 0u; r < 5u; r++) {
                for (var s = r; s < 5u; s++) {
                    own[m] += i32(round(weight * line_[r] * line_[s] * EVEN));
                    m += 1u;
                }
                own[15u + r] += i32(round(weight * line_[r] * off * FINE));
            }
            own[20] += i32(round(weight * EVEN));
            own[21] += 1;
        }
    }
}

fn clear_sums(l: u32) {
    for (var i = 0u; i < TERMS; i++) {
        own[i] = 0;
    }
    if l < TERMS {
        atomicStore(&sums[l], 0);
    }
}

fn hand_in(l: u32) {
    for (var i = 0u; i < TERMS; i++) {
        atomicAdd(&sums[i], own[i]);
    }
}

fn clear_rings(l: u32) {
    for (var i = l; i < 1584u; i += CREW) {
        atomicStore(&rings[i], 0u);
    }
    if l < 5u {
        atomicStore(&looks_flat[l], 0u);
    }
}

// Corrects the line with the sums in the first row. False if they do not
// determine a cylinder.
fn correct() -> bool {
    var a: array<array<f32, 5>, 5>;
    var b: array<f32, 5>;
    var m = 0u;
    for (var r = 0u; r < 5u; r++) {
        for (var s = r; s < 5u; s++) {
            a[r][s] = f32(atomicLoad(&sums[m])) / EVEN;
            a[s][r] = a[r][s];
            m += 1u;
        }
        b[r] = f32(atomicLoad(&sums[15u + r])) / FINE;
    }
    let long = max(abs(line.from_), abs(line.to));
    let weight = f32(atomicLoad(&sums[20])) / EVEN;
    if atomicLoad(&sums[21]) < 15 {
        return false;
    }
    a[2][2] += weight * 0.0004 / (long * long);
    a[3][3] += weight * 0.0004 / (long * long);
    a[0][0] += weight * 1e-6;
    a[1][1] += weight * 1e-6;
    a[4][4] += weight * 1e-6;
    for (var i = 0u; i < 5u; i++) {
        var pivot = i;
        for (var k = i + 1u; k < 5u; k++) {
            if abs(a[k][i]) > abs(a[pivot][i]) {
                pivot = k;
            }
        }
        if abs(a[pivot][i]) < 1e-9 {
            return false;
        }
        let row = a[i];
        a[i] = a[pivot];
        a[pivot] = row;
        let value = b[i];
        b[i] = b[pivot];
        b[pivot] = value;
        for (var k = i + 1u; k < 5u; k++) {
            let f = a[k][i] / a[i][i];
            for (var j = i; j < 5u; j++) {
                a[k][j] -= f * a[i][j];
            }
            b[k] -= f * b[i];
        }
    }
    var x: array<f32, 5>;
    for (var i = 5u; i > 0u; i--) {
        var sum = b[i - 1u];
        for (var j = i; j < 5u; j++) {
            sum -= a[i - 1u][j] * x[j];
        }
        x[i - 1u] = sum / a[i - 1u][i - 1u];
    }
    x[2] /= long;
    x[3] /= long;
    let origin = line.origin + line.side * x[0] + line.up * x[1];
    let axis = normalize(line.axis + line.side * x[2] + line.up * x[3]);
    let radius = line.radius + x[4];
    // Not a number is in no range.
    let moved = max(max(abs(x[0]), abs(x[1])), max(abs(x[2]), abs(x[3])));
    if !(radius >= RADIUS_LOW && radius <= RADIUS_HIGH) || !(moved < 1.0) {
        return false;
    }
    line.origin = origin;
    line.axis = axis;
    line.side = side_of(axis);
    line.up = cross(line.side, axis);
    line.radius = radius;
    return true;
}

fn seen(k: u32) -> f32 {
    return f32(atomicLoad(&rings[k * RINGS]) + atomicLoad(&rings[k * RINGS + 1u]));
}

// Whether the surface goes straight on where it leaves the circle.
fn straight_on(k: u32, up: bool, n: u32) -> bool {
    let turn_ = TAU / f32(n);
    let radius = line.radius;
    let way_ = select(n - 1u, 1u, up);
    let back = n - way_;
    let dense = (seen(k) + seen((k + back) % n) + seen((k + 2u * back) % n)) / 3.0;
    for (var bend = 0.0; bend < 0.3; bend += 0.14) {
        var yes = 0u;
        var no = 0u;
        for (var step = 1u; step <= n / 5u; step++) {
            let turn = f32(step) * turn_;
            let lo = radius * (cos(bend) / cos(turn - turn_ / 2.0 + bend) - 1.0);
            let hi = radius * (cos(bend) / cos(turn + turn_ / 2.0 + bend) - 1.0);
            if turn + bend > 1.3 || hi > BEYOND - RING {
                break;
            }
            let a = u32(max(round((lo - RING) / RING), 0.0));
            let b = min(u32(round((hi + RING) / RING)), RINGS - 1u);
            if b < 3u {
                continue;
            }
            let s = (k + way_ * step) % n;
            var sum = 0u;
            for (var r = max(a, 2u); r <= b; r++) {
                sum += atomicLoad(&rings[s * RINGS + r]);
            }
            if f32(sum) > 2.0 && f32(sum) > 0.35 * dense {
                yes += 1u;
            } else {
                no += 1u;
            }
        }
        if yes >= 2u && no <= yes / 4u {
            return true;
        }
    }
    return false;
}

var<workgroup> most_seen: atomic<u32>;

// Marks the sectors from which something flat goes on.
fn look_for_flats(l: u32) {
    let n = sectors();
    let limit = 0.2 * f32(atomicLoad(&most_seen));
    for (var k = l; k < n; k += CREW) {
        if seen(k) > limit && (straight_on(k, true, n) || straight_on(k, false, n)) {
            atomicOr(&looks_flat[k / 32u], 1u << (k % 32u));
        }
    }
}

fn most_of_rings(l: u32) {
    if l == 0u {
        atomicStore(&most_seen, 0u);
    }
    workgroupBarrier();
    for (var k = l; k < sectors(); k += CREW) {
        atomicMax(&most_seen, u32(seen(k)));
    }
}

// Whether flat surfaces explain most of the visible arc.
fn is_flat_sided() -> bool {
    let n = sectors();
    let turn_ = TAU / f32(n);
    let limit = 0.2 * f32(atomicLoad(&most_seen));
    let explained = i32(round(acos(1.0 - 0.006 / line.radius) / turn_));
    var left = 0u;
    var flat_ = false;
    for (var k = 0u; k < n; k++) {
        let here = (atomicLoad(&looks_flat[k / 32u]) >> (k % 32u)) & 1u;
        flat_ = flat_ || here == 1u;
        if seen(k) <= limit {
            continue;
        }
        var free = true;
        for (var s = -explained; s <= explained && free; s++) {
            let j = u32((i32(k) + s + i32(n)) % i32(n));
            free = ((atomicLoad(&looks_flat[j / 32u]) >> (j % 32u)) & 1u) == 0u;
        }
        left += u32(free);
    }
    return flat_ && degrees(f32(left) * turn_) < 100.0;
}

fn holds(i: u32) -> bool {
    let n = atomicLoad(&on[i]);
    return countOneBits(atomicLoad(&around[i])) >= 3u && n >= 4u && 3u * atomicLoad(&inner[i]) <= n;
}

fn clear_slices(l: u32) {
    for (var i = l; i < MAX_SLICES; i += CREW) {
        atomicStore(&on[i], 0u);
        atomicStore(&inner[i], 0u);
        atomicStore(&around[i], 0u);
    }
}

// The slices around `middle` that look like this pipe: first and end, or the
// same twice.
fn supported(n: u32, middle: u32) -> vec2<u32> {
    var start = n;
    for (var d = 0u; d <= 2u && start == n; d++) {
        if middle >= d && holds(middle - d) {
            start = middle - d;
        } else if middle + d < n && holds(middle + d) {
            start = middle + d;
        }
    }
    if start == n {
        return vec2<u32>(0u);
    }
    var hi = start;
    var empty = 0u;
    for (var i = start; i < n; i++) {
        if holds(i) {
            hi = i;
            empty = 0u;
        } else {
            empty += 1u;
            if empty > GAP {
                break;
            }
        }
    }
    var lo = start;
    empty = 0u;
    for (var i = start + 1u; i > 0u; i--) {
        if holds(i - 1u) {
            lo = i - 1u;
            empty = 0u;
        } else {
            empty += 1u;
            if empty > GAP {
                break;
            }
        }
    }
    return vec2<u32>(lo, hi + 1u);
}

// Slices by which a pipe goes on, from the last or from the first one.
fn goes_on(n: u32, down: bool) -> u32 {
    var out = 0u;
    for (var i = 1u; i <= n && i <= out + GAP + 1u; i++) {
        if holds(select(i - 1u, n - i, down)) {
            out = i;
        }
    }
    return out;
}

// Whether the whole piece is convincing. The slices and the shape are known.
fn is_good(n: u32) -> bool {
    if n < 3u {
        return false;
    }
    var good = 0u;
    var often: array<u32, SIDES>;
    for (var i = 0u; i < n; i++) {
        if holds(i) {
            good += 1u;
            let s = atomicLoad(&around[i]);
            for (var k = 0u; k < SIDES; k++) {
                often[k] += (s >> k) & 1u;
            }
        }
    }
    if 2u * good < n {
        return false;
    }
    var sides = 0u;
    for (var k = 0u; k < SIDES; k++) {
        sides |= u32(3u * often[k] >= good) << k;
    }
    let least = select(6u, 5u, line.to - line.from_ >= 1.0);
    if longest_arc(sides) < least {
        return false;
    }
    var shape = 0.0;
    for (var k = 0u; k < SIDES; k++) {
        if ((sides >> k) & 1u) == 1u {
            let c = atomicLoad(&rings[2u * k]);
            if c > 0u {
                let mean = f32(atomicLoad(&rings[2u * k + 1u])) / f32(c) - 6000.0;
                shape += mean * mean * 1e-12;
            }
        }
    }
    shape /= f32(max(countOneBits(sides), 1u));
    let turned = f32(atomicLoad(&sums[0])) / ROUGH / f32(max(atomicLoad(&sums[1]), 1));
    return sqrt(shape) < 0.0018 && sqrt(turned) < 0.2;
}

@compute @workgroup_size(CREW)
fn follow(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let k = w.x + w.y * 65535u;
    let g = guesses[list[k]];
    let block = g.cell / job.cells;
    if l == 0u {
        line.origin = g.origin;
        line.axis = g.axis;
        line.side = side_of(g.axis);
        line.up = cross(line.side, g.axis);
        line.radius = g.radius;
        line.from_ = -0.08;
        line.to = 0.08;
        every = 1u;
        go_on = u32(k < atomicLoad(&counts.chosen));
        found = go_on;
    }
    if workgroupUniformLoad(&go_on) == 0u {
        return;
    }
    for (var round_ = 0u; round_ < 10u; round_++) {
        for (var step = 0u; step < 3u; step++) {
            let near = select(NEAR, 0.009, round_ == 0u && step == 0u);
            clear_sums(l);
            workgroupBarrier();
            visit(FIT, block, line.from_, line.to, near, near, l);
            hand_in(l);
            workgroupBarrier();
            if l == 0u {
                if !correct() {
                    go_on = 0u;
                    found = 0u;
                }
                every = max(u32(atomicLoad(&sums[21])) * every / 3000u, 1u);
            }
            if workgroupUniformLoad(&go_on) == 0u {
                break;
            }
        }
        if workgroupUniformLoad(&go_on) == 0u {
            break;
        }
        // Most guesses are corners and edges. Those are not followed.
        if round_ == 0u {
            clear_rings(l);
            workgroupBarrier();
            visit(PROFILE, block, line.from_, line.to, BEYOND, 0.0, l);
            workgroupBarrier();
            most_of_rings(l);
            workgroupBarrier();
            look_for_flats(l);
            workgroupBarrier();
            if l == 0u && is_flat_sided() {
                go_on = 0u;
                found = 0u;
            }
            if workgroupUniformLoad(&go_on) == 0u {
                break;
            }
        }
        // Where it goes on at both ends. The first time, the middle counts too.
        clear_slices(l);
        workgroupBarrier();
        let more = u32(clamp(round((line.to - line.from_) / SLICE), 4.0, f32(HALF)));
        let start = line.from_ - f32(more) * SLICE;
        if round_ == 0u {
            let n = 2u * more + u32(round((line.to - line.from_) / SLICE));
            visit(SLICES, block, start, start + f32(n) * SLICE, NEAR, 0.0, l);
            workgroupBarrier();
            if l == 0u {
                let s = supported(n, u32(-start / SLICE));
                ends = vec2<f32>(start + f32(s.x) * SLICE, start + f32(s.y) * SLICE);
            }
        } else {
            visit(SLICES, block, start, line.from_, NEAR, 0.0, l);
            workgroupBarrier();
            if l == 0u {
                ends.x = line.from_ - f32(goes_on(more, true)) * SLICE;
            }
            // Only after they were looked at.
            workgroupBarrier();
            clear_slices(l);
            workgroupBarrier();
            visit(SLICES, block, line.to, line.to + f32(more) * SLICE, NEAR, 0.0, l);
            workgroupBarrier();
            if l == 0u {
                ends.y = line.to + f32(goes_on(more, false)) * SLICE;
            }
        }
        if l == 0u {
            if ends.x >= ends.y {
                go_on = 0u;
                found = 0u;
            } else {
                let grown = max(line.from_ - ends.x, ends.y - line.to);
                let mid = (ends.x + ends.y) / 2.0;
                line.origin += line.axis * mid;
                line.from_ = ends.x - mid;
                line.to = ends.y - mid;
                if grown < SLICE / 2.0 {
                    go_on = 0u;
                }
            }
        }
        if workgroupUniformLoad(&go_on) == 0u {
            break;
        }
    }
    if workgroupUniformLoad(&found) == 0u {
        return;
    }
    // Is it one?
    clear_slices(l);
    clear_rings(l);
    clear_sums(l);
    workgroupBarrier();
    let slices = min(u32(max(round((line.to - line.from_) / SLICE), 1.0)), MAX_SLICES);
    visit(SLICES, block, line.from_, line.from_ + f32(slices) * SLICE, NEAR, 0.0, l);
    visit(SHAPE, block, line.from_, line.to, NEAR, NEAR, l);
    hand_in(l);
    workgroupBarrier();
    if l == 0u && !is_good(slices) {
        found = 0u;
    }
    if workgroupUniformLoad(&found) == 1u {
        clear_rings(l);
        workgroupBarrier();
        visit(PROFILE, block, line.from_, line.to, BEYOND, 0.0, l);
        workgroupBarrier();
        most_of_rings(l);
        workgroupBarrier();
        look_for_flats(l);
        workgroupBarrier();
        if l == 0u && is_flat_sided() {
            found = 0u;
        }
    }
    let good = workgroupUniformLoad(&found);
    if good == 1u {
        visit(TAKE, block, line.from_, line.to, 0.008, 0.0, l);
    }
    if l == 0u {
        let to = atomicAdd(&counts.tubes, 1u);
        if to < job.tubes {
            if good == 0u {
                let slot = atomicAdd(&wrong[block], 1u);
                if slot < LISTED {
                    atomicStore(&wrong[BLOCKS + block * LISTED + slot], to);
                }
            }
            tubes[to] = Tube(
                line.origin, line.from_, line.axis, line.to, line.radius, block, good, g.cell,
            );
        } else {
            atomicAdd(&counts.lost, 1u);
        }
    }
}
