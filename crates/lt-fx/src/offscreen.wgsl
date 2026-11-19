// Inverse-maps every output pixel centre into the source, like the CPU
// reference compositor. The source and target are sRGB textures, so
// filtering and the background mix happen in linear light.

struct Params {
    // Linear part of the device-to-level map: x' = a·x + c·y + e, y' = b·x + d·y + f.
    abcd: vec4<f32>,
    // Translation (e, f) and the source size in texels.
    ef_size: vec4<f32>,
    // Opaque linear-light background.
    background: vec4<f32>,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var source: texture_2d<f32>;
@group(0) @binding(2) var bilinear: sampler;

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

fn over_background(colour: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(colour.rgb * colour.a + params.background.rgb * (1.0 - colour.a), 1.0);
}

@fragment
fn fs_bilinear(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = level_point(position.xy);
    if (!inside(p)) {
        return params.background;
    }
    return over_background(textureSampleLevel(source, bilinear, p / params.ef_size.zw, 0.0));
}

@fragment
fn fs_nearest(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = level_point(position.xy);
    if (!inside(p)) {
        return params.background;
    }
    return over_background(textureLoad(source, vec2<i32>(floor(p)), 0));
}
