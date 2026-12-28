// Sorts the thinned points of a few blocks into cells. A block is one tile
// with some space around it.

struct Job {
    blocks: u32,
    // Cells along the edge of a block, and in all of it.
    n: u32,
    cells: u32,
    // Most points there is space for.
    space: u32,
    // Space around the tile, and the tile, in steps of 0.1 mm.
    margin: i32,
    tile: i32,
    // Edge of a cell in the same steps.
    cell: i32,
    // Points with a rougher surface than this get no direction.
    rough: u32,
}

@group(0) @binding(0) var<uniform> job: Job;
@group(0) @binding(1) var<storage, read> pool: array<u32>;
// First record, number of records, block, and where the tile lies in it.
@group(0) @binding(2) var<storage, read> parts: array<vec4<u32>>;
@group(0) @binding(3) var<storage, read_write> first: array<atomic<u32>>;
@group(0) @binding(4) var<storage, read_write> next: array<atomic<u32>>;
@group(0) @binding(5) var<storage, read_write> points: array<vec4<u32>>;
@group(0) @binding(6) var<storage, read_write> sums: array<u32>;

const PART: u32 = 2048u;
const GROUP: u32 = 256u;

struct Found {
    cell: u32,
    point: vec4<u32>,
}

// A record as a point of its block. The cell is that of the whole list, or
// the largest number if the point lies outside.
fn record(i: u32, part: vec4<u32>) -> Found {
    let a = pool[3u * i];
    let b = pool[3u * i + 1u];
    let c = pool[3u * i + 2u];
    let step = vec3<i32>(
        i32(part.w & 3u) - 1,
        i32((part.w >> 2u) & 3u) - 1,
        i32((part.w >> 4u) & 3u) - 1,
    );
    let p = vec3<i32>(vec3<u32>(a & 0xffffu, a >> 16u, b & 0xffffu)) + step * job.tile;
    var out: Found;
    let far = job.tile + job.margin;
    if any(p <= vec3<i32>(-job.margin)) || any(p >= vec3<i32>(far)) {
        out.cell = 0xffffffffu;
        return out;
    }
    let at = min(vec3<u32>((p + job.margin) / job.cell), vec3<u32>(job.n - 1u));
    out.cell = part.z * job.cells + (at.x * job.n + at.y) * job.n + at.z;
    let spread = (c >> 16u) & 0xffu;
    var way = (b >> 16u) | (c << 16u);
    if spread >= job.rough {
        way = NO_DIRECTION;
    }
    out.point = vec4<u32>(bitcast<vec3<u32>>(vec3<f32>(p) * 0.0001), way);
    return out;
}

@compute @workgroup_size(GROUP)
fn count(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(num_workgroups) groups_: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let k = index(w, groups_);
    if k >= arrayLength(&parts) {
        return;
    }
    let part = parts[k];
    for (var i = l; i < part.y; i += GROUP) {
        let f = record(part.x + i, part);
        if f.cell != 0xffffffffu {
            atomicAdd(&first[f.cell], 1u);
        }
    }
}

fn total() -> u32 {
    return job.blocks * job.cells;
}

@compute @workgroup_size(GROUP)
fn hand_out(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(num_workgroups) groups_: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let k = index(w, groups_);
    if k >= arrayLength(&parts) {
        return;
    }
    let part = parts[k];
    for (var i = l; i < part.y; i += GROUP) {
        let f = record(part.x + i, part);
        if f.cell != 0xffffffffu {
            let at = atomicAdd(&next[f.cell], 1u);
            if at < job.space {
                points[at] = f.point;
            }
        }
    }
}

fn before(a: vec4<u32>, b: vec4<u32>) -> bool {
    let p = bitcast<vec3<f32>>(a.xyz);
    let q = bitcast<vec3<f32>>(b.xyz);
    if p.x != q.x {
        return p.x < q.x;
    }
    if p.y != q.y {
        return p.y < q.y;
    }
    return p.z < q.z;
}

// Which point comes first in a cell is a matter of luck. In order, every run
// gives the same result.
@compute @workgroup_size(64)
fn in_order(
    @builtin(workgroup_id) w: vec3<u32>,
    @builtin(num_workgroups) groups_: vec3<u32>,
    @builtin(local_invocation_index) l: u32,
) {
    let c = index(w, groups_) * 64u + l;
    if c >= job.blocks * job.cells {
        return;
    }
    let from_ = atomicLoad(&first[c]);
    let end = min(atomicLoad(&first[c + 1u]), job.space);
    for (var i = from_ + 1u; i < end; i++) {
        let own = points[i];
        var j = i;
        while j > from_ && before(own, points[j - 1u]) {
            points[j] = points[j - 1u];
            j -= 1u;
        }
        points[j] = own;
    }
}
