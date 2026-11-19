// Inverse-maps every output pixel centre into the source, like the CPU
// reference compositor, and filters the same way: taps are decoded to linear
// light by the sRGB texture, premultiplied, interpolated, composited over the
// premultiplied background and un-premultiplied once for the sRGB target.

struct Params {
    // Linear part of the device-to-level map: x' = a·x + c·y + e, y' = b·x + d·y + f.
    abcd: vec4<f32>,
    // Translation (e, f) and the source size in texels.
    ef_size: vec4<f32>,
    // Premultiplied linear-light background.
    background: vec4<f32>,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var source: texture_2d<f32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4<f32>(corner * 2.0 - 1.0, 0.0, 1.0);
}

fn level_point(pixel_centre: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(
        params.abcd.x * pixel_centre.x + params.abcd.z * pixel_centre.y + params.ef_size.x,
        params.abcd.y * pixel_centre.x + params.abcd.w * pixel_centre.y + params.ef_size.y,
    );
}

fn inside(p: vec2<f32>) -> bool {
    return all(p >= vec2<f32>(0.0)) && all(p < params.ef_size.zw);
}

// The premultiplied texel at (x, y), clamped to the source edge.
fn tap(x: i32, y: i32) -> vec4<f32> {
    let last = vec2<i32>(params.ef_size.zw) - vec2<i32>(1);
    let texel = textureLoad(source, clamp(vec2<i32>(x, y), vec2<i32>(0), last), 0);
    return vec4<f32>(texel.rgb * texel.a, texel.a);
}

// Composites a premultiplied sample over the background and returns straight
// colour, which the sRGB target encodes.
fn over_background(sample: vec4<f32>) -> vec4<f32> {
    let mixed = sample + params.background * (1.0 - sample.a);
    if (mixed.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(mixed.rgb / mixed.a, mixed.a);
}

@fragment
fn fs_bilinear(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = level_point(position.xy);
    if (!inside(p)) {
        return over_background(vec4<f32>(0.0));
    }
    let s = p - vec2<f32>(0.5);
    let corner = floor(s);
    // Before the first texel centre the near tap is the edge itself.
    let weight = select(s - corner, vec2<f32>(0.0), corner < vec2<f32>(0.0));
    let x = max(i32(corner.x), 0);
    let y = max(i32(corner.y), 0);
    let top = mix(tap(x, y), tap(x + 1, y), weight.x);
    let bottom = mix(tap(x, y + 1), tap(x + 1, y + 1), weight.x);
    return over_background(mix(top, bottom, weight.y));
}

@fragment
fn fs_nearest(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = level_point(position.xy);
    if (!inside(p)) {
        return over_background(vec4<f32>(0.0));
    }
    let texel = vec2<i32>(floor(p));
    return over_background(tap(texel.x, texel.y));
}
