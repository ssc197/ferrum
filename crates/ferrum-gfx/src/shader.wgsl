// Ferrum UI shaders: one instanced SDF quad pipeline and one instanced glyph/image pipeline.
// All positions are physical pixels, origin top-left. Output is premultiplied alpha.

struct Globals {
    viewport: vec2<f32>,
    // bit 0: render target is an *Srgb format (hardware encodes) -> convert colors to linear.
    flags: u32,
    // Text contrast boost (0 = none).
    text_contrast: f32,
};

@group(0) @binding(0) var<uniform> g: Globals;

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

// Straight sRGB color -> premultiplied color in the target's space.
fn premul(c: vec4<f32>) -> vec4<f32> {
    var rgb = c.rgb;
    if ((g.flags & 1u) != 0u) {
        rgb = srgb_to_linear(rgb);
    }
    return vec4<f32>(rgb * c.a, c.a);
}

fn to_clip(pos: vec2<f32>) -> vec4<f32> {
    let ndc = pos / g.viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
    return vec4<f32>(ndc, 0.0, 1.0);
}

fn corner(vi: u32) -> vec2<f32> {
    return vec2<f32>(f32(vi & 1u), f32(vi >> 1u));
}

fn clip_alpha(p: vec2<f32>, clip: vec4<f32>) -> f32 {
    let inside = p.x >= clip.x && p.y >= clip.y && p.x < clip.z && p.y < clip.w;
    return select(0.0, 1.0, inside);
}

// ---------------------------------------------------------------- quads

struct QuadIn {
    @location(0) bounds: vec4<f32>,
    @location(1) rect: vec4<f32>,
    @location(2) clip: vec4<f32>,
    @location(3) color: vec4<f32>,
    @location(4) border_color: vec4<f32>,
    // radius, border width, blur sigma | line width, kind (0 rect, 1 shadow, 2 line)
    @location(5) params: vec4<f32>,
};

struct QuadOut {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) clip: vec4<f32>,
    @location(2) @interpolate(flat) color: vec4<f32>,
    @location(3) @interpolate(flat) border_color: vec4<f32>,
    @location(4) @interpolate(flat) params: vec4<f32>,
};

@vertex
fn vs_quad(@builtin(vertex_index) vi: u32, q: QuadIn) -> QuadOut {
    var o: QuadOut;
    let pos = q.bounds.xy + corner(vi) * q.bounds.zw;
    o.position = to_clip(pos);
    o.rect = q.rect;
    o.clip = q.clip;
    o.color = premul(q.color);
    o.border_color = premul(q.border_color);
    o.params = q.params;
    return o;
}

fn sd_round_box(p: vec2<f32>, half: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - half + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn sd_segment_box(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>, th: f32) -> f32 {
    let l = max(length(b - a), 0.0001);
    let d = (b - a) / l;
    var q = p - (a + b) * 0.5;
    q = vec2<f32>(d.x * q.x + d.y * q.y, -d.y * q.x + d.x * q.y);
    q = abs(q) - vec2<f32>(l, th) * 0.5;
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0);
}

fn gaussian(x: f32, sigma: f32) -> f32 {
    return exp(-(x * x) / (2.0 * sigma * sigma)) / (2.5066283 * sigma);
}

fn erf2(x: vec2<f32>) -> vec2<f32> {
    let s = sign(x);
    let a = abs(x);
    var r = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    r = r * r;
    return s - s / (r * r);
}

fn shadow_x(x: f32, y: f32, sigma: f32, corner_r: f32, half: vec2<f32>) -> f32 {
    let delta = min(half.y - corner_r - abs(y), 0.0);
    let curved = half.x - corner_r + sqrt(max(0.0, corner_r * corner_r - delta * delta));
    let integral = 0.5 + 0.5 * erf2((x + vec2<f32>(-curved, curved)) * (0.70710678 / sigma));
    return integral.y - integral.x;
}

// Evan Wallace's analytic blurred rounded rectangle.
fn rounded_box_shadow(lower: vec2<f32>, upper: vec2<f32>, point: vec2<f32>, sigma: f32, corner_r: f32) -> f32 {
    let center = (lower + upper) * 0.5;
    let half = (upper - lower) * 0.5;
    let p = point - center;
    let low = p.y - half.y;
    let high = p.y + half.y;
    let start = clamp(-3.0 * sigma, low, high);
    let end = clamp(3.0 * sigma, low, high);
    let step = (end - start) / 4.0;
    var y = start + step * 0.5;
    var value = 0.0;
    for (var i = 0; i < 4; i++) {
        value += shadow_x(p.x, p.y - y, sigma, corner_r, half) * gaussian(y, sigma) * step;
        y += step;
    }
    return value;
}

@fragment
fn fs_quad(o: QuadOut) -> @location(0) vec4<f32> {
    let p = o.position.xy;
    let ca = clip_alpha(p, o.clip);
    if (ca <= 0.0) {
        discard;
    }
    let kind = u32(o.params.w + 0.5);
    if (kind == 1u) {
        let sigma = max(o.params.z, 0.5);
        let half = o.rect.zw * 0.5;
        let r = min(o.params.x, min(half.x, half.y));
        let a = rounded_box_shadow(o.rect.xy, o.rect.xy + o.rect.zw, p, sigma, r);
        return o.color * clamp(a, 0.0, 1.0);
    }
    if (kind == 2u) {
        let d = sd_segment_box(p, o.rect.xy, o.rect.zw, o.params.z);
        return o.color * clamp(0.5 - d, 0.0, 1.0);
    }
    let half = o.rect.zw * 0.5;
    let center = o.rect.xy + half;
    let r = min(o.params.x, min(half.x, half.y));
    let d = sd_round_box(p - center, half, r);
    let outer = clamp(0.5 - d, 0.0, 1.0);
    var c = o.color;
    let bw = o.params.y;
    if (bw > 0.0) {
        let ih = half - vec2<f32>(bw);
        var t = 1.0;
        if (ih.x > 0.0 && ih.y > 0.0) {
            let di = sd_round_box(p - center, ih, max(r - bw, 0.0));
            t = clamp(0.5 + di, 0.0, 1.0);
        }
        c = mix(o.color, o.border_color, t);
    }
    return c * outer;
}

// ---------------------------------------------------------------- glyphs & images

@group(1) @binding(0) var mask_tex: texture_2d<f32>;
@group(1) @binding(1) var color_tex: texture_2d<f32>;
@group(1) @binding(2) var samp: sampler;

struct GlyphIn {
    @location(0) bounds: vec4<f32>,
    @location(1) uv: vec4<f32>,
    @location(2) clip: vec4<f32>,
    @location(3) color: vec4<f32>,
    // kind (0 mask glyph, 1 color glyph, 2 image), opacity
    @location(4) params: vec4<f32>,
};

struct GlyphOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) clip: vec4<f32>,
    @location(2) @interpolate(flat) color: vec4<f32>,
    @location(3) @interpolate(flat) params: vec4<f32>,
    @location(4) @interpolate(flat) lum: f32,
};

@vertex
fn vs_glyph(@builtin(vertex_index) vi: u32, gi: GlyphIn) -> GlyphOut {
    var o: GlyphOut;
    let c = corner(vi);
    o.position = to_clip(gi.bounds.xy + c * gi.bounds.zw);
    o.uv = gi.uv.xy + c * gi.uv.zw;
    o.clip = gi.clip;
    o.color = premul(gi.color);
    o.params = gi.params;
    o.lum = dot(gi.color.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    return o;
}

@fragment
fn fs_glyph(o: GlyphOut) -> @location(0) vec4<f32> {
    let mdim = vec2<f32>(textureDimensions(mask_tex));
    let cdim = vec2<f32>(textureDimensions(color_tex));
    let m = textureSample(mask_tex, samp, o.uv / mdim).r;
    let col = textureSample(color_tex, samp, o.uv / cdim);
    let ca = clip_alpha(o.position.xy, o.clip);
    if (ca <= 0.0) {
        discard;
    }
    let kind = u32(o.params.x + 0.5);
    if (kind == 0u) {
        // Light text on dark backgrounds looks thin when blended in sRGB space;
        // boost coverage proportionally to text brightness.
        let k = g.text_contrast * o.lum;
        let a = m * (k + 1.0) / (m * k + 1.0);
        return o.color * a;
    }
    // Color glyphs / images are stored premultiplied.
    return col * o.params.y;
}
