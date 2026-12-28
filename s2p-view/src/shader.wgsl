// Positions are in meters relative to the eye.

struct Globals {
    view_proj: mat4x4<f32>,
    forward: vec4<f32>,
    viewport: vec2<f32>,
    // Pixels per meter at one meter, or everywhere in a parallel view.
    focal_px: f32,
    parallel: f32,
    // Depth range of a parallel view, and distance to the target.
    parallel_depth: f32,
    view_distance: f32,
    near: f32,
    point_scale: f32,
    slice: vec2<f32>,
    height: vec2<f32>,
    color_mode: u32,
    hidden_count: u32,
    shading: u32,
    // How solid ghosts are; 0 if there are none.
    ghost: f32,
    background: vec4<f32>,
    // The limit box; its turn as cosine and sine.
    limit_center: vec4<f32>,
    limit_half: vec4<f32>,
    limit_turn: vec4<f32>,
    // Height ranges of hidden levels.
    hidden: array<vec4<f32>, 32>,
};

struct Cell {
    corner: vec3<f32>,
    // Average distance between the points drawn.
    spacing: f32,
    color: vec4<f32>,
};

struct Scan {
    // 1 visible, 2 has color, 4 has intensity.
    flags: u32,
    color: u32,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var<storage, read> scans: array<Scan>;
@group(1) @binding(0) var<uniform> cell: Cell;

const UNIT_M: f32 = 0.0001;
const MAX_POINT_PX: f32 = 9.0;
// Points are scattered at random. Squares twice as wide as the average
// distance leave 2% of a surface open; as wide as that distance, 37%.
// The same number is in engine.rs.
const COVER: f32 = 2.0;


const GONE: vec4<f32> = vec4<f32>(2.0, 2.0, 2.0, 1.0);

struct Colored {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) color: vec3<f32>,
};

fn in_hidden_level(z: f32) -> bool {
    for (var i = 0u; i < g.hidden_count; i++) {
        if z >= g.hidden[i].x && z < g.hidden[i].y {
            return true;
        }
    }
    return false;
}

fn is_cut_off(p: vec3<f32>) -> bool {
    let d = p - g.limit_center.xyz;
    let turned = vec3<f32>(
        dot(d.xy, g.limit_turn.xy),
        dot(d.xy, vec2<f32>(-g.limit_turn.y, g.limit_turn.x)),
        d.z,
    );
    return p.z < g.slice.x || p.z > g.slice.y || any(abs(turned) > g.limit_half.xyz);
}

fn ramp(t: f32) -> vec3<f32> {
    let stops = array<vec3<f32>, 5>(
        vec3<f32>(0.27, 0.25, 0.60),
        vec3<f32>(0.18, 0.55, 0.70),
        vec3<f32>(0.30, 0.75, 0.45),
        vec3<f32>(0.92, 0.80, 0.30),
        vec3<f32>(0.88, 0.38, 0.22),
    );
    let x = clamp(t, 0.0, 1.0) * 4.0;
    let i = min(u32(x), 3u);
    return mix(stops[i], stops[i + 1u], x - f32(i));
}

fn paint(raw: vec4<f32>, scan: Scan, z: f32) -> vec3<f32> {
    let has_color = (scan.flags & 2u) != 0u;
    let has_intensity = (scan.flags & 4u) != 0u;
    // Brightness as scanned, to keep detail visible under a flat color.
    var light = 0.7;
    if has_color {
        light = dot(raw.rgb, vec3<f32>(0.30, 0.59, 0.11));
    } else if has_intensity {
        light = raw.a;
    }
    switch g.color_mode {
        case 0u: {
            if has_color {
                return raw.rgb;
            }
            return vec3<f32>(light);
        }
        case 1u: {
            return vec3<f32>(select(light, raw.a, has_intensity));
        }
        case 2u: {
            return ramp((z - g.height.x) / max(g.height.y - g.height.x, 0.001));
        }
        case 3u: {
            return unpack4x8unorm(scan.color).rgb * (0.65 + 0.35 * light);
        }
        default: {
            return cell.color.rgb * (0.65 + 0.35 * light);
        }
    }
}

fn point(record: vec4<u32>, raw: vec4<f32>, offset: vec2<f32>) -> Colored {
    var out: Colored;
    let scan = scans[min(record.w, arrayLength(&scans) - 1u)];
    let p = cell.corner + vec3<f32>(record.xyz) * UNIT_M;
    if (scan.flags & 1u) == 0u || is_cut_off(p) || in_hidden_level(p.z) {
        out.pos = GONE;
        return out;
    }
    let clip = g.view_proj * vec4<f32>(p, 1.0);
    let size = clamp(cell.spacing * g.focal_px / clip.w * g.point_scale * COVER, 1.0, MAX_POINT_PX);

    out.pos = clip + vec4<f32>(offset * size * 2.0 / g.viewport * clip.w, 0.0, 0.0);
    out.color = paint(raw, scan, p.z);
    return out;
}

@vertex
fn dot_vertex(@location(0) record: vec4<u32>, @location(1) raw: vec4<f32>) -> Colored {
    return point(record, raw, vec2<f32>(0.0));
}

@vertex
fn square_vertex(
    @builtin(vertex_index) i: u32,
    @location(0) record: vec4<u32>,
    @location(1) raw: vec4<f32>,
) -> Colored {
    let corner = vec2<f32>(f32(i & 1u), f32(i >> 1u)) - 0.5;
    return point(record, raw, corner);
}

@fragment
fn flat_color(in: Colored) -> @location(0) vec4<f32> {
    return vec4<f32>(in.color, 1.0);
}

struct Solid {
    @builtin(position) pos: vec4<f32>,
    @location(0) p: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) @interpolate(flat) color: vec3<f32>,
};

@vertex
fn solid_vertex(
    @location(0) local: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) start: vec3<f32>,
    @location(3) run: vec3<f32>,
    @location(4) side: vec3<f32>,
    @location(5) up: vec3<f32>,
    @location(6) color: vec4<f32>,
) -> Solid {
    var out = on_screen(start + side * local.x + up * local.y + run * local.z);
    out.normal = normalize(side) * normal.x + normalize(up) * normal.y + normalize(run) * normal.z;
    out.color = color.rgb;
    return out;
}

@vertex
fn mesh_vertex(
    @location(0) local: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) offset: vec3<f32>,
    @location(3) color: vec4<f32>,
) -> Solid {
    var out = on_screen(local + offset);
    out.normal = normal;
    out.color = color.rgb;
    return out;
}

fn on_screen(p: vec3<f32>) -> Solid {
    var out: Solid;
    out.p = p;
    out.pos = g.view_proj * vec4<f32>(p, 1.0);
    // The scanned points lie on this surface. Moving it 1 cm closer keeps
    // them from showing through as noise.
    if g.parallel > 0.5 {
        out.pos.z += 0.01 / g.parallel_depth;
    } else {
        out.pos.z *= 1.0 + 0.01 / max(out.pos.w, 0.05);
    }
    return out;
}

@fragment
fn solid_color(in: Solid) -> @location(0) vec4<f32> {
    if is_cut_off(in.p) {
        discard;
    }
    let to_eye = select(-normalize(in.p), -g.forward.xyz, g.parallel > 0.5);
    let facing = abs(dot(normalize(in.normal), to_eye));
    // A touch of light from above separates tops from sides.
    let light = 0.42 + 0.50 * facing + 0.08 * in.normal.z;
    return vec4<f32>(in.color * light, 1.0);
}

@group(1) @binding(0) var scene_color: texture_2d<f32>;
@group(1) @binding(1) var scene_depth: texture_depth_2d;
// The same for the points of what is see-through, and for its models. Of
// each, only the nearest is drawn, so that many ghosts behind each other do
// not become a fog.
@group(1) @binding(2) var dust_color: texture_2d<f32>;
@group(1) @binding(3) var dust_depth: texture_depth_2d;
@group(1) @binding(4) var ghost_color: texture_2d<f32>;
@group(1) @binding(5) var ghost_depth: texture_depth_2d;

@vertex
fn screen_vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}

// Meters along the view direction; 0 where there is nothing.
fn range_at(depth: texture_depth_2d, px: vec2<i32>) -> f32 {
    let z = textureLoad(depth, clamp(px, vec2<i32>(0), vec2<i32>(g.viewport) - 1), 0);
    if z <= 0.0 {
        return 0.0;
    }
    if g.parallel > 0.5 {
        return (1.0 - z) * g.parallel_depth;
    }
    return g.near / z;
}

fn relative(range: f32) -> f32 {
    if g.parallel > 0.5 {
        return 1.44 * range / g.view_distance;
    }
    return log2(range);
}

// Eye-dome lighting: darker where the surroundings are closer.
fn shade(depth: texture_depth_2d, px: vec2<i32>, range: f32) -> f32 {
    if g.shading == 0u {
        return 1.0;
    }
    let here = relative(range);
    var sum = 0.0;
    for (var i = 0; i < 8; i++) {
        let angle = f32(i) * 0.785398;
        let near_px = px + vec2<i32>(round(vec2<f32>(cos(angle), sin(angle)) * 2.0));
        let r = range_at(depth, near_px);
        if r > 0.0 {
            sum += clamp(here - relative(r), 0.0, 0.05);
        }
    }
    return max(exp(-sum * 9.0), 0.25);
}

struct Finished {
    @location(0) color: vec4<f32>,
    @location(1) range: f32,
};

@fragment
fn finish(@builtin(position) pos: vec4<f32>) -> Finished {
    let px = vec2<i32>(pos.xy);
    var out: Finished;
    // The mouse meets what is solid first, and a ghost only if it is alone.
    out.range = range_at(scene_depth, px);
    var color = g.background.rgb;
    if out.range > 0.0 {
        color = textureLoad(scene_color, px, 0).rgb * shade(scene_depth, px, out.range);
    }
    if g.ghost > 0.0 {
        let solid = out.range;
        let dust = range_at(dust_depth, px);
        let model = range_at(ghost_depth, px);
        // From far to near.
        for (var i = 0; i < 2; i++) {
            let is_model = (i == 1) == (dust <= 0.0 || model < dust);
            let range = select(dust, model, is_model);
            if range <= 0.0 || (solid > 0.0 && range >= solid) {
                continue;
            }
            var own: vec3<f32>;
            if is_model {
                own = textureLoad(ghost_color, px, 0).rgb * shade(ghost_depth, px, range);
            } else {
                own = textureLoad(dust_color, px, 0).rgb * shade(dust_depth, px, range);
            }
            color = mix(color, own, g.ghost);
            if solid <= 0.0 {
                out.range = range;
            }
        }
    }
    out.color = vec4<f32>(color, 1.0);
    return out;
}
