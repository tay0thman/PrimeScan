// Cuts blocks of points into slices square to a level direction, and finds the
// flat stretches in each slice, as `stretches` in boxes.rs does: level ones
// along the slice, and upright ones.

struct Job {
    blocks: u32,
    // Cells of a block in the grid.
    cells: u32,
    space: u32,
    // Cells of all cuts.
    total: u32,
    // Slices of all cuts.
    slices: u32,
    entries: u32,
    most: u32,
    // Least vertical part of the direction of level surfaces, and most of
    // upright ones.
    level: f32,
    upright: f32,
    // Space around the tile, sideways and up.
    aside: f32,
    above: f32,
    thick: f32,
    main: vec2<f32>,
    pad0: u32,
    pad1: u32,
}

// All slices of a block in one direction.
struct Cut {
    axis: vec2<f32>,
    // Where the first slice begins, and the first step along a slice.
    before: f32,
    step: i32,
    block: u32,
    cell: u32,
    slice: u32,
    slices: u32,
    // Steps along a slice, sideways.
    wide: u32,
    pad0: u32,
    pad1: u32,
    pad2: u32,
}

struct Row {
    slice: u32,
    // First node, for the order.
    root: u32,
    from_: u32,
    to: u32,
    off: f32,
    low_end: f32,
    high_end: f32,
    pad: u32,
}

struct Counts {
    rows: atomic<u32>,
    lost: atomic<u32>,
}

@group(0) @binding(0) var<uniform> job: Job;
// Sorted points of the blocks.
@group(0) @binding(1) var<storage, read> begins: array<u32>;
@group(0) @binding(2) var<storage, read> points: array<vec4<u32>>;
@group(0) @binding(3) var<storage, read> cuts: array<Cut>;
// A cut, the first point, and how many.
@group(0) @binding(4) var<storage, read> walks: array<vec4<u32>>;
@group(0) @binding(5) var<storage, read_write> first: array<atomic<u32>>;
// First where the next one goes, then how many nodes a cell has.
@group(0) @binding(6) var<storage, read_write> next: array<atomic<u32>>;
@group(0) @binding(7) var<storage, read_write> sums: array<u32>;
// Places across, then those of the nodes.
@group(0) @binding(8) var<storage, read_write> offs: array<f32>;
@group(0) @binding(9) var<storage, read_write> joined: array<u32>;
@group(0) @binding(10) var<storage, read_write> rows: array<Row>;
@group(0) @binding(11) var<storage, read_write> counts: Counts;
// For each block, how many points are level, upright, and upright by degree.
@group(0) @binding(12) var<storage, read_write> turns: array<atomic<u32>>;

const GROUP: u32 = 256u;
const DEGREES: u32 = 90u;
const STEP: f32 = 0.02;
// Steps up in a slice, and the first of them.
const HIGH: u32 = 320u;
const LOWEST: i32 = -60;

fn total() -> u32 {
    return job.total;
}

fn matters(p: vec3<f32>) -> bool {
    let around = vec3<f32>(job.aside, job.aside, job.above);
    return all(p > -around) && all(p < around + 4.0);
}

fn block_of(i: u32) -> u32 {
    var lo = 0u;
    var hi = job.blocks;
    while hi - lo > 1u {
        let mid = (lo + hi) / 2u;
        if begins[mid * job.cells] <= i {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    return lo;
}

@compute @workgroup_size(64)
fn look_around(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(num_workgroups) groups_: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let i = index(w, groups_) * 64u + l;
    if i >= min(begins[job.blocks * job.cells], job.space) {
        return;
    }
    let n = direction(points[i].w);
    if all(n == vec3<f32>(0.0)) || !matters(bitcast<vec3<f32>>(points[i].xyz)) {
        return;
    }
    let to = block_of(i) * (DEGREES + 2u);
    if abs(n.z) > job.level {
        atomicAdd(&turns[to], 1u);
    } else if abs(n.z) < job.upright {
        atomicAdd(&turns[to + 1u], 1u);
        // Turned back by the main direction.
        let x = n.x * job.main.x + n.y * job.main.y;
        let y = n.y * job.main.x - n.x * job.main.y;
        let k = u32(fract(atan2(y, x) / TAU * 4.0 + 4.0) * f32(DEGREES));
        atomicAdd(&turns[to + 2u + min(k, DEGREES - 1u)], 1u);
    }
}

struct Spot {
    cell: u32,
    off: f32,
}

// Where a point goes in a cut.
fn spot(i: u32, c: Cut) -> Spot {
    var out = Spot(NONE, 0.0);
    let p = bitcast<vec3<f32>>(points[i].xyz);
    let n = direction(points[i].w);
    let side = vec2<f32>(-c.axis.y, c.axis.x);
    let is_level = abs(n.z) > job.level;
    let is_upright = abs(n.z) < job.upright && abs(dot(n.xy, side)) >= job.level;
    if !(is_level || is_upright) || !matters(p) {
        return out;
    }
    let slice = i32(floor((dot(p.xy, c.axis) + c.before) / job.thick));
    if slice < 0 || slice >= i32(c.slices) {
        return out;
    }
    let across = dot(p.xy, side);
    var step = 0i;
    var most = c.wide;
    var start = 0u;
    if is_level {
        step = i32(floor(across / STEP)) - c.step;
        out.off = p.z;
    } else {
        step = i32(floor(p.z / STEP)) - LOWEST;
        out.off = across;
        most = HIGH;
        start = c.wide;
    }
    if step < 0 || step >= i32(most) {
        return out;
    }
    out.cell = c.cell + u32(slice) * (c.wide + HIGH) + start + u32(step);
    return out;
}

@compute @workgroup_size(GROUP)
fn count(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(num_workgroups) groups_: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let k = index(w, groups_);
    if k >= arrayLength(&walks) {
        return;
    }
    let walk = walks[k];
    let c = cuts[walk.x];
    for (var i = l; i < walk.z; i += GROUP) {
        let s = spot(walk.y + i, c);
        if s.cell != NONE {
            atomicAdd(&first[s.cell], 1u);
        }
    }
}

@compute @workgroup_size(GROUP)
fn hand_out(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(num_workgroups) groups_: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let k = index(w, groups_);
    if k >= arrayLength(&walks) {
        return;
    }
    let walk = walks[k];
    let c = cuts[walk.x];
    for (var i = l; i < walk.z; i += GROUP) {
        let s = spot(walk.y + i, c);
        if s.cell != NONE {
            let to = atomicAdd(&next[s.cell], 1u);
            if to < job.entries {
                offs[to] = s.off;
            } else {
                atomicAdd(&counts.lost, 1u);
            }
        }
    }
}

// The points of a cell in order, and then the middle of each group of them.
@compute @workgroup_size(64)
fn find_nodes(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(num_workgroups) groups_: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let c = index(w, groups_) * 64u + l;
    if c >= job.total {
        return;
    }
    let from_ = atomicLoad(&first[c]);
    let end = min(atomicLoad(&first[c + 1u]), job.entries);
    atomicStore(&next[c], 0u);
    if end < from_ + 3u {
        return;
    }
    let n = end - from_;
    // Shorter and shorter steps, as cells may be large.
    var gaps = array<u32, 7>(701u, 301u, 132u, 57u, 23u, 10u, 4u);
    for (var g = 0u; g < 8u; g++) {
        var gap = 1u;
        if g < 7u {
            gap = gaps[g];
        }
        for (var i = gap; i < n; i++) {
            let own = offs[from_ + i];
            var j = i;
            while j >= gap && offs[from_ + j - gap] > own {
                offs[from_ + j] = offs[from_ + j - gap];
                j -= gap;
            }
            offs[from_ + j] = own;
        }
    }
    var nodes = 0u;
    var i = 0u;
    while i < n {
        let start = offs[from_ + i];
        var last = start;
        var sum = 0.0;
        var many = 0u;
        while i < n && offs[from_ + i] - last < 0.01 {
            last = offs[from_ + i];
            sum += last - start;
            many += 1u;
            i += 1u;
        }
        // Fewer are stray points between two surfaces.
        if many >= 3u {
            offs[from_ + nodes] = start + sum / f32(many);
            joined[from_ + nodes] = from_ + nodes;
            nodes += 1u;
        }
    }
    atomicStore(&next[c], nodes);
}

// Steps without points that may be bridged, as behind a hanger.
const REACH: u32 = 5u;
// Largest change across between neighbors, and in all.
const RISE: f32 = 0.012;
const FLAT: f32 = 0.045;
const MIN_LONG: f32 = 0.0599;
const MIN_FILLED: f32 = 0.4;
const FINE: u32 = 64u;

fn root(i: u32) -> u32 {
    var k = i;
    while joined[k] != k {
        joined[k] = joined[joined[k]];
        k = joined[k];
    }
    return k;
}

var<private> places: array<u32, FINE>;

// One slice and one kind of surface for each thread.
@compute @workgroup_size(16)
fn find_flats(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(num_workgroups) groups_: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let own = index(w, groups_) * 16u + l;
    let slice = own / 2u;
    if slice >= job.slices {
        return;
    }
    var lo = 0u;
    var hi = arrayLength(&cuts);
    while hi - lo > 1u {
        let mid = (lo + hi) / 2u;
        if cuts[mid].slice <= slice {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let c = cuts[lo];
    let start = c.cell + (slice - c.slice) * (c.wide + HIGH);
    let between = start + c.wide;
    let stop = between + HIGH;
    // A box shows both.
    let edge = atomicLoad(&first[between]);
    if edge - atomicLoad(&first[start]) < 30u || atomicLoad(&first[stop]) - edge < 30u {
        return;
    }
    var from_ = start;
    var end = between;
    if own % 2u == 1u {
        from_ = between;
        end = stop;
    }
    // The nearest continuation is enough; the rest follows from there.
    for (var a = from_; a < end; a++) {
        let first_a = atomicLoad(&first[a]);
        let end_a = first_a + atomicLoad(&next[a]);
        for (var i = first_a; i < end_a; i++) {
            var found = false;
            for (var b = a + 1u; b <= min(a + REACH, end - 1u) && !found; b++) {
                let first_b = atomicLoad(&first[b]);
                let end_b = first_b + atomicLoad(&next[b]);
                for (var j = first_b; j < end_b; j++) {
                    if abs(offs[j] - offs[i]) < RISE {
                        found = true;
                        let r = root(i);
                        let s = root(j);
                        joined[max(r, s)] = min(r, s);
                    }
                }
            }
        }
    }
    for (var a = from_; a < end; a++) {
        let first_a = atomicLoad(&first[a]);
        let end_a = first_a + atomicLoad(&next[a]);
        for (var i = first_a; i < end_a; i++) {
            if root(i) == i {
                keep_flat(own, i, a, from_, end);
            }
        }
    }
}

// Writes down the stretch that begins with a node, if it is long and flat.
fn keep_flat(own: u32, start: u32, at: u32, from_: u32, end: u32) {
    var last = at;
    var n = 0u;
    var low = offs[start];
    var high = low;
    var head = 0.0;
    var tail = vec4<f32>(0.0);
    for (var a = at; a < end && a <= last + REACH; a++) {
        let first_a = atomicLoad(&first[a]);
        let end_a = first_a + atomicLoad(&next[a]);
        for (var i = first_a; i < end_a; i++) {
            if root(i) != start {
                continue;
            }
            let off = offs[i];
            low = min(low, off);
            high = max(high, off);
            if n < 4u {
                head += off;
            }
            tail = vec4<f32>(tail.yzw, off);
            n += 1u;
            last = a;
        }
    }
    let steps = f32(last + 1u - at);
    if high - low >= FLAT || steps * STEP < MIN_LONG || f32(n) < MIN_FILLED * steps {
        return;
    }
    // The middle one of all.
    for (var k = 0u; k < FINE; k++) {
        places[k] = 0u;
    }
    for (var a = at; a <= last; a++) {
        let first_a = atomicLoad(&first[a]);
        let end_a = first_a + atomicLoad(&next[a]);
        for (var i = first_a; i < end_a; i++) {
            if root(i) == start {
                places[min(u32((offs[i] - low) / FLAT * f32(FINE)), FINE - 1u)] += 1u;
            }
        }
    }
    let want = f32(n) / 2.0;
    var sum = 0.0;
    var middle = low;
    for (var k = 0u; k < FINE; k++) {
        let own_ = f32(places[k]);
        if own_ > 0.0 && sum + own_ >= want {
            middle = low + (f32(k) + (want - sum) / own_) / f32(FINE) * FLAT;
            break;
        }
        sum += own_;
    }
    let to = atomicAdd(&counts.rows, 1u);
    if to >= job.most {
        atomicAdd(&counts.lost, 1u);
        return;
    }
    let few = f32(min(n, 4u));
    rows[to] = Row(
        own, start, at - from_, last + 1u - from_,
        clamp(middle, low, high), head / few, dot(tail, vec4<f32>(1.0)) / few, 0u,
    );
}
