# 像素化地形 + 随机地图生成 — 设计说明

> 状态：**待批准**（2026-12-14）
> 决策来源：用户拍板——视觉走「连续地形像素化」（方案 A），随机图走「引擎内确定性对称生成」（G1）。
> 关联：`docs/art/style-bible.md` §2/§3/§6；`docs/superpowers/specs/2026-12-12-ra2-like-rts-design.md`

---

## 意图与动机

1. 单位/建筑是 Blender 烘焙的 90 年代像素画，地面却是浮点噪声 + GPU 插值的柔光渐变，
   两套风格硬拼，地图显得「糊、卡通」。
2. 地图要可选：保留若干内置图；开局还应能**即时**生成随机图，且不依赖本机 Blender / 外部脚本。
3. 现有 `data/maps/*.toml` 已是「数据即地图」，菜单已在扫 `data/maps/`——缺的只是随机生成来源。

## 目标

- 地面渲染与精灵同一像素语言：调色板量化 + 有序抖动 + 硬边，不回到逐格马赛克。
- 菜单可选「内置图 / 随机地图」；随机图由引擎在开局时生成（毫秒级）。
- 随机图公平：180° 点对称、双方矿量与出生条件等价、双方可达。
- 随机图可复现：同 seed 同图；落盘为 TOML，回放/观战/联机沿用现有链路，协议零改动。

## 非目标（本次不做）

- tile 美术资产与 autotile（原 style-bible §6 的方案 B/C），留待日后需要「道路/悬崖/岸线」时再加。
- 地图编辑器、地形高度/悬崖分层、水体动画帧。
- 改 tick 模拟、碰撞、寻路、协议、日志格式。
- 重制内置图 `duel_64` / `field_96`。

## 反目标（做成这样算失败）

- 随机图把某一方围死、无矿、或双方不连通。
- 随机图由客户端各自生成，导致 `map_hash` 不一致、握手失败或回放分叉。
- 为像素化引入每帧 CPU 逐像素重绘（卡顿）。

## 约束

- **确定性**：生成器只用整数运算；同一 `(MAPGEN_VERSION, 参数, seed)` 逐字节同图。
- 地图仍是静态定义：不改 `MapState` / 状态哈希语义；生成结果走现有 `MapData::hash`。
- 公平性前提沿用：点对称（180° 旋转）。已核实 `field_96` 严格点对称，`duel_64` 不严格（不改）。
- 资产管线零 Blender 依赖：随机图在 Rust engine 内生成。
- 验证方式遵循 `AGENTS.md`：纯函数单测 + `--demo --shot-dir` 截图，不 `sleep` 等对局。

## 方案对比（已选定）

### 视觉

| 方案 | 做法 | 取舍 |
|---|---|---|
| **A · 连续地形像素化（选中）** | 保留连续网格与噪声，片段着色器把插值色量化到地形盘 + Bayer 抖动 | 最小改动、根因修复「糊」；做不出道路/悬崖等结构化地物 |
| B · 真 tile 地形 | 生成 64×32 菱形 tileset + 8 邻接拼接 | 最像 RA2，但成本最大，接缝处理不好会退回马赛克 |
| C · 混合 | 地面 A，离散地物用 tile 精灵 | 需要时在 A 上增量加，不冲突 |

### 生成

| 方案 | 做法 | 取舍 |
|---|---|---|
| **G1 · 引擎内确定性生成（选中）** | seed → 整数噪声 + 对称化 → `MapData` | 即时、离线、可复现；需自己保证公平与连通 |
| G2 · 离线批量预生成 TOML | 脚本产几十张，开局轮换 | 零引擎代码，但不是真随机，扩充靠脚本 |
| G3 · 外部工具实时生成 | Blender/Python 开局现算 | 违反「不依赖本机 Blender」，联机无法复现，排除 |

---

## 设计

### 1. 像素化地形（`crates/client`）

**保留**：`draw_ground` 的连续三角网格、`value_noise` 采样、可见区裁切、近景 1/4 格步长。
（不回到逐格填色，正是为避免当初的「马赛克/锯齿」。）

**新增**：一个自定义材质，包裹 **整个地面绘制阶段**（`draw_ground` 内的网格、颗粒、
草丛、海岸线、等值线全部在内），结束后 `gl_use_default_material()`。
**双后端**：macOS 上 macroquad 走 Metal，必须提供 MSL；OpenGL 后端提供 GLSL 100，
按 `get_internal_gl().quad_context.info().backend` 选择（同 macroquad 官方示例）。

- 顶点色仍是连续浮点色（绿/沙/丘三系混合）。
- 片元着色器：把颜色量化到 `TERRAIN_PALETTE`，再按片元坐标取 4×4 Bayer 矩阵做
  有序抖动，抖动幅度约为盘内最小色阶的一半，输出**不透明硬边色**（alpha 固定 1.0，
  半透明等值线因此变成实线——这是有意的）。
- 调色板以 `vec4[26]` uniform 数组传入（GLSL 100 / MSL 都支持），由 `art.rs` 的
  `TERRAIN_PALETTE` 单一真源生成，避免色表漂移。内容 = 渲染器实际用到的地形色全集：
  `GRASS[6] + SAND[4] + HILL[4] + DIRT[4] + ROCK[2] + WATER[3] + ORE[3] = 26 色`
  （仍在 style-bible「32 色主盘」内）。
  （原稿写的「12 色」取自 style-bible §2.1，与实际采样色不符，以此为准。）
- 颗粒/草丛/海岸线原本用 `terrain_color × 0.9..1.08` 等盘外色；被同一材质量化后自动
  回到盘内，不需要逐个改。地图外的近黑虚空在启用材质**之前**画，保持原色。
- 地物轮廓（marching-squares）颜色改为不透明 `ORE[0]/WATER[0]/ROCK[0]`，与材质配合
  保证无盘外色。
- 精灵/UI 不受影响：材质只在地面绘制期间启用。

**回退**（仅当 Material 管线不可用，不预写代码）：顶点色量化 + 1/4 格平色分块。

**验收**：截图抽样地面像素全部落在地形盘内；与单位/建筑并排无明显风格断层；远景无闪烁。

### 2. 随机地图生成（`crates/engine/src/mapgen.rs`，新模块）

```rust
pub const MAPGEN_VERSION: u32 = 1;

pub struct MapGenParams {
    pub w: u32,              // 默认 64
    pub h: u32,              // 默认 64
    pub seed: u64,
    pub start_item: ItemId,  // 默认 1（MCV）
    // 其余阈值/密度为内部常数，按验收指标调
}

pub fn generate(p: &MapGenParams, rules: &Ruleset) -> Result<MapData, MapError>;
```

算法（全整数，`RngState` + 整数 lattice 噪声）：

1. 边框 2 格水：`walk=0, build=0`（与 `field_96` 一致；3 格会吃掉 11% 面积，削弱地形余量）。
2. 多层噪声阈值 → 内部**岩地/障碍簇**（`walk=0`）。v1 **不生成内部水体**：
   `MapData` 无水域层，渲染器把内部非可走格一律当岩地；生成内部水只会「画成岩石」。
   湖泊/水域留给后续加层。
   目标区间（整图）：可走 ≥ 80%、可建 ≥ 75%。2 格边框下内部为 60×60=3600 格，
   可走 3277、可建 3072，留给岩地与矿田的预算约 300–1000 格，足够。
3. **180° 点对称化**：对每对 `(x,y)` / `(w-1-x, h-1-y)`，取主半区结果写入两格，
   `walk/build/ore` 同规则。
4. **连通性**：从席 0 出生区洪泛；席 1 不可达则加盐重试，至多 8 次（确定性、有界）。
5. **矿田**：每半区 3 块（共 6，镜像），哈希选位 + 半径 2–4，每格储量 4000
   （矿格 `walk=1, build=0`，与 duel_64 一致）；总量 ≥ 400k；每方出生点 12 格内至少一块。
6. **出生点**：在 `(0.2w, 0.45h)` 附近确定性扫描 5×5 的 walk+build 净区，
   取其内 2×2 作为 MCV 锚点（footprint 查 `Ruleset`），另一席取镜像。
7. 组装 `MapData` 并自检 `validate_map`；失败视为生成器 bug，返回错误而非放行。

**复现契约**：图的可复现性 = `MAPGEN_VERSION + MapGenParams`。落盘后由 `MapData::hash`
覆盖全部层与初始实体，因此 `map_hash`、握手、回放校验无需任何改动。

### 3. 落盘与选择（`crates/client` 菜单 + `map.rs`）

- `MapData` 增加 `to_toml()`（与 `from_toml` 对称；round-trip 测试断言 hash 相等）。
- 菜单地图列表末尾追加「随机地图」伪项：选中开局时，用菜单当前 seed 调
  `mapgen::generate(MapGenParams::default(), rules)` → `to_toml()` →
  写 **`data/maps/gen_<unix>-seed<seed>.toml`**。
- 为什么必须写在 `data/maps/`：`engine::load_data` 用 `map_path.parent().parent()`
  找 `<root>/factions/first.toml`；写到 `out/matches/` 会让 client、tcp_host、对手 Bot
  全部装不到规则表。`Launch.map` 仍是 `PathBuf`，链路（`--map`、握手 `map_hash`、
  观战、回放）**零改动**。
- 菜单 `scan_maps()` **过滤 `gen_` 前缀**：随机图不进可选列表（避免每局多一项），
  但文件保留在对局旁，回放/观战可按日志同名规则找回。
- 菜单调用 `generate` 前需要的 `Ruleset`：复用现有 `load_data(data/maps/duel_64.toml)`
  或读 `data/factions/first.toml`，不新增规则定位逻辑。
- 生成耗时 < 5ms，不需要进度 UI。
- 清理：`gen_*.toml` 目前只增不减，记入 HANDOFF 债务（后续按对局日志存活期清理）。
- 菜单已有可编辑/可刷新 seed；同 seed 复现同图。生成 < 5ms，不需要进度 UI。
- CLI `--map random` 不在 v1 范围（菜单已覆盖；避免给 `tcp_host` 增加生成分支）。

### 4. 文档同步

- 更新 `docs/art/style-bible.md` §6：v1 地形 = 连续场 + 调色板量化/抖动（shader），
  tile 方案推迟；并记录抖动是**唯一允许的渐变处理**。
- 实现完成后在 `docs/AGENT_HANDOFF.md` 记录本次决策与债务。

---

## 测试与验收

`cargo test --workspace` 全绿，新增：

1. 同 seed 同 hash；不同 seed 不同 hash（≥ 50 个 seed）。
2. `walk/build/ore` 与初始实体锚点严格点对称（≥ 100 个 seed）。
3. `validate_map` 对 1..=100 全部通过。
4. 双方出生区洪泛连通。
5. 矿量 ≥ 400k，且每方 12 格内有矿。
6. 可走/可建比例落在区间内。
7. `to_toml → from_toml` 对两张内置图 + 生成图 hash 相等。
8. 地形量化纯函数：对采样色量化后必为 `TERRAIN_PALETTE` 成员（CPU 侧逻辑，shader 同步同一色表）。
9. 生成的 `data/maps/gen_*.toml` 能被 `engine::load_data` 装载并解析到 `data/factions/first.toml`。
10. 地图扫描过滤规则是纯函数：`gen_` 前缀被跳过，内置图保留。

人工/脚本验收：

- `client --demo --shot-dir out/...` 截图：地面仅调色板色、硬边、有抖动无平滑渐变。
- 真实一局：菜单选「随机地图」→ 开局 → 采矿/建造/交火正常，双方镜像公平。

## 留给 builder 的自由

- 噪声层级、阈值、重试上限、矿田半径与数量的具体常数，以验收指标为准调参。
- 菜单随机项的文案与位置。
- `to_toml` 的输出格式细节（可读性优先，列对齐不要求）。


> **后续版本注记（P6）**：`MAPGEN_VERSION` 已升至 **4**（v2 多席 arena / v3 5 席
> 净区修订 / v4 新增 `Layout::Ring` ring 布局，旧全部布局输出保持逐字节不变）。
> 当前 `MapGenParams` 含 `players` 与 `layout: Layout`。
