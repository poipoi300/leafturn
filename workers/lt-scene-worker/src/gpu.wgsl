struct Uniforms {
    mvp: mat4x4<f32>,
    light: vec3<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

struct VertexOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec3<f32>,
    @location(1) normal: vec3<f32>,
}

@vertex
fn vs_main(
    @location(0) position: vec3<f32>,
    @location(1) color: vec3<f32>,
    @location(2) normal: vec3<f32>,
) -> VertexOut {
    var out: VertexOut;
    out.clip = uniforms.mvp * vec4<f32>(position, 1.0);
    out.color = color;
    out.normal = normal;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let shade = 0.28 + 0.72 * abs(dot(normalize(in.normal), uniforms.light));
    return vec4<f32>(in.color * shade, 1.0);
}
