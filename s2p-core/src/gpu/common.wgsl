// What several searches use.

const TAU: f32 = 6.283185307;
const NO_DIRECTION: u32 = 0x80008000u;
const NONE: u32 = 0xffffffffu;

// Where the surface at a point faces, or nothing but zeros.
fn direction(w: u32) -> vec3<f32> {
    if w == NO_DIRECTION {
        return vec3<f32>(0.0);
    }
    let x = f32(bitcast<i32>(w << 16u) >> 16u) / 32767.0;
    let y = f32(bitcast<i32>(w) >> 16u) / 32767.0;
    let z = 1.0 - abs(x) - abs(y);
    if z < 0.0 {
        let sx = select(-1.0, 1.0, x >= 0.0);
        let sy = select(-1.0, 1.0, y >= 0.0);
        return normalize(vec3<f32>((1.0 - abs(y)) * sx, (1.0 - abs(x)) * sy, z));
    }
    return normalize(vec3<f32>(x, y, z));
}

fn random(seed: u32) -> u32 {
    let state = seed * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

// Which of so many equal parts of a circle a direction is in.
fn sector(x: f32, y: f32, parts_: u32) -> u32 {
    var turn = atan2(y, x) / TAU;
    if turn < 0.0 {
        turn += 1.0;
    }
    return min(u32(turn * f32(parts_)), parts_ - 1u);
}

// Groups to start for `n`, and that number.
fn groups(n: u32) -> vec4<u32> {
    return vec4<u32>(min(n, 65535u), (n + 65534u) / 65535u, 1u, n);
}

fn index(w: vec3<u32>, groups_: vec3<u32>) -> u32 {
    return w.x + w.y * groups_.x;
}
