// MidMngmnt 3D PS1/PS2 Retro Corporate Office Shader
// Sterile fluorescent lighting, CRT phosphor glow & UV-locked scanlines, safe optional PS1 mode.

const MAX_LIGHTS: u32 = 16u;

struct Uniforms {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    // x = time_secs, y = ps1_strength (0..1), z = flicker_amount, w = aspect
    params: vec4<f32>,
    // Up to 16 overhead fluorescent fixtures (xyz = world pos, w = intensity; w <= 0 = unused)
    lights: array<vec4<f32>, 16>,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

@group(0) @binding(1)
var atlas_tex: texture_2d<f32>;

@group(0) @binding(2)
var atlas_sampler: sampler;

struct VertexIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) emissive: f32,
};

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) emissive: f32,
};

fn safe_normalize(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let len_sq = dot(v, v);
    if (len_sq < 1e-8) {
        return fallback;
    }
    return v * inverseSqrt(len_sq);
}

@vertex
fn vs_main(in: VertexIn) -> VertexOut {
    var out: VertexOut;
    var clip = u.view_proj * vec4<f32>(in.pos, 1.0);

    // Optional PS1 screen-space vertex quantization (opt-in via [P]).
    // Guard clip.w and clip bounds so perspective triangles crossing near/behind the camera
    // never divide by ~0 or blow up, and keep grid fine enough to prevent decal z-fighting.
    let ps1 = u.params.y;
    if (ps1 > 0.01 && clip.w > 0.25) {
        let ndc_x = clip.x / clip.w;
        let ndc_y = clip.y / clip.w;
        if (abs(ndc_x) <= 1.5 && abs(ndc_y) <= 1.5) {
            let grid = mix(2400.0, 900.0, clamp(ps1, 0.0, 1.0));
            let snapped = vec2<f32>(
                floor(ndc_x * grid + 0.5) / grid * clip.w,
                floor(ndc_y * grid + 0.5) / grid * clip.w,
            );
            clip = vec4<f32>(snapped, clip.z, clip.w);
        }
    }

    out.clip_pos = clip;
    out.world_pos = in.pos;
    out.world_normal = safe_normalize(in.normal, vec3<f32>(0.0, 1.0, 0.0));
    out.uv = in.uv;
    out.color = in.color;
    out.emissive = in.emissive;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let texel = textureSample(atlas_tex, atlas_sampler, in.uv);
    let base_rgb = texel.rgb * in.color.rgb;
    let alpha = texel.a * in.color.a;
    if (alpha < 0.05) {
        discard;
    }

    let t = u.params.x;

    // Emissive surfaces (CRT screens, overhead fluorescent tubes, walk reticle).
    // Use UV-locked scanlines instead of screen clip_pos.y so moving/panning the camera
    // never produces screen-space Moire strobing or crawling bands.
    if (in.emissive > 0.5) {
        let scan = 0.95 + 0.05 * sin(in.uv.y * 256.0 - t * 2.5);
        let flicker = 0.985 + 0.015 * sin(t * 14.0);
        let glow_rgb = clamp(base_rgb * (1.14 * scan * flicker), vec3<f32>(0.0), vec3<f32>(1.0));
        return vec4<f32>(glow_rgb, alpha);
    }

    let n = safe_normalize(in.world_normal, vec3<f32>(0.0, 1.0, 0.0));

    // Sterile Severance-style overhead fluorescent key + cool-mint ambient hemisphere.
    let key_dir = normalize(vec3<f32>(0.32, 0.88, 0.36));
    let ndl = max(dot(n, key_dir), 0.0);
    // Soft wrap diffuse keeps low-poly faces crisp and legible like PS2/Habbo dioramas.
    let key_diff = ndl * 0.50 + 0.14 * max(dot(n, vec3<f32>(-0.4, 0.7, -0.5)), 0.0);

    let hemi_up = vec3<f32>(0.80, 0.85, 0.82);   // Cool sterile fluorescent ceiling
    let hemi_down = vec3<f32>(0.30, 0.35, 0.34); // Muted sage carpet bounce
    let hemi = mix(hemi_down, hemi_up, n.y * 0.5 + 0.5) * 0.54;

    // Sum local overhead fluorescent tube pools (up to 16 dynamic fixtures).
    // Smooth distance cutoff (~9.2m radius) keeps brightness uniform as host pods grow
    // without blowing out the room center or producing NaN on unused zero-intensity slots.
    var fluor_accum = vec3<f32>(0.0);
    let tube_tint = vec3<f32>(0.93, 0.98, 0.94);
    for (var i: u32 = 0u; i < MAX_LIGHTS; i = i + 1u) {
        let intensity = u.lights[i].w;
        if (intensity <= 0.001) {
            continue;
        }
        let lp = u.lights[i].xyz;
        let to_l = lp - in.world_pos;
        let dist_sq = dot(to_l, to_l);
        if (dist_sq >= 85.0) {
            continue;
        }
        let l_dir = safe_normalize(to_l, vec3<f32>(0.0, 1.0, 0.0));
        let radius_falloff = 1.0 - dist_sq / 85.0;
        let atten = intensity * (radius_falloff * radius_falloff) / (1.0 + 0.14 * dist_sq);
        let diff = max(dot(n, l_dir), 0.14);
        // Subtle ballast flicker on fixture #3 for liminal realism.
        var ballast = 1.0;
        if (i == 3u && u.params.z > 0.001) {
            ballast = 1.0 - u.params.z * 0.05 * pow(max(sin(t * 23.0) * sin(t * 7.3), 0.0), 4.0);
        }
        fluor_accum += tube_tint * (diff * atten * ballast);
    }

    // Ground contact ambient darkening near walls/furniture floor seams.
    let floor_ao = mix(0.85, 1.0, clamp(in.world_pos.y * 1.4 + 0.25, 0.0, 1.0));

    // Gentle non-clamped ambient falloff so large dynamic multi-host pods never hit a dark band.
    let dist_sq_xz = dot(in.world_pos.xz, in.world_pos.xz);
    let room_vignette = 0.88 + 0.14 / (1.0 + dist_sq_xz * 0.0035);

    var lit = base_rgb * (hemi + vec3<f32>(0.95, 0.97, 0.94) * key_diff + fluor_accum * 0.42) * floor_ao * room_vignette;

    // Gentle highlight shoulder above 0.85 prevents harsh clipping under overlapping fixtures.
    let excess = max(lit - vec3<f32>(0.85), vec3<f32>(0.0));
    lit = min(lit, vec3<f32>(0.85)) + excess / (vec3<f32>(1.0) + excess * 2.5);

    // Optional PS1 subtle 5-bit color banding (~36 levels per channel) when PS1 mode is enabled.
    let ps1 = u.params.y;
    if (ps1 > 0.01) {
        let levels = mix(255.0, 36.0, clamp(ps1, 0.0, 1.0));
        lit = floor(lit * levels + 0.5) / levels;
    }

    return vec4<f32>(clamp(lit, vec3<f32>(0.0), vec3<f32>(1.0)), alpha);
}
