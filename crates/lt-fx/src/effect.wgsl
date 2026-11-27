// The 14 NeeView effects, one fragment entry point each (Blur takes two).
// Every function mirrors `lt_raster::effect` operation for operation and
// reads the constants `lt_raster::effect::prepare` computed, so the two
// paths differ only where GPU arithmetic may: fused multiply-adds, and the
// precision WGSL allows `/`, `sqrt`, `sin` and `cos`. RFC 0178 has the
// formulas and the tolerance.
//
// Values are sRGB-encoded, 0 to 1. Colour effects read straight colour;
// spatial effects read premultiplied texels with edges clamped, Blur with
// transparent black beyond them. Outputs are straight colour quantized
// exactly as the CPU quantizes, so the BGRA8 target stores the same codes.

struct Stage {
    // Width, height, 1 / width, 1 / height.
    size: vec4<f32>,
    // The effect's 16 constants, slot n at c[n / 4][n % 4].
    c: array<vec4<f32>, 4>,
    // x: Blur's radius in pixels.
    taps: vec4<u32>,
    // Blur's weights for taps 0 to 100, tap n at weights[n / 4][n % 4].
    weights: array<vec4<f32>, 26>,
    // Colorize's gradient, straight RGBA.
    lut: array<vec4<f32>, 256>,
}

@group(0) @binding(0) var<uniform> stage: Stage;
@group(0) @binding(1) var input: texture_2d<f32>;

const PI: f32 = 3.1415927;
const TAU: f32 = 6.2831855;
const INV_TAU: f32 = 0.15915494;
// The shaders' own approximation of π, which bounds Color select's angle.
const UPSTREAM_PI: f32 = 3.14;

@vertex
fn vs_fullscreen(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4<f32>(corner * 2.0 - 1.0, 0.0, 1.0);
}

fn k(n: u32) -> f32 {
    return stage.c[n / 4u][n % 4u];
}

// ---- Shared helpers ------------------------------------------------------

fn quantize(v: vec4<f32>) -> vec4<f32> {
    return floor(clamp(v, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0 + 0.5) / 255.0;
}

// Straight colour out.
fn encode(rgba: vec4<f32>) -> vec4<f32> {
    return quantize(rgba);
}

// Premultiplied colour out as straight colour; no coverage is transparent.
fn encode_premultiplied(p: vec4<f32>) -> vec4<f32> {
    if (p.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    return quantize(vec4<f32>(p.r / p.a, p.g / p.a, p.b / p.a, p.a));
}

fn lerp4(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> {
    return a + (b - a) * t;
}

fn straight(x: i32, y: i32) -> vec4<f32> {
    return textureLoad(input, vec2<i32>(x, y), 0);
}

fn premultiplied(x: i32, y: i32) -> vec4<f32> {
    let t = textureLoad(input, vec2<i32>(x, y), 0);
    return vec4<f32>(t.r * t.a, t.g * t.a, t.b * t.a, t.a);
}

fn clamp_index(at: f32, len: f32) -> i32 {
    if (at > 0.0) {
        return i32(min(at, len - 1.0));
    }
    return 0;
}

// The premultiplied texel at a whole-texel position, edges clamped.
fn clamped(x: f32, y: f32) -> vec4<f32> {
    return premultiplied(clamp_index(x, stage.size.x), clamp_index(y, stage.size.y));
}

// Bilinear interpolation at texel-space (x, y), texel centres at whole
// numbers, edges clamped.
fn bilinear(x: f32, y: f32) -> vec4<f32> {
    let x0 = floor(x);
    let y0 = floor(y);
    let fx = x - x0;
    let fy = y - y0;
    let top = lerp4(clamped(x0, y0), clamped(x0 + 1.0, y0), fx);
    let bottom = lerp4(clamped(x0, y0 + 1.0), clamped(x0 + 1.0, y0 + 1.0), fx);
    return lerp4(top, bottom, fy);
}

// Bilinear interpolation at image-fraction (u, v).
fn sample(u: f32, v: f32) -> vec4<f32> {
    return bilinear(u * stage.size.x - 0.5, v * stage.size.y - 0.5);
}

fn weighted(rgb: vec3<f32>, w: vec3<f32>) -> f32 {
    return rgb.r * w.x + rgb.g * w.y + rgb.b * w.z;
}

const GREY: vec3<f32> = vec3<f32>(0.3, 0.59, 0.11);
const LUMA: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);

fn rgb_to_hsv(c: vec3<f32>) -> vec3<f32> {
    var p: vec4<f32>;
    if (c.g >= c.b) {
        p = vec4<f32>(c.g, c.b, 0.0, -1.0 / 3.0);
    } else {
        p = vec4<f32>(c.b, c.g, -1.0, 2.0 / 3.0);
    }
    var q: vec4<f32>;
    if (c.r >= p.x) {
        q = vec4<f32>(c.r, p.y, p.z, p.x);
    } else {
        q = vec4<f32>(p.x, p.y, p.w, c.r);
    }
    let d = q.x - min(q.w, q.y);
    let e = 1.0e-10;
    return vec3<f32>(abs(q.z + (q.w - q.y) / (6.0 * d + e)), d / (q.x + e), q.x);
}

fn hsv_channel(hsv: vec3<f32>, shift: f32) -> f32 {
    let p = abs(fract(hsv.x + shift) * 6.0 - 3.0);
    return hsv.z * (1.0 + (clamp(p - 1.0, 0.0, 1.0) - 1.0) * hsv.y);
}

fn hsv_to_rgb(hsv: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        hsv_channel(hsv, 1.0),
        hsv_channel(hsv, 2.0 / 3.0),
        hsv_channel(hsv, 1.0 / 3.0),
    );
}

// An angle wrapped into [-π, π) before sin and cos.
fn reduce(angle: f32) -> f32 {
    return fract(angle * INV_TAU + 0.5) * TAU - PI;
}

// ---- Colour effects ------------------------------------------------------

fn level_channel(channel: f32) -> f32 {
    var t: f32;
    if (k(2u) > 0.0) {
        t = select(0.0, 1.0, channel > k(0u));
    } else {
        t = clamp((channel - k(0u)) * k(1u), 0.0, 1.0);
    }
    var bias: f32;
    if (t < k(3u)) {
        bias = t * k(4u);
    } else if (k(7u) > 0.0) {
        bias = 1.0;
    } else {
        bias = (t - k(3u)) * k(5u) + k(6u);
    }
    return k(8u) + k(9u) * bias;
}

@fragment
fn fs_level(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let c = straight(i32(at.x), i32(at.y));
    return encode(vec4<f32>(level_channel(c.r), level_channel(c.g), level_channel(c.b), c.a));
}

fn toward(x: f32, amount: f32) -> f32 {
    var y: f32;
    if (amount < 0.0) {
        y = x + (0.0 - x) * -amount;
    } else {
        y = x + (1.0 - x) * (amount * x);
    }
    return clamp(y, 0.0, 1.0);
}

@fragment
fn fs_hsv(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let c = straight(i32(at.x), i32(at.y));
    let hsv = rgb_to_hsv(c.rgb);
    let rgb = hsv_to_rgb(vec3<f32>(fract(hsv.x + k(0u) + 1.0), toward(hsv.y, k(1u)), toward(hsv.z, k(2u))));
    return encode(vec4<f32>(rgb, c.a));
}

@fragment
fn fs_color_select(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let c = straight(i32(at.x), i32(at.y));
    let hsv = rgb_to_hsv(c.rgb);
    let distance = abs(fract(fract(k(0u) - hsv.x + 1.0) + 0.5) - 0.5);
    let beyond = distance - k(1u);
    var rad: f32;
    if (k(3u) > 0.0) {
        rad = select(0.0, UPSTREAM_PI, beyond > 0.0);
    } else {
        rad = clamp(beyond * k(2u), 0.0, UPSTREAM_PI);
    }
    let rgb = hsv_to_rgb(vec3<f32>(hsv.x, hsv.y * (cos(rad) * 0.5 + 0.5), hsv.z));
    return encode(vec4<f32>(rgb, c.a));
}

fn lut_entry(index: f32) -> vec4<f32> {
    return stage.lut[u32(clamp(index, 0.0, 255.0))];
}

@fragment
fn fs_colorize(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let c = straight(i32(at.x), i32(at.y));
    let weight = k(0u);
    let y = weighted(c.rgb, LUMA);
    let index = y * 256.0 - 0.5;
    let low = floor(index);
    let t = lerp4(lut_entry(low), lut_entry(low + 1.0), index - low);
    let cb = -0.1146 * t.r - 0.3854 * t.g + 0.5 * t.b;
    let cr = 0.5 * t.r - 0.4545 * t.g - 0.0455 * t.b;
    let preserved = clamp(
        vec3<f32>(y + 1.5748 * cr, y - 0.1873 * cb - 0.4681 * cr, y + 1.8556 * cb),
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
    return encode(vec4<f32>(
        t.r + (preserved.r - t.r) * weight,
        t.g + (preserved.g - t.g) * weight,
        t.b + (preserved.b - t.b) * weight,
        c.a * t.a,
    ));
}

fn adjust(colour: vec4<f32>, saturation: f32, intensity: f32) -> vec4<f32> {
    let grey = weighted(colour.rgb, GREY);
    return (vec4<f32>(grey) + (colour - vec4<f32>(grey)) * saturation) * intensity;
}

// Bloom.ps runs on all four channels of the premultiplied sample; its result
// is premultiplied, each channel clamped as WPF's render target does.
@fragment
fn fs_bloom(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let c = premultiplied(i32(at.x), i32(at.y));
    var bloom = vec4<f32>(0.0);
    if (k(2u) <= 0.0) {
        bloom = clamp((c - vec4<f32>(k(0u))) * k(1u), vec4<f32>(0.0), vec4<f32>(1.0));
    }
    bloom = adjust(bloom, k(6u), k(4u));
    let base = adjust(c, k(5u), k(3u));
    let p = base * (1.0 - clamp(bloom, vec4<f32>(0.0), vec4<f32>(1.0))) + bloom;
    return encode_premultiplied(clamp(p, vec4<f32>(0.0), vec4<f32>(1.0)));
}

@fragment
fn fs_monochrome(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let c = straight(i32(at.x), i32(at.y));
    let grey = weighted(c.rgb, GREY);
    let alpha = k(3u);
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    return encode(vec4<f32>(grey * k(0u) / alpha, grey * k(1u) / alpha, grey * k(2u) / alpha, c.a * alpha));
}

@fragment
fn fs_color_tone(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let c = straight(i32(at.x), i32(at.y));
    let light = vec3<f32>(k(4u), k(5u), k(6u));
    let dark = vec3<f32>(k(8u), k(9u), k(10u));
    let lit = light * c.rgb;
    let grey = weighted(lit, GREY);
    let muted = lit + (vec3<f32>(grey) - lit) * k(0u);
    let middle = dark + (light - dark) * grey;
    return encode(vec4<f32>(muted + (middle - muted) * k(1u), c.a));
}

// ---- Spatial effects -----------------------------------------------------

@fragment
fn fs_sharpen(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let amount = k(0u);
    let offset = k(1u);
    let u = at.x * stage.size.z;
    let v = at.y * stage.size.w;
    let centre = premultiplied(i32(at.x), i32(at.y));
    let minus = sample(u - offset, v - offset);
    let plus = sample(u + offset, v + offset);
    let rgb = centre.rgb + minus.rgb * amount - plus.rgb * amount;
    return encode_premultiplied(vec4<f32>(rgb, centre.a));
}

fn relief(p: vec4<f32>, amount: f32) -> f32 {
    // The shipped shader adds `r + g + b / 3`: only blue is divided.
    return (amount * p.g + amount * p.r) + amount * p.b * (1.0 / 3.0);
}

@fragment
fn fs_embossed(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let amount = k(0u);
    let offset = k(1u);
    let u = at.x * stage.size.z;
    let v = at.y * stage.size.w;
    let alpha = premultiplied(i32(at.x), i32(at.y)).a;
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    let minus = relief(sample(u - offset, v - offset), amount);
    let plus = relief(sample(u + offset, v + offset), amount);
    return encode(vec4<f32>(
        (k(4u) - minus) + plus,
        (k(5u) - minus) + plus,
        (k(6u) - minus) + plus,
        alpha,
    ));
}

@fragment
fn fs_pixelate(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let row = floor(at.y * k(1u));
    let odd = (u32(row) & 1u) == 1u;
    let shift = select(0.0, k(2u), odd);
    let column = floor((at.x + shift) * k(0u));
    return encode_premultiplied(bilinear((column + 0.5) * k(3u) - 0.5, (row + 0.5) * k(4u) - 0.5));
}

@fragment
fn fs_magnify(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let u = at.x * stage.size.z;
    let v = at.y * stage.size.w;
    let dx = (at.x - k(12u)) * stage.size.z;
    let dy = (at.y - k(13u)) * stage.size.w;
    let distance = sqrt(dx * dx + dy * dy);
    var su = u;
    var sv = v;
    if (distance < k(4u)) {
        let mu = dx * k(2u) + k(0u);
        let mv = dy * k(2u) + k(1u);
        if (distance >= k(3u)) {
            let t = (distance - k(3u)) * k(5u);
            let weight = (cos(PI * t) + 1.0) * 0.5;
            su = u + (mu - u) * weight;
            sv = v + (mv - v) * weight;
        } else {
            su = mu;
            sv = mv;
        }
    }
    return encode_premultiplied(sample(su, sv));
}

@fragment
fn fs_ripple(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let dx = (at.x - k(12u)) * stage.size.z;
    let dy = (at.y - k(13u)) * stage.size.w;
    let distance = sqrt(dx * dx + dy * dy);
    let angle = reduce(k(3u) * distance + k(4u));
    let sine = sin(angle);
    let cosine = cos(angle);
    var falloff = clamp(1.0 - distance, 0.0, 1.0);
    falloff = falloff * falloff;
    let reach = distance + k(2u) * sine * falloff;
    let light = clamp(cosine * falloff, 0.0, 1.0) * 0.2 + 0.8;
    var ux = 1.0;
    var uy = 0.0;
    if (distance > 0.0) {
        ux = dx / distance;
        uy = dy / distance;
    }
    let s = sample(k(0u) + reach * ux, k(1u) + reach * uy);
    return encode_premultiplied(vec4<f32>(s.r * light, s.g * light, s.b * light, s.a));
}

@fragment
fn fs_swirl(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let dx = (at.x - k(12u)) * stage.size.z;
    let dy = (at.y - k(13u)) * stage.size.w;
    let distance = sqrt(dx * dx + dy * dy);
    let angle = reduce(k(2u) * distance);
    let sine = sin(angle);
    let cosine = cos(angle);
    return encode_premultiplied(sample(k(0u) + (dx * cosine - dy * sine), k(1u) + (dx * sine + dy * cosine)));
}

// ---- Blur ----------------------------------------------------------------

fn tap_weight(n: u32) -> f32 {
    return stage.weights[n / 4u][n % 4u];
}

// Both passes walk the offsets from -radius to radius, the order the CPU
// adds taps in, so every lane reads the same weight at each step. Taps
// beyond the edge are transparent and skipped, adding nothing.

// Across each row of the source into an f32 target, premultiplied and
// unrounded.
@fragment
fn fs_blur_across(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let x = i32(at.x);
    let y = i32(at.y);
    let radius = i32(stage.taps.x);
    let width = i32(stage.size.x);
    var sum = vec4<f32>(0.0);
    for (var offset = -radius; offset <= radius; offset++) {
        let tap = x + offset;
        if (tap >= 0 && tap < width) {
            sum += tap_weight(u32(abs(offset))) * premultiplied(tap, y);
        }
    }
    return sum;
}

// Down each column of the row pass's sums, then out as straight colour.
@fragment
fn fs_blur_down(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let x = i32(at.x);
    let y = i32(at.y);
    let radius = i32(stage.taps.x);
    let height = i32(stage.size.y);
    var sum = vec4<f32>(0.0);
    for (var offset = -radius; offset <= radius; offset++) {
        let tap = y + offset;
        if (tap >= 0 && tap < height) {
            sum += tap_weight(u32(abs(offset))) * textureLoad(input, vec2<i32>(x, tap), 0);
        }
    }
    return encode_premultiplied(sum);
}
