@group(0) @binding(0) var source: texture_2d<f32>;

@vertex fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
}

@fragment fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let coordinate = min(vec2<u32>(position.xy), textureDimensions(source) - vec2<u32>(1u));
    let sample = textureLoad(source, vec2<i32>(coordinate), 0);
    let scale = floor(sample.b * 31.0 + 0.5) + 1.0;
    let chroma = (sample.rg - vec2<f32>(128.0 / 255.0)) / scale;
    let y = sample.a;
    return vec4<f32>(clamp(vec3<f32>(y + chroma.x - chroma.y,
        y + chroma.y, y - chroma.x - chroma.y), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
