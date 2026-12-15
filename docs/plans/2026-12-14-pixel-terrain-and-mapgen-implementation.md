# 像素化地形 + 随机地图生成 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让地面与精灵同属 90 年代像素语言，并让开局菜单能即时、确定性地生成对称随机地图，不依赖 Blender。

**Architecture:** 客户端保留连续地形网格，用一个双后端（MSL/GLSL）自定义材质在片元阶段做调色板量化 + Bayer 抖动；引擎新增纯整数 `mapgen` 模块，seed → 点对称 `MapData`；菜单把随机图落盘为 `data/maps/gen_*.toml`，此后所有链路复用现有 `--map`/握手/回放。

**Tech Stack:** Rust 2021、macroquad 0.4.16（miniquad 0.4.11，macOS = Metal）、serde/toml 0.8、blake3。

**Spec:** `docs/superpowers/specs/2026-12-14-pixel-terrain-and-mapgen-design.md`

## Global Constraints

- 引擎确定性：生成器**只用整数**；`(MAPGEN_VERSION, MapGenParams, seed)` 不变 ⇒ 逐字节同图。
- 不改协议、tick 模拟、寻路、`MapData::hash` 语义、日志格式、握手字段。
- 地图为静态定义；随机图必须落盘到 `<data-root>/maps/`（`load_data` 靠 `parent().parent()` 找 `factions/first.toml`）。
- 调色板单一真源 = `art::TERRAIN_PALETTE`（26 色），shader 从它生成/传参。
- macOS 必须提供 MSL；OpenGL 提供 GLSL 100；按 `get_internal_gl().quad_context.info().backend` 选择。
- 地面阶段的地图外虚空在启用材质前绘制，保持 `#0a0d10` 原色。
- 验证：纯函数单测 + `--demo --shot-dir` 截图；不 `sleep` 等对局；截图先 `sips -Z 720`。
- 提交信息末尾带：`Co-Authored-By: Claude Code <noreply@anthropic.com>`。

## Review Focus

- **生成图必须能被 `load_data` 装载**：路径落到 `data/maps/gen_*.toml`，规则根解析正确；写错目录会让 client/host/bot 全部启动失败（Task 3 用临时数据根测试）。
- **Metal 着色器必须能编译**：macOS 默认 Metal，只写 GLSL 会 panic；uniform 结构必须 `Model, Projection, _Time, palette[]` 顺序，颜色属性是 0..255 需除以 255（Task 5 截图验收）。
- **对称性与公平**：`walk/build/ore` 与两个 MCV 锚点必须严格 180° 点对称；矿量与出生点连接性（Task 2/3 测试）。
- **不可达/被围死**：随机图必须双方连通；否则开局即死局（Task 3 洪泛测试）。
- **菜单停留与选择**：`gen_` 文件不得污染可选地图列表；随机项循环/文案不能越界（Task 4 纯函数测试）。

---

## File Structure

- `crates/engine/src/map.rs` — 增加 `MapData::to_toml`、`InitialEntity: Serialize`、`unflatten_layer`。
- `crates/engine/src/mapgen.rs` — **新建**：噪声、对称化、矿田、出生点、自检。
- `crates/engine/src/lib.rs` — `pub mod mapgen;` 与 re-export。
- `crates/engine/Cargo.toml` — 新增 `[[test]] unit_mapgen`。
- `crates/engine/tests/unit/mapgen.rs` — **新建**：生成器单测。
- `crates/engine/tests/unit/map.rs` — 增加 `to_toml` round-trip 测试。
- `crates/client/src/terrain.rs` — **新建**：`TERRAIN_PALETTE` 材质（MSL+GLSL）。
- `crates/client/src/art.rs` — 增加 `TERRAIN_PALETTE`。
- `crates/client/src/render.rs` — `draw_ground` 包裹材质；轮廓改不透明色。
- `crates/client/src/menu.rs` — 随机地图伪项、`gen_` 过滤、落盘。
- `crates/client/src/main.rs` — `mod terrain;`。
- `docs/art/style-bible.md`、`docs/AGENT_HANDOFF.md` — 定稿记录。

---

### Task 1: `MapData::to_toml` 与回读等价

**Files:**
- Modify: `crates/engine/src/map.rs`（`InitialEntity`、`MapFile` 附近、`impl MapData`）
- Test: `crates/engine/tests/unit/map.rs`

**Interfaces:**
- Produces: `MapData::to_toml(&self, name: &str) -> String`；`InitialEntity` 实现 `serde::Serialize`。
- Consumes: 现有 `MapFile` / `flatten_layer` 语义（行主序 `h` 行 × `w` 列）。

- [ ] **Step 1: 写失败测试**

在 `crates/engine/tests/unit/map.rs` 追加：

```rust
#[test]
fn to_toml_round_trip_preserves_map_hash() {
    for text in [DUEL_64_TOML, FIELD_96_TOML] {
        let m = MapData::from_toml(text).expect("内置图可加载");
        let again = MapData::from_toml(&m.to_toml("roundtrip"))
            .expect("to_toml 输出必须能被 from_toml 读回");
        assert_eq!(again, m);
        assert_eq!(again.hash(), m.hash());
    }
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p engine --test unit_map to_toml_round_trip_preserves_map_hash`
Expected: 编译失败，`no method named to_toml`。

- [ ] **Step 3: 实现**

在 `map.rs`：

```rust
/// 导出为 `from_toml` 可回读的 TOML（`name` 仅人读；`from_toml` 不消费）。
pub fn to_toml(&self, name: &str) -> String {
    fn rows(data: &[u32], w: usize) -> Vec<Vec<u32>> {
        data.chunks(w).map(|c| c.to_vec()).collect()
    }
    #[derive(serde::Serialize)]
    struct Out<'a> {
        name: &'a str,
        w: u32,
        h: u32,
        walk: Vec<Vec<u32>>,
        build: Vec<Vec<u32>>,
        ore: Vec<Vec<u32>>,
        ore_regen_per_tick: u32,
        initial: &'a [InitialEntity],
    }
    let walk: Vec<u32> = self.walk.iter().map(|&v| v as u32).collect();
    let build: Vec<u32> = self.build.iter().map(|&v| v as u32).collect();
    let w = self.w as usize;
    toml::to_string(&Out {
        name,
        w: self.w,
        h: self.h,
        walk: rows(&walk, w),
        build: rows(&build, w),
        ore: rows(&self.ore, w),
        ore_regen_per_tick: self.ore_regen_per_tick,
        initial: &self.initial,
    })
    .expect("MapData 只含可序列化字段")
}
```

`InitialEntity` 的 derive 加 `Serialize`（`GridPos` 已有）。

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p engine --test unit_map to_toml_round_trip_preserves_map_hash`
Expected: `1 passed`。

- [ ] **Step 5: 提交**

```bash
git add crates/engine/src/map.rs crates/engine/tests/unit/map.rs
git commit -m "feat(engine): MapData::to_toml with round-trip test

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

### Task 2: `mapgen` 地形核心（整数噪声 + 点对称 + 比例）

**Files:**
- Create: `crates/engine/src/mapgen.rs`
- Modify: `crates/engine/src/lib.rs`、`crates/engine/Cargo.toml`
- Test: `crates/engine/tests/unit/mapgen.rs`

**Interfaces:**
- Produces:
  - `pub const MAPGEN_VERSION: u32 = 1;`
  - `pub struct MapGenParams { pub w: u32, pub h: u32, pub seed: u64, pub start_item: ItemId }`（`Default`：64×64、seed 0、item 1）
  - `pub fn generate(p: &MapGenParams, rules: &Ruleset) -> Result<MapData, MapError>`
- 本任务先产出「地形 + 空 `initial` + 全 0 `ore`」；Task 3 补齐矿田/出生点。

- [ ] **Step 1: 写失败测试**

创建 `crates/engine/tests/unit/mapgen.rs`：

```rust
use engine::mapgen::{generate, MapGenParams};
use engine::ruleset::Ruleset;
use engine::MapData;

fn rules() -> Ruleset {
    Ruleset::from_toml(include_str!("../../../../data/factions/first.toml")).expect("规则表")
}

fn gen(seed: u64) -> MapData {
    generate(&MapGenParams { seed, ..Default::default() }, &rules()).expect("生成")
}

#[test]
fn same_seed_same_hash_different_seed_differs() {
    let a = gen(7).expect("生成");
    let b = gen(7).expect("生成");
    assert_eq!(a.hash(), b.hash());
    assert_ne!(a.hash(), gen(8).expect("生成").hash());
}

#[test]
fn terrain_is_point_symmetric_and_within_budgets() {
    for seed in 1..=100u64 {
        let m = gen(seed).expect("生成");
        assert_eq!((m.w, m.h), (64, 64));
        for y in 0..m.h as i64 {
            for x in 0..m.w as i64 {
                let i = (y * m.w as i64 + x) as usize;
                let j = ((m.h as i64 - 1 - y) * m.w as i64 + (m.w as i64 - 1 - x)) as usize;
                assert_eq!(m.walk[i], m.walk[j], "walk 不对称 seed={seed} ({x},{y})");
                assert_eq!(m.build[i], m.build[j], "build 不对称 seed={seed}");
                assert_eq!(m.ore[i], m.ore[j], "ore 不对称 seed={seed}");
            }
        }
        let walk = m.walk.iter().filter(|&&v| v == 1).count() as f64 / (64.0 * 64.0);
        let build = m.build.iter().filter(|&&v| v == 1).count() as f64 / (64.0 * 64.0);
        assert!((0.80..=0.93).contains(&walk), "walk {walk} seed={seed}");
        assert!((0.75..=0.92).contains(&build), "build {build} seed={seed}");
        assert_eq!(m.walk.len(), 64 * 64);
    }
}
```

- [ ] **Step 2: 注册测试目标并确认失败**

`crates/engine/Cargo.toml` 加：

```toml
[[test]]
name = "unit_mapgen"
path = "tests/unit/mapgen.rs"
```

Run: `cargo test -p engine --test unit_mapgen`
Expected: 编译失败，`unresolved import engine::mapgen`。

- [ ] **Step 3: 实现地形核心**

`crates/engine/src/lib.rs`：`pub mod mapgen;`，并 `pub use mapgen::{generate, MapGenParams, MAPGEN_VERSION};`

`crates/engine/src/mapgen.rs` 结构：

1. `lattice_noise(seed, x, y, salt) -> u32`（0..=1023）：splitmix64 finalizer 混合 seed/salt/坐标，取高位 10 bit。
2. `value_noise(seed, x, y, scale, salt) -> u32`：格点双线性插值；权重用整数 smoothstep（0..=1024），全程 `i64`。
3. `terrain(x, y)`：`n = (vn(16)*5 + vn(8)*3 + vn(4)*2) / 10`；
   `n > ROCK_T` ⇒ `walk=0, build=0`（岩地），否则 `walk=1, build=1`。
4. 边框：`x < 2 || y < 2 || x >= w-2 || y >= h-2` ⇒ `walk=0, build=0`。
5. `build = walk`（矿田在 Task 3 覆盖）。
6. 点对称化：对每对 `(x,y)`/`(w-1-x,h-1-y)`，取主半区（`x < w/2 || (x == w/2 && y < h/2)`）的值写入两格。
7. 返回：
   `MapData { w, h, walk, build, ore: vec![0; (w * h) as usize], ore_regen_per_tick: 0, initial: Vec::new() }`。

`rules` 在 Task 2 暂未使用，参数先写 `_rules`（Task 3 启用）；本任务 `salt = 0`。

常数 `ROCK_T` 调到让测试的 walk/build 区间成立（2 格边框下岩地 ≈ 5–8% 内部面积）。
**不要**在生成中使用 `f32/f64`。

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p engine --test unit_mapgen`
Expected: `2 passed`。

- [ ] **Step 5: 提交**

```bash
git add crates/engine/src/mapgen.rs crates/engine/src/lib.rs crates/engine/Cargo.toml crates/engine/tests/unit/mapgen.rs
git commit -m "feat(engine): deterministic symmetric terrain generator core

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

### Task 3: 矿田、出生点、连通性与自检

**Files:**
- Modify: `crates/engine/src/mapgen.rs`
- Modify: `crates/engine/tests/unit/mapgen.rs`

**Interfaces:**
- Consumes: Task 2 的 `generate` 与地形布局。
- Produces: `generate` 返回带 `ore` 与 `initial`（两席 MCV）的 `MapData`，且已通过 `validate_map`。

- [ ] **Step 1: 写失败测试**

追加到 `tests/unit/mapgen.rs`：

```rust
#[test]
fn generated_maps_validate_and_are_connected() {
    for seed in 1..=100u64 {
        let m = gen(seed).expect("生成必须成功");
        engine::validate_map(&m, &rules()).unwrap_or_else(|e| panic!("seed={seed}: {e}"));
        assert_eq!(m.initial.len(), 2);
        assert!(mirrored(&m), "初始实体不镜像 seed={seed}");
        assert!(starts_connected(&m), "双方不连通 seed={seed}");
    }
}

#[test]
fn ore_budget_and_proximity() {
    for seed in 1..=100u64 {
        let m = gen(seed).expect("生成");
        let total: u64 = m.ore.iter().map(|&v| v as u64).sum();
        assert!(total >= 400_000, "矿量 {total} seed={seed}");
        for e in &m.initial {
            let near = (0..m.h as i32).any(|y| (0..m.w as i32).any(|x| {
                m.ore[(y as usize) * m.w as usize + x as usize] > 0
                    && (x - e.at.x).abs() + (y - e.at.y).abs() <= 12
            }));
            assert!(near, "席位 {} 出生 12 格内无矿 seed={seed}", e.owner);
        }
    }
}
#[test]
fn generated_toml_loads_at_data_root() {
    // 模拟菜单落盘位置：<root>/maps/gen_*.toml + <root>/factions/first.toml
    let root = std::env::temp_dir().join(format!("mapgen-test-{}", std::process::id()));
    std::fs::create_dir_all(root.join("maps")).expect("建目录");
    std::fs::create_dir_all(root.join("factions")).expect("建目录");
    std::fs::write(
        root.join("factions/first.toml"),
        include_str!("../../../../data/factions/first.toml"),
    )
    .expect("写规则表");
    let m = gen(3);
    let path = root.join("maps/gen_test.toml");
    std::fs::write(&path, m.to_toml("gen_test")).expect("写地图");
    let (loaded, _rules) = engine::load_data(&path).expect("生成图必须能被 load_data 装载");
    assert_eq!(loaded.hash(), m.hash());
}
```

辅助（测试文件内）：`mirrored` 校验 `walk/build/ore` 点对称 + `initial[1].at == (w-fw-ax, h-fh-ay)`；`starts_connected` 从席 0 锚点 4 邻洪泛，断言能到席 1 锚点相邻格。

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p engine --test unit_mapgen`
Expected: `generated_maps_validate...` / `ore_budget...` 失败（无矿、无初始实体）。

- [ ] **Step 3: 实现矿田 + 出生点 + 连通性检查**

在 `generate` 中、地形对称化之后：

1. **出生点**：主半区里从 `(w/5, 2*h/5)` 起，按确定性环形顺序（`r=0..=12`，dy/dx 固定枚举）找第一个 5×5 全部 `walk==1 && build==1` 的区域；取其中 2×2 作 MCV 锚点（`rules.items[&p.start_item].footprint`）。镜像锚点 = `(w - fw - ax, h - fh - ay)`。
2. **矿田**：主半区放 3 块，中心用 `RngState(seed ^ salt)` 在安全区内取点：
   - A：距主出生点 7–9 格的环形位置，半径 2；
   - B：`(w/2 - 10, h/2 + 抖动)`，半径 3；
   - C：主半区中部偏角落，半径 3。
   只写主半区，随后统一对称化。矿格 `walk=1, build=0`，储量 `4000`（与 duel_64 一致）；与 5×5 出生净区重叠则跳过该格。
3. **连通性**：从席 0 锚点 4 邻洪泛；席 1 锚点不可达 ⇒ `salt += 1` 重试（至多 8 次）。
   重试时 `salt` 同时混入地形噪声、矿田与出生点取点（整张图重生成，仍确定性）。
   8 次仍失败返回 `MapError::Parse("mapgen: 无法保证连通")`。
4. `validate_map(&map, rules)?` 自检后返回。

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p engine --test unit_mapgen`
Expected: `4 passed`。

- [ ] **Step 5: 提交**

```bash
git add crates/engine/src/mapgen.rs crates/engine/tests/unit/mapgen.rs
git commit -m "feat(engine): symmetric ore fields, mirrored spawns, connectivity check

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

### Task 4: 菜单「随机地图」入口 + 落盘 `data/maps/gen_*`

**Files:**
- Modify: `crates/client/src/menu.rs`
- Test: `crates/client/src/menu.rs`（`#[cfg(test)] mod tests`）

**Interfaces:**
- Produces（模块内）：
  - `fn visible_maps(paths: Vec<PathBuf>) -> Vec<PathBuf>` — 过滤 `gen_` 前缀。
  - `fn gen_map_filename(unix_secs: u64, seed: u64) -> String` — `gen_<unix>-seed<seed>.toml`。
  - `fn make_random_map(seed: u64) -> Result<PathBuf, String>` — 装载规则 → `generate` → `to_toml` → 写 `data/maps/<filename>`。
- Consumes: `engine::{load_data, mapgen::{generate, MapGenParams}}`。

- [ ] **Step 1: 写失败测试**

`menu.rs` 末尾：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_maps_hides_generated_files() {
        let paths: Vec<PathBuf> = ["duel_64", "field_96", "gen_1-seed2"].iter()
            .map(|n| PathBuf::from(format!("data/maps/{n}.toml"))).collect();
        let kept = visible_maps(paths);
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().all(|p| !p.file_stem().unwrap().to_str().unwrap().starts_with("gen_")));
    }

    #[test]
    fn generated_filename_carries_seed() {
        assert_eq!(gen_map_filename(1_700_000_000, 42), "gen_1700000000-seed42.toml");
    }
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p client visible_maps_hides_generated_files`
Expected: 编译失败，找不到函数。

- [ ] **Step 3: 实现**

- `scan_maps()`：收集后 `visible_maps(out)`；空列表仍回退 `data/maps/duel_64.toml`。
- `gen_map_filename`：`format!("gen_{unix_secs}-seed{seed}.toml")`。
- 新增 `fn now_secs() -> u64`（复用 `SystemTime::now().duration_since(UNIX_EPOCH)`，同 `log_path_for` 的写法）。
- `make_random_map`：

```rust
let (_, rules) = engine::load_data(std::path::Path::new("data/maps/duel_64.toml"))
    .map_err(|e| format!("装载规则失败: {e}"))?;
let map = engine::mapgen::generate(
    &engine::mapgen::MapGenParams { seed, ..Default::default() }, &rules,
).map_err(|e| format!("生成地图失败: {e}"))?;
let path = PathBuf::from("data/maps").join(gen_map_filename(now_secs(), seed));
std::fs::write(&path, map.to_toml(&format!("gen-seed{seed}")))
    .map_err(|e| format!("写地图失败: {e}"))?;
Ok(path)
```

- UI：把地图列表当作 `maps.len() + 1` 项；最后一项标签 `随机地图 / RANDOM`（按 `lang.zh()`）；循环 `% total`。`start` 分支：若选中随机项，先 `make_random_map(seed)`，成功则 `Launch { map: path, .. }`，失败则把错误写回 `status` 并继续循环（`let mut status = error;`）。
- 规则：生成的 TOML 必须落在 `data/maps/`（`load_data` 的规则根约定）。

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p client`
Expected: 两个新测试通过；既有测试不回归。

- [ ] **Step 5: 提交**

```bash
git add crates/client/src/menu.rs
git commit -m "feat(client): random map entry in launcher

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

### Task 5: 像素化地面材质（MSL + GLSL）

**Files:**
- Create: `crates/client/src/terrain.rs`
- Modify: `crates/client/src/art.rs`、`crates/client/src/render.rs`、`crates/client/src/main.rs`
- Test: `crates/client/src/art.rs`（`#[cfg(test)]`）

**Interfaces:**
- Produces:
  - `art::TERRAIN_PALETTE: [u32; 26]`
  - `terrain::terrain_material() -> Option<Material>`（首次调用创建，失败返回 `None` 并 `eprintln!` 一次）
- Consumes: `macroquad::material::{load_material, gl_use_material, gl_use_default_material, Material, MaterialParams}`、`macroquad::window::miniquad::{Backend, ShaderSource, UniformDesc, UniformType, PipelineParams}`。

- [ ] **Step 1: 写失败测试**

`crates/client/src/art.rs` 末尾：

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn terrain_palette_is_complete_and_unique() {
        assert_eq!(TERRAIN_PALETTE.len(), 26);
        let uniq: BTreeSet<u32> = TERRAIN_PALETTE.iter().copied().collect();
        assert_eq!(uniq.len(), 26, "调色板有重复色");
    }
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p client terrain_palette_is_complete_and_unique`
Expected: 编译失败，`TERRAIN_PALETTE` 未定义。

- [ ] **Step 3: 实现调色板与材质**

1. `art.rs`：

```rust
/// 地形渲染调色板（量化目标）：渲染器实际采样的地形色全集 = 6+4+4+4+2+3+3 = 26。
pub const TERRAIN_PALETTE: [u32; 26] = [
    GRASS[0], GRASS[1], GRASS[2], GRASS[3], GRASS[4], GRASS[5],
    SAND[0], SAND[1], SAND[2], SAND[3],
    HILL[0], HILL[1], HILL[2], HILL[3],
    DIRT[0], DIRT[1], DIRT[2], DIRT[3],
    ROCK[0], ROCK[1],
    WATER[0], WATER[1], WATER[2],
    ORE[0], ORE[1], ORE[2],
];
```

`TERRAIN_PALETTE` 的顺序就是 `palette` uniform 数组的顺序，一次定死。

2. `main.rs`：`mod terrain;`

3. `terrain.rs`：

```rust
use macroquad::material::{gl_use_default_material, gl_use_material, load_material, Material, MaterialParams};
use macroquad::prelude::*;
use macroquad::window::miniquad::{self, Backend, ShaderSource, UniformDesc, UniformType};

thread_local! {
    static MAT: std::cell::RefCell<Option<Option<Material>>> = const { std::cell::RefCell::new(None) };
}

/// 首次调用创建材质；失败返回 None（地面退回未量化绘制）。
pub fn terrain_material() -> Option<Material> { /* get_or_insert_with(build).clone() */ }
```

`build()`：`let ctx = unsafe { macroquad::window::get_internal_gl().quad_context };`
按 `ctx.info().backend` 选 `ShaderSource::Msl { program }` 或 `ShaderSource::Glsl { vertex, fragment }`；
`MaterialParams { uniforms: vec![UniformDesc::array(UniformDesc::new("palette", UniformType::Float4), 26)], ..Default::default() }`；
创建后 `mat.set_uniform_array("palette", &pal)`（`pal: [Vec4; 26]`，从 `TERRAIN_PALETTE` 的 `u32` 拆 R/G/B，A=1）。

**着色器共同逻辑**（两种语言同义）：

```glsl
// 抖动：4x4 Bayer，无需数组
float bayer2(vec2 a) { a = floor(a); return fract(a.x / 2.0 + a.y * a.y * 0.75); }
float bayer4(vec2 a) { return bayer2(0.5 * a) * 0.25 + bayer2(a); }

vec3 quantize(vec3 c, vec2 frag_xy) {
    c += (vec3(bayer4(frag_xy)) - 0.5) * 0.055;   // 抖动幅度 ≈ 最小色阶一半
    vec3 best = palette[0].rgb; float best_d = dot(c - best, c - best);
    for (int i = 1; i < 26; i++) {
        vec3 p = palette[i].rgb; vec3 d = c - p; float dd = dot(d, d);
        if (dd < best_d) { best_d = dd; best = p; }
    }
    return best;
}
```

GLSL：`#version 100` + `precision highp float;`；顶点 `attribute vec3 position; attribute vec2 texcoord; attribute vec4 color0; uniform mat4 Model; uniform mat4 Projection; varying lowp vec4 v_color;`，
`gl_Position = Projection * Model * vec4(position, 1.0); v_color = color0 / 255.0;`
片元：`uniform vec4 palette[26]; gl_FragColor = vec4(quantize(v_color.rgb, gl_FragCoord.xy), 1.0);`

MSL：`Uniforms { float4x4 Model; float4x4 Projection; float4 _Time; float4 palette[26]; }`（顺序不可变）；
Vertex 属性同 macroquad 默认（position 0 / texcoord 1 / color0 2）；
`out.color = float4(v.color0.rgb / 255.0, 1.0)`；片元用 `in.position.xy` 做抖动坐标，输出 `float4(..., 1.0)`。

4. `render.rs::draw_ground`：
   - 先画近黑虚空（保持默认材质）；
   - 然后 `let mat = terrain::terrain_material(); if let Some(m) = &mat { gl_use_material(m); }`
   - 整个地面绘制结束处 `if mat.is_some() { gl_use_default_material(); }`（用 guard 或显式配对，确保早退也不漏）。
   - 等值线颜色改不透明 `art::c(art::ORE[0])` / `WATER[0]` / `ROCK[0]`，alpha 1.0。

- [ ] **Step 4: 运行确认通过 + 截图验收**

Run: `cargo test -p client terrain_palette_is_complete_and_unique`
Expected: `1 passed`。

Run: `cargo run --release -p client -- --embedded --demo --shot-dir out/terraincheck`
Expected: 正常退出，产出截图；`sips -Z 720 out/terraincheck/*.png --out out/terraincheck/small.png` 后读图：
地面硬边、有抖动颗粒、无平滑渐变；单位/建筑边缘仍清晰；无黑色/花屏（材质失败会打印警告）。

- [ ] **Step 5: 提交**

```bash
git add crates/client/src/terrain.rs crates/client/src/art.rs crates/client/src/render.rs crates/client/src/main.rs
git commit -m "feat(client): palette-quantized dithered terrain material (MSL/GLSL)

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

### Task 6: 文档定稿 + 全量验收

**Files:**
- Modify: `docs/art/style-bible.md`
- Modify: `docs/AGENT_HANDOFF.md`

- [ ] **Step 1: 更新 style-bible §6**

写明：v1 地形 = 连续场 + 调色板量化 + 4×4 Bayer 抖动（shader，MSL/GLSL），
`TERRAIN_PALETTE` 26 色为唯一量化目标；tile/autotile 方案推迟；抖动是唯一允许的渐变处理；
地面绘制阶段整体量化，虚空背景除外。

- [ ] **Step 2: 更新 HANDOFF**

在「已拍板决策 / 已知债务」记录：随机图入口、`MAPGEN_VERSION` 升级即破坏回放、
`data/maps/gen_*.toml` 只增不减的清理债务、菜单随机项、材质双后端约束。

- [ ] **Step 3: 全量验证（一条命令）**

Run: `cargo test --workspace 2>&1 | grep -E "^test result|FAILED|error\["`
Expected: 所有 `test result: ok`，`0 failed`，无 `error[`。

- [ ] **Step 4: 真实一局冒烟**

Run: `cargo build --release --workspace`
Expected: 构建成功（菜单开局会拉起 `tcp_host`；缺二进制会报「找不到 tcp_host」）。

Run: `cargo run --release -p client`（菜单选「随机地图」→ 开始）
Expected: 开局成功（握手通过）；能采矿、下建造、双方出生点镜像；Esc 退出。

- [ ] **Step 5: 提交**

```bash
git add docs/art/style-bible.md docs/AGENT_HANDOFF.md
git commit -m "docs: record pixel terrain and random map decisions

Co-Authored-By: Claude Code <noreply@anthropic.com>"
```

---

## Self-Review 记录

- Spec 覆盖：视觉 A → Task 5；生成 G1 → Task 2/3；菜单/落盘 → Task 4；`to_toml` → Task 1；文档 → Task 6。
- 测试一致性：`generate(p, rules) -> Result<MapData, MapError>` 在 Task 2/3/4 一致；`to_toml(name)` 在 Task 1/4 一致。
- 缺口修补：`gen_*` 过滤、`load_data` 规则根、Metal 后端、虚空背景不被量化，均已落入任务与 Review Focus。
