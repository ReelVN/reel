alias PaintVertexColor = vec4<f32>;
struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: PaintVertexColor,
    @location(2) @interpolate(flat) source_window: vec4<f32>,
};
@vertex fn vertex(@location(0) position: vec2<f32>, @location(1) uv: vec2<f32>, @location(2) color: vec4<f32>, @location(3) source_window: vec4<f32>) -> VertexOut {
    var out: VertexOut;
    out.position = vec4(position, 0.0, 1.0);
    out.uv = uv;
    out.color = color;
    out.source_window = source_window;
    return out;
}
@group(1) @binding(0) var image: texture_2d<f32>;
@group(1) @binding(1) var image_sampler: sampler;
struct ImageAppearance {
    top_left: vec4<f32>,
    top_right: vec4<f32>,
    bottom_right: vec4<f32>,
    bottom_left: vec4<f32>,
    // x.w: plain=0, image=1, gradient paint=2, packed alpha=3, linear-channel packed alpha=4, blurred rounded rect=5.
    x: vec4<f32>,
    y: vec4<f32>,
    gain_saturation: vec4<f32>,
    offset_enabled: vec4<f32>,
    // Logical extent in texture space. w selects nearest sampling.
    texel_layout: vec4<f32>,
    // Original canvas origin and signed extent. Negative marks a repeating axis.
    // Zero means the complete physical texture uses its ordinary sampler.
    view_bounds: vec4<f32>,
}
@group(0) @binding(0) var<uniform> appearance: ImageAppearance;
fn erf7(x: f32) -> f32 {
    let s = x * 1.1283791670955126;
    let xx = s * s;
    let t = s + (0.24295 + (0.03395 + 0.0104 * xx) * xx) * (s * xx);
    return t / sqrt(1.0 + t * t);
}
fn blurred_rounded_rect(position: vec2<f32>) -> vec4<f32> {
    let p = vec2<f32>(
        dot(appearance.x.xyz, vec3<f32>(position, 1.0)),
        dot(appearance.y.xyz, vec3<f32>(position, 1.0)),
    );
    let half = appearance.top_right.xy;
    let radius = appearance.top_right.z;
    let sigma = appearance.top_right.w;
    let inv_s = 0.7071067811865475 / sigma;
    if radius <= 0.001 {
        let ax = 0.5 * (erf7((half.x - p.x) * inv_s) + erf7((half.x + p.x) * inv_s));
        let ay = 0.5 * (erf7((half.y - p.y) * inv_s) + erf7((half.y + p.y) * inv_s));
        return appearance.top_left * clamp(ax * ay, 0.0, 1.0);
    }
    let inner_y = half.y - radius;
    let inner_x = half.x - radius;
    var cov = 0.0;
    if inner_y > 0.0 {
        let ax = 0.5 * (erf7((half.x - p.x) * inv_s) + erf7((half.x + p.x) * inv_s));
        let ay = 0.5 * (erf7((inner_y - p.y) * inv_s) - erf7((-inner_y - p.y) * inv_s));
        cov += ax * ay;
    }
    // Integrate top and bottom rounded caps with 4-point midpoint quadrature.
    let window = 3.0 * sigma;
    let inv_sqrt_2pi_sigma = 0.3989422804014327 / sigma;
    for (var cap = 0; cap < 2; cap = cap + 1) {
        let lo_raw = select(-half.y, inner_y, cap == 1);
        let hi_raw = select(-inner_y, half.y, cap == 1);
        let lo = max(lo_raw, p.y - window);
        let hi = min(hi_raw, p.y + window);
        if hi > lo {
            let step = (hi - lo) * 0.25;
            for (var i = 0; i < 4; i = i + 1) {
                let y = lo + (f32(i) + 0.5) * step;
                let dy = abs(y) - inner_y;
                let wx = inner_x + sqrt(max(0.0, radius * radius - dy * dy));
                let ax = 0.5 * (erf7((wx - p.x) * inv_s) + erf7((wx + p.x) * inv_s));
                let d = (y - p.y) / sigma;
                let gy = exp(-0.5 * d * d) * inv_sqrt_2pi_sigma;
                cov += ax * gy * step;
            }
        }
    }
    return appearance.top_left * clamp(cov, 0.0, 1.0);
}
// Stops interpolate in their declared space before entering linear composition.
fn linear_paint(position: vec2<f32>) -> vec4<f32> {
    var t = dot(appearance.x.xyz, vec3<f32>(position, 1.0));
    if appearance.y.x == 1.0 {
        t = fract(t);
    } else if appearance.y.x == 2.0 {
        t = 1.0 - abs((t - 2.0 * floor(t * 0.5)) - 1.0);
    } else {
        t = clamp(t, 0.0, 1.0);
    }
    let start = appearance.gain_saturation.x;
    let end = appearance.gain_saturation.y;
    var u: f32;
    if start == end {
        u = select(0.0, 1.0, t >= end);
    } else {
        u = clamp((t - start) / (end - start), 0.0, 1.0);
    }
    let color = mix(appearance.top_left, appearance.top_right, u);
    if color.a == 0.0 { return vec4<f32>(0.0); }
    if appearance.y.y == 0.0 && appearance.y.z != 0.0 { return color; }
    var rgb = color.rgb;
    if appearance.y.z != 0.0 { rgb /= color.a; }
    if appearance.y.y != 0.0 {
        let magnitude = abs(rgb);
        rgb = sign(rgb) * select(pow((magnitude + 0.055) / 1.055, vec3<f32>(2.4)),
            magnitude / 12.92, magnitude <= vec3<f32>(0.04045));
    }
    return vec4<f32>(rgb * color.a, color.a);
}
fn tint(v: VertexOut, pixel: vec4<f32>) -> vec4<f32> {
    if appearance.x.w == 0.0 { return pixel; }
    if appearance.x.w == 2.0 { return pixel * linear_paint(v.position.xy); }
    if appearance.x.w == 5.0 { return pixel * blurred_rounded_rect(v.position.xy); }
    var tinted = pixel;
    if appearance.y.w != 0.0 {
        let position = vec3<f32>(v.position.xy, 1.0);
        let x = clamp(dot(appearance.x.xyz, position), 0.0, 1.0);
        let y = clamp(dot(appearance.y.xyz, position), 0.0, 1.0);
        tinted *= mix(mix(appearance.top_left, appearance.top_right, x),
            mix(appearance.bottom_left, appearance.bottom_right, x), y);
    }
    if appearance.offset_enabled.w == 0.0 { return tinted; }
    if tinted.a == 0.0 { return tinted; }
    // Zero gain makes the adjusted RGB independent of the sampled/tinted RGB.
    // Preserve the preceding gradient alpha and the ordinary transfer curve.
    if all(appearance.gain_saturation.xyz == vec3<f32>(0.0)) {
        let adjusted = clamp(appearance.offset_enabled.xyz, vec3<f32>(0.0), vec3<f32>(1.0));
        let linear = select(pow((adjusted + 0.055) / 1.055, vec3<f32>(2.4)),
            adjusted / 12.92, adjusted <= vec3<f32>(0.04045));
        return vec4<f32>(linear * tinted.a, tinted.a);
    }
    let linear = max(tinted.rgb / tinted.a, vec3<f32>(0.0));
    let srgb = select(1.055 * pow(linear, vec3<f32>(1.0 / 2.4)) - 0.055,
        12.92 * linear, linear <= vec3<f32>(0.0031308));
    let gray = dot(srgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    let saturated = vec3<f32>(gray) + appearance.gain_saturation.w * (srgb - vec3<f32>(gray));
    let adjusted = clamp(saturated * appearance.gain_saturation.xyz + appearance.offset_enabled.xyz,
        vec3<f32>(0.0), vec3<f32>(1.0));
    let adjusted_linear = select(pow((adjusted + 0.055) / 1.055, vec3<f32>(2.4)),
        adjusted / 12.92, adjusted <= vec3<f32>(0.04045));
    return vec4<f32>(adjusted_linear * tinted.a, tinted.a);
}
// Clamp at sampling time, leaving interpolated UVs and 1:1 pixel centers unchanged.
// Chroma planes use the same normalized window and their own half-texel size.
fn source_uv(v: VertexOut, dimensions: vec2<u32>) -> vec2<f32> {
    let low = v.source_window.xy;
    let span = abs(v.source_window.zw);
    let high = low + span;
    let packed_alpha = appearance.x.w >= 3.0;
    let half_texel = 0.5 / vec2<f32>(dimensions);
    let has_view = all(abs(appearance.view_bounds.zw) > vec2<f32>(0.0));
    let view_low = select(vec2<f32>(0.0), appearance.view_bounds.xy, has_view);
    let view_extent = select(vec2<f32>(1.0), abs(appearance.view_bounds.zw), has_view);
    var texture_high = view_low + view_extent - half_texel;
    if packed_alpha { texture_high.y = view_low.y + appearance.texel_layout.y * 0.5 - half_texel.y; }
    let texture_low = view_low + half_texel;
    if any(span <= vec2<f32>(0.0)) {
        var uv = v.uv;
        if has_view && all(v.source_window == vec4<f32>(0.0)) {
            let wrapped = view_low + fract((uv - view_low) / view_extent) * view_extent;
            uv = select(uv, wrapped, appearance.view_bounds.zw < vec2<f32>(0.0));
        }
        if packed_alpha || has_view { return clamp(uv, texture_low, texture_high); }
        return v.uv;
    }
    var uv = v.uv;
    if any(v.source_window.zw < vec2<f32>(0.0)) {
        let wrapped = low + fract((uv - low) / span) * span;
        uv = select(uv, wrapped, v.source_window.zw < vec2<f32>(0.0));
    }
    let inset = min(half_texel, span * 0.5);
    // Regional repetition is already resolved above. Even a repeating sampler
    // must pad the physical texture when the authored region crosses its edge.
    return clamp(clamp(uv, low + inset, high - inset), texture_low, texture_high);
}
// Restore transparent pixels removed at export, including the bilinear footprint.
fn artwork(uv: vec2<f32>) -> vec4<f32> {
    let sample = textureSampleLevel(image, image_sampler, uv, 0.0);
    if appearance.view_bounds.z == 0.0 { return sample; }
    if appearance.texel_layout.w == 1.0 {
        return select(vec4<f32>(0.0), sample, all(uv >= vec2<f32>(0.0)) && all(uv < vec2<f32>(1.0)));
    }
    // Match the sampler’s eight fractional bits at a transparent boundary.
    let edge = round(saturate(min(uv, 1.0 - uv) * vec2<f32>(textureDimensions(image)) + 0.5)*256.0)/256.0;
    return sample * (edge.x * edge.y);
}
// Whole-image repetition wraps the original canvas, including transparent margins.
fn repeat_color(v: VertexOut, uv: vec2<f32>, base: vec4<f32>) -> vec4<f32> {
    let bounds = appearance.view_bounds;
    if any(v.source_window != vec4<f32>(0.0)) || !all(abs(bounds.zw) > vec2<f32>(0.0))
        || !any(bounds.zw < vec2<f32>(0.0)) || appearance.texel_layout.w == 1.0 || appearance.x.w >= 3.0 {
        return base;
    }
    let dimensions = vec2<f32>(textureDimensions(image));
    let extent = abs(bounds.zw);
    let period = extent * dimensions;
    let at = fract((v.uv - bounds.xy) / extent) * period;
    let repeated = select(vec2<f32>(0.0), max(vec2<f32>(0.0), vec2<f32>(0.5) - min(at, period - at)), bounds.zw < vec2<f32>(0.0));
    let weights = select(vec2<f32>(0.0), repeated, period > vec2<f32>(1.0));
    let half_texel = 0.5 / dimensions;
    let opposite = select(bounds.xy + half_texel, bounds.xy + extent - half_texel, at < period * 0.5);
    var color = base;
    if weights.x > 0.0 {
        let edge = artwork(vec2<f32>(opposite.x, uv.y));
        color = mix(color, edge, weights.x);
    }
    if weights.y > 0.0 {
        var edge = artwork(vec2<f32>(uv.x, opposite.y));
        if weights.x > 0.0 {
            edge = mix(edge, artwork(opposite), weights.x);
        }
        color = mix(color, edge, weights.y);
    }
    return color;
}
// RGBA textures store linear premultiplied pixels. Recover each mask texel's
// encoded red before interpolation so coverage keeps its original linear scale.
fn encoded_red(at: vec2<i32>) -> f32 {
    if any(at < vec2<i32>(0)) || any(at >= vec2<i32>(textureDimensions(image))) { return 0.0; }
    let pixel = textureLoad(image, at, 0);
    if pixel.a == 0.0 { return 0.0; }
    let red = max(pixel.r / pixel.a, 0.0);
    if appearance.x.w == 4.0 { return clamp(red, 0.0, 1.0); }
    return clamp(select(1.055 * pow(red, 1.0 / 2.4) - 0.055, 12.92 * red, red <= 0.0031308), 0.0, 1.0);
}
fn image_alpha(uv: vec2<f32>) -> f32 {
    let size = vec2<i32>(textureDimensions(image));
    let has_view = all(abs(appearance.view_bounds.zw) > vec2<f32>(0.0));
    let view_low = select(vec2<i32>(0), vec2<i32>(round(appearance.view_bounds.xy * vec2<f32>(size))), has_view);
    let view_high = select(size - 1, vec2<i32>(round((appearance.view_bounds.xy + abs(appearance.view_bounds.zw)) * vec2<f32>(size))) - 1, has_view);
    if appearance.texel_layout.w == 1.0 {
        let at = clamp(vec2<i32>(floor(uv * vec2<f32>(size))), view_low, view_high);
        return encoded_red(at);
    }
    let pixel = uv * vec2<f32>(size) - 0.5;
    let base = vec2<i32>(floor(pixel));
    let low = clamp(base, view_low, view_high);
    let high = clamp(base + 1, view_low, view_high);
    let t = fract(pixel);
    return mix(mix(encoded_red(low),
                   encoded_red(vec2<i32>(high.x, low.y)), t.x),
               mix(encoded_red(vec2<i32>(low.x, high.y)),
                   encoded_red(high), t.x), t.y);
}
@fragment fn fragment(v: VertexOut) -> @location(0) vec4<f32> {
    let uv = source_uv(v, textureDimensions(image));
    var pixel = repeat_color(v, uv, artwork(uv));
    if appearance.x.w >= 3.0 {
        let alpha = image_alpha(uv + vec2<f32>(0.0, appearance.texel_layout.y * 0.5));
        var color = vec3<f32>(0.0);
        if pixel.a > 0.0 { color = pixel.rgb / pixel.a; }
        pixel = vec4<f32>(color * alpha, alpha);
    }
    return tint(v, pixel * v.color);
}
// Glyph atlas alpha is linear coverage; expand the single sampled channel
// before the existing premultiplied color and gradient operations.
@fragment fn fragment_coverage(v: VertexOut) -> @location(0) vec4<f32> {
    let alpha = textureSample(image, image_sampler, v.uv).r;
    return tint(v, vec4<f32>(alpha) * v.color);
}
@group(1) @binding(3) var chroma_u: texture_2d<f32>;
@group(1) @binding(4) var chroma_v: texture_2d<f32>;
struct VideoColor {
    r: vec4<f32>, g: vec4<f32>, b: vec4<f32>, transfer: vec4<f32>,
}
@group(0) @binding(1) var<uniform> video_color: VideoColor;
fn video_chroma(v: VertexOut, offset: vec2<f32>) -> vec2<f32> {
    let uv = textureSample(chroma_u, image_sampler, source_uv(v, textureDimensions(chroma_u)) + offset);
    if video_color.transfer.y == 1.0 { return uv.rg; }
    return vec2<f32>(uv.r, textureSample(chroma_v, image_sampler, source_uv(v, textureDimensions(chroma_v)) + offset).r);
}
@fragment fn fragment_yuv(v: VertexOut) -> @location(0) vec4<f32> {
    let chroma = video_chroma(v, vec2<f32>(0.0));
    let yuv = vec4<f32>(textureSample(image, image_sampler, source_uv(v, textureDimensions(image))).r,
        chroma, 1.0);
    let rgb = clamp(vec3<f32>(dot(video_color.r, yuv), dot(video_color.g, yuv), dot(video_color.b, yuv)), vec3<f32>(0.0), vec3<f32>(1.0));
    var linear: vec3<f32>;
    if video_color.transfer.x == 1.0 {
        linear = select(pow((rgb + 0.055) / 1.055, vec3<f32>(2.4)), rgb / 12.92, rgb <= vec3<f32>(0.04045));
    } else {
        linear = select(pow((rgb + 0.099) / 1.099, vec3<f32>(1.0 / 0.45)), rgb / 4.5, rgb < vec3<f32>(0.081));
    }
    var alpha = 1.0;
    if appearance.x.w == 3.0 {
        let offset = vec2<f32>(0.0, 0.5);
        let y = textureSample(image, image_sampler, source_uv(v, textureDimensions(image)) + offset).r;
        let red_chroma = video_chroma(v, offset);
        alpha = clamp(dot(video_color.r, vec4<f32>(y, red_chroma, 1.0)), 0.0, 1.0);
    }
    return tint(v, vec4<f32>(linear * alpha, alpha) * v.color);
}
