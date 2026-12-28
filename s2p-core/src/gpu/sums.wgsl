// Turns the number of things in each cell, in `first`, into the place where each
// cell begins, for `total()` cells and the end of the last one. `next` gets the
// same, and `sums` is needed on the way.

// How many numbers one thread adds up.
const FAN: u32 = 1024u;

// Sums over `FAN` cells each, and over as many of those.
fn summed(k: u32) -> u32 {
    return select(0u, (total() + 1u + (FAN - 1u)) / FAN, k == 1u);
}

@compute @workgroup_size(64)
fn add_cells(@builtin(global_invocation_id) g: vec3<u32>) {
    let end = total() + 1u;
    if g.x >= summed(1u) {
        return;
    }
    var sum = 0u;
    for (var i = g.x * FAN; i < min((g.x + 1u) * FAN, end); i++) {
        sum += atomicLoad(&first[i]);
    }
    sums[g.x] = sum;
}

@compute @workgroup_size(64)
fn add_sums(@builtin(global_invocation_id) g: vec3<u32>) {
    let from_ = summed(1u);
    if g.x >= (from_ + (FAN - 1u)) / FAN {
        return;
    }
    var sum = 0u;
    for (var i = g.x * FAN; i < min((g.x + 1u) * FAN, from_); i++) {
        sum += sums[i];
    }
    sums[from_ + g.x] = sum;
}

@compute @workgroup_size(1)
fn start_sums() {
    let from_ = summed(1u);
    let n = (from_ + (FAN - 1u)) / FAN;
    var sum = 0u;
    for (var i = 0u; i < n; i++) {
        let own = sums[from_ + i];
        sums[from_ + i] = sum;
        sum += own;
    }
}

@compute @workgroup_size(64)
fn share_sums(@builtin(global_invocation_id) g: vec3<u32>) {
    let from_ = summed(1u);
    if g.x >= (from_ + (FAN - 1u)) / FAN {
        return;
    }
    var sum = sums[from_ + g.x];
    for (var i = g.x * FAN; i < min((g.x + 1u) * FAN, from_); i++) {
        let own = sums[i];
        sums[i] = sum;
        sum += own;
    }
}

@compute @workgroup_size(64)
fn share_cells(@builtin(global_invocation_id) g: vec3<u32>) {
    let end = total() + 1u;
    if g.x >= summed(1u) {
        return;
    }
    var sum = sums[g.x];
    for (var i = g.x * FAN; i < min((g.x + 1u) * FAN, end); i++) {
        let own = atomicLoad(&first[i]);
        atomicStore(&first[i], sum);
        atomicStore(&next[i], sum);
        sum += own;
    }
}
