struct Settings {
    // How much of the planes is picture: decoders round the size up.
    used: vec2f,
    // The middle of the last pixels, so that nothing beyond them is mixed in.
    last_luma: vec2f,
    last_chroma: vec2f,
    unused: vec2f,
    red: vec4f,
    green: vec4f,
    blue: vec4f,
}

@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var between: sampler;
var<immediate> settings: Settings;

struct Corner {
    @builtin(position) position: vec4f,
    @location(0) at: vec2f,
}

// One triangle that covers the whole picture.
@vertex
fn corner(@builtin(vertex_index) index: u32) -> Corner {
    let at = vec2f(f32((index << 1u) & 2u), f32(index & 2u));
    return Corner(vec4f(at * 2.0 - 1.0, 0.0, 1.0), at);
}

@fragment
fn pixel(corner: Corner) -> @location(0) vec4f {
    let at = corner.at * settings.used;
    let y = textureSample(luma, between, min(at, settings.last_luma)).r;
    let c = textureSample(chroma, between, min(at, settings.last_chroma)).rg;
    let ycc = vec4f(y, c, 1.0);
    return vec4f(dot(settings.red, ycc), dot(settings.green, ycc), dot(settings.blue, ycc), 1.0);
}

// Something to lay on top, whose colours are multiplied with how solid it is already.
// `settings.used.x` is how much of it is visible.
@fragment
fn layer(corner: Corner) -> @location(0) vec4f {
    return textureSample(luma, between, corner.at) * settings.used.x;
}
