//! 地面像素化材质：把连续地形网格的插值色量化到 [`art::TERRAIN_PALETTE`]，
//! 并按屏幕像素做 4×4 Bayer 有序抖动。
//!
//! # 语义契约
//!
//! - 只在地面绘制阶段启用（`gl_use_material` / `gl_use_default_material` 成对）。
//! - 双后端：macOS 默认 Metal（MSL），其余 OpenGL（GLSL 100）；按运行时后端选择。
//! - 调色板单一真源 = [`art::TERRAIN_PALETTE`]，以 `vec4[26]` uniform 数组传入。
//! - 输出 alpha 恒为 1.0：等值线/海岸线也变成硬边色，保证地面无盘外色。

use macroquad::material::{load_material, Material, MaterialParams};
use macroquad::prelude::*;
use macroquad::window::miniquad::{Backend, ShaderSource, UniformDesc, UniformType};

use crate::art;

/// 调色板长度（与 `art::TERRAIN_PALETTE` 一致）。
const PALETTE_LEN: usize = 26;

const VERTEX: &str = r#"#version 100
attribute vec3 position;
attribute vec2 texcoord;
attribute vec4 color0;

uniform mat4 Model;
uniform mat4 Projection;

varying highp vec4 v_color;

void main() {
    gl_Position = Projection * Model * vec4(position, 1.0);
    v_color = color0 / 255.0;
}"#;

const FRAGMENT: &str = r#"#version 100
precision highp float;

varying highp vec4 v_color;
uniform vec4 palette[26];

float bayer2(vec2 a) { a = floor(a); return fract(a.x / 2.0 + a.y * a.y * 0.75); }
float bayer4(vec2 a) { return bayer2(0.5 * a) * 0.25 + bayer2(a); }

void main() {
    vec3 c = v_color.rgb + (vec3(bayer4(gl_FragCoord.xy)) - 0.5) * 0.055;
    vec3 best = palette[0].rgb;
    float best_d = dot(c - best, c - best);
    for (int i = 1; i < 26; i++) {
        vec3 p = palette[i].rgb;
        vec3 d = c - p;
        float dd = dot(d, d);
        if (dd < best_d) { best_d = dd; best = p; }
    }
    gl_FragColor = vec4(best, 1.0);
}"#;

const METAL: &str = r#"#include <metal_stdlib>
using namespace metal;

// 默认 uniform 必须在自定义 uniform 之前，顺序不可变（共用同一 buffer）。
struct Uniforms {
    float4x4 Model;
    float4x4 Projection;
    float4 _Time;
    float4 palette[26];
};

struct Vertex {
    float3 position [[attribute(0)]];
    float2 texcoord [[attribute(1)]];
    float4 color0   [[attribute(2)]];
};

struct RasterizerData {
    float4 position [[position]];
    float4 color    [[user(locn0)]];
};

float bayer2(float2 a) { a = floor(a); return fract(a.x / 2.0 + a.y * a.y * 0.75); }
float bayer4(float2 a) { return bayer2(0.5 * a) * 0.25 + bayer2(a); }

vertex RasterizerData vertexShader(Vertex v [[stage_in]],
                                   constant Uniforms& u [[buffer(0)]]) {
    RasterizerData out;
    out.position = u.Projection * u.Model * float4(v.position, 1.0);
    out.color = v.color0 / 255.0;
    return out;
}

fragment float4 fragmentShader(RasterizerData in [[stage_in]],
                               constant Uniforms& u [[buffer(0)]]) {
    float3 c = in.color.rgb + (float3(bayer4(in.position.xy)) - 0.5) * 0.055;
    float3 best = u.palette[0].rgb;
    float best_d = dot(c - best, c - best);
    for (int i = 1; i < 26; i++) {
        float3 p = u.palette[i].rgb;
        float3 d = c - p;
        float dd = dot(d, d);
        if (dd < best_d) { best_d = dd; best = p; }
    }
    return float4(best, 1.0);
}"#;

thread_local! {
    static MAT: std::cell::RefCell<Option<Option<Material>>> =
        const { std::cell::RefCell::new(None) };
}

/// 首次调用创建材质（GPU 上下文就绪后）；失败返回 `None`，地面退回未量化绘制。
pub fn terrain_material() -> Option<Material> {
    MAT.with(|slot| slot.borrow_mut().get_or_insert_with(build).clone())
}

fn build() -> Option<Material> {
    let ctx = unsafe { macroquad::window::get_internal_gl().quad_context };
    let source = match ctx.info().backend {
        Backend::Metal => ShaderSource::Msl { program: METAL },
        Backend::OpenGl => ShaderSource::Glsl { vertex: VERTEX, fragment: FRAGMENT },
    };
    let params = MaterialParams {
        uniforms: vec![UniformDesc::array(
            UniformDesc::new("palette", UniformType::Float4),
            PALETTE_LEN,
        )],
        ..Default::default()
    };
    let mat = match load_material(source, params) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("terrain material 加载失败（地面退回未量化绘制）: {e}");
            return None;
        }
    };
    let pal: Vec<Vec4> = art::TERRAIN_PALETTE
        .iter()
        .map(|&hex| {
            let r = ((hex >> 16) & 0xFF) as f32 / 255.0;
            let g = ((hex >> 8) & 0xFF) as f32 / 255.0;
            let b = (hex & 0xFF) as f32 / 255.0;
            vec4(r, g, b, 1.0)
        })
        .collect();
    mat.set_uniform_array("palette", &pal[..]);
    Some(mat)
}
