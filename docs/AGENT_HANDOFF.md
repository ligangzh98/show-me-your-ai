# Agent 交接说明（show-me-your-ai）

> 供后续 agent **原样接续**。先读本文，再读设计文档；**在用户明确批准设计之前，不要写产品代码 / 脚手架 / 装依赖**（spike 除外且须标明可丢弃）。

- **交接写入日期**：2026-12-12（2026-12-13 更新：实现完成并合并）  
- **上一会话工作流**：superpowers `brainstorming` → `writing-plans` → `subagent-driven-development`（22 任务 + 终审 + 两波修复）  
- **设计文档**：[`docs/superpowers/specs/2026-12-12-ra2-like-rts-design.md`](superpowers/specs/2026-12-12-ra2-like-rts-design.md)  
- **设计状态**：**已批准**（2026-12-12）；实现计划 `docs/superpowers/plans/2026-12-12-ra2-like-rts-implementation.md`  
- **实现状态**：**M0–M3 第一版已实现并合并入 `main`**（merge commit `023218a`，45 commits，`cargo test --workspace` = 184 passed / 0 failed / 0 warning）。终审结论「With fixes」→ 两波修复后复审 All addressed。  
- **仓库状态**：Rust workspace（`crates/{protocol,engine,bot_sdk,client}` + `bots/{official,examples/python_miner}` + `data/` + `.github/workflows/ci.yml`）。空目录 `backend/`、`frontend/` 仍未使用（可删）。  
- **用户沟通语言**：**中文**。

---

## 0.0 效率守则（每次会话必读）

用户明确抱怨过：**一轮简单修复要 10 分钟才回复**。绝大部分时间不是花在写代码上，
而是花在"等"上。下面几条是硬规矩，违反就是浪费用户时间。

### 0.0.0 冷启动：这类任务先读哪几个文件

新会话不需要通读仓库（12.6k 行 Rust 读完才是浪费）。按任务类型照表读 3~5 个文件，
再用 `grep -n "fn xxx"` 定位到具体函数读那一段，不要整篇读大文件
（`input.rs` 1552 行、`ui.rs` 1150 行、`render.rs` 966 行）。

| 任务类型 | 先读这些 | 注意 |
|---|---|---|
| AI 行为 / 难度 / 建造序 | `bots/official/src/lib.rs`、`data/factions/first.toml`、`scripts/README.md` | AI 只走公开协议；**能改数据表就别改代码** |
| 战斗 / 伤害 / 索敌 | `crates/engine/src/combat.rs`、`crates/engine/src/verdict/`、`docs/测试规约.md` | 同 tick 同时结算 + 顺手还击，有测试锁住 |
| 经济 / 采矿 / 生产 / 电力 | `crates/engine/src/economy/{mining,production,power}.rs` | |
| 移动 / 寻路 | `crates/engine/src/move_/{path,integrator}.rs` | 确定性关键路径，改必须同步改测试 |
| 地图 / 初始基地 / 矿田 | `data/maps/*.toml`、`crates/engine/src/map.rs` | 点对称是公平性前提 |
| 协议 / 指令 / 观察面 | `crates/protocol/src/{lib,types}.rs`、`crates/engine/src/intake.rs`、`crates/engine/src/hash.rs` | 改指令要同步 hash 编码 + 升版本号 |
| 客户端渲染（实体/投影/深度） | `crates/client/src/render.rs`、`art.rs`、`input.rs` 的 `IsoCam` | 投影基准 `HW/HH/Z_SCALE` 在 `art.rs` 顶部 |
| 客户端 UI / 侧栏 / 输入映射 | `crates/client/src/ui.rs`、`input.rs` | |
| 精灵资产（Blender 烘焙） | `tools/art/make_sprites.py`、`crates/client/src/sprites.rs`、`sprites_meta.rs` | 资产在 `assets/sprites/`；**改参数先渲 1~3 张试片** |
| 宿主 / 对局脚本 / 压测 | `crates/engine/src/tcp_host.rs`、`scripts/README.md` | 验证方式见 §0.0.1，别 `sleep` |

改完先按 §0.0.1 选验证方式，再按 §0.0.2 一条命令拿结果。

### 0.0.1 别用 `sleep` 等实时对局

反面教材（真实发生过）：验证「敌军来袭」误报时，用 `--speed 6/8` + `sleep 40 / 35 / 75`
等了三局，光睡觉 150 秒，中间还得重开进程。

**三种场景，三种做法，都不要手写 `sleep`：**

| 场景 | 做法 | 量级 |
|---|---|---|
| 引擎 / AI 批量行为（平衡、建造序、战斗结果） | `python3 scripts/run_multi_matches.py --seeds 1 2 3 --jobs 4 --speed 20`（并行，产物在 `out/analysis/`） | 一局十几秒，N 局并行 |
| 纯冒烟（能不能跑完 / hash 是否一致） | `target/release/tcp_host ... --fast`（关掉实时 pacing） | 6000 tick ≈ 1 秒 |
| **客户端自身逻辑**（EVA 播报、输入判定、渲染分支） | **抽成纯函数 + 单测**，不要开窗口跑对局 | 毫秒级 |

**`--fast` 不能用来评估 AI 行为**：实测宿主 6000 tick 只花 0.14 秒，Bot 进程根本
来不及读观察/发指令，等于没测。它只适合「跑得完 / hash 一致」这种冒烟。

**客户端逻辑的正确验证方式**是抽纯函数。例如「敌军来袭」的判定应该是

```rust
fn threat_ids(entities: &[EntityView], my_slot: u8, radius: f32) -> BTreeSet<u64>
```

用合成实体在 `#[cfg(test)]` 里测「远处新兵不报 / 8 格内武装单位报 / 持续贴近只报一次」，
比开一局真实对局快四个数量级，而且可复现。

只有**调画面/动画**（精灵锚点、朝向、配色）才需要真的开窗口看，那种情况用
`client --demo --shot-dir` 出截图（10 秒，时间线写死，别在外面再套 `sleep`）。

### 0.0.2 一条命令拿全部结果，不要重复跑同一件事

反面教材（真实发生过）：为了看测试结果先跑一次 `cargo test --workspace`，
为了统计又跑一次，前后一共跑了三次 —— 白等两分多钟。

一次跑完，把要看的都 grep 出来：

```bash
cargo test --workspace 2>&1 | grep -E "^test result|FAILED|error\["
```

编译/检查同理，`build` + `clippy` + `test` 能合并就合并；同一个命令不要为了
不同 grep 条件跑第二遍（管道可以叠 `grep -E "A|B"`）。

### 0.0.3 看效果图先降采样

截图 / Blender 接触表动辄 1280×720、2000×500。**原图读进上下文后会一直存在**，
后面每一步都要重新处理，越到后面越慢。

读之前先缩到长边 ≤ 720：

```bash
# 单张
sips -Z 720 out/shots/shot.png --out out/shots/shot_small.png
# 批量（PIL）
python3 -c "from PIL import Image;im=Image.open('a.png');im.resize((im.width//2,im.height//2)).save('a_small.png')"
```

另外：

- **一轮最多读 1~2 张图**。要多张对比就先用 Python 拼成一张接触表再读。
- **能用数值判断就别用眼睛看**：像素差（`ImageChops.difference` 的 diffpx）、
  alpha bbox、坐标/尺寸断言，都比读图快得多，而且可复现。
- Blender 全量重渲一次是 **8 阵营 × 41 张 = 328 次渲染（分钟级）**。改参数时先渲
  单阵营单方向试片（1~3 张），确认了再全量。

### 0.0.4 一句话总结

> 写代码很快，**等**很慢。任何"等真实时间流逝"或"重复跑同一条命令"的写法，
> 都要先想有没有替代：并行对局 / 纯函数单测 / 合并 grep / 数值断言。
> 一次会话里省下的几分钟，用户是能感觉到的。

---

## 0. 2026-12-13 试玩迭代（最新）

用户逐条试玩反馈已落地：建筑维修/出售、双击设主生产建筑、判负改为「所有建筑被摧毁」
（基地车仍可复活）、建筑/单位美术提亮与细节、README 同步。

### 0.1 多局并发压测发现并修复的 bug（engine 0.20.0）

用 **`scripts/run_multi_matches.py` + `scripts/spectate.py`**（已提交，见 `scripts/README.md`）
并发跑官方 AI vs 官方 AI（field_96，多 seed，20× 加速）：

1. **两支军队互相穿过、只拆建筑**：显式 `Attack` 只打指定目标，路过的敌军完全不理。
   修：有序攻击也先打**射程内最近的敌人**（原目标保持；没近敌再继续追原目标）。
2. **同 tick 先手优势**：战斗按 `EntityId` 升序立即扣血，低 id/席位先开火、先杀对方
   还击打不出（镜像局稳定偏向一席）。修：tick 开头**收集全部射击**，随后统一扣血
   （同时结算）；新增互射同归于尽测试。
3. **Python 示例漏解码 `production`/`pending_placement`**：永远确认不了 Build、
   也看不到已完成待放置 → 建房链卡死，并留下不可摧毁的 pending 让对局拖到 timeout。
   修：解码补字段 + selftest 断言。
4. **Python 示例队列忙检测大小写错**（线格式是小写 `"vehicle"`）：狂发 `Train`，
   排出一队矿车/载具。修：小写比较；队列非空不下单。
5. **2× 生产下 AI 仍按 1× 估算完成时间**：`ready_est = sent + cost`，每栋建筑白等
   约一半时间。修：官方 AI / Python 示例都用权威 `pending_placement` **一出现就放置**。
6. **官方 AI 每 tick 重选最近目标**：命令抖动 / 路径反复改向。修：目标仍存活且队容
   不变时不重发，近敌交给引擎「顺手还击」。

### 0.2 参数观察

- 多局镜像：修复后 seat0 7 / seat1 5；出生点已改为偏向地图中心（点对称地图上两家
  出兵点镜像），不再依赖「都往左上/右下扫」的字典序。
- 矿量 2,023,200；矿车载量降到 300、采集 5/tick（满载 60 tick ≈ 3 秒），单局采矿
  更慢但仍足够支撑 2–4 台矿车的经济（等级越高矿车越多）。

### 0.3 2026-12-13 第二轮用户需求（已实现）

1. **AI 三档**：`bots/official` 新增 `AiLevel::{Weak,Medium,Master}`（默认为弱），
   启动器菜单「对手」右侧可选，命令行 `official --level ...`。
   三档共用核心建造序（两电厂 + 精炼 + 兵营 + 车厂 + 第三座冗余电厂，保证不低电），
   差异为矿车目标 2/3/4、推线阈值 3/4/4、中/大师优先攻击敌方作战单位。
2. **采矿节奏**：`first.toml` 矿车 `capacity 500→300`、`amount_per_tick 25→5`
   （满载 60 tick），矿车会在矿区停留；等级越高矿车越多。
3. **出兵点**：`spawn_cell` 在第一个有空位的环上选**离地图中心最近**的格，
   等距按 `(y,x)` 收口；点对称地图上两家出兵点镜像。
4. **pending 免死漏洞**：`has_build_means` 不再把 `pending_placement` 当「还活着」；
   已完成未放置建筑不可被摧毁，不能用来拖 timeout。测试与 README 已同步。

### 0.4 100 局压测 + 等级平衡（2026-12-14）

- 100 局（弱/中/大师镜像 + 跨档）全部正常终局；无出界、负资金、矿量回升、无矿车、
  无建筑等硬异常。
- 81 局出现低电告警，逐局核对**全部发生在建筑被摧毁之后**；开局建造序电力充足，
  不是 AI 少建电厂。
- 已修：
  1. 多矿车挤同一最近矿格 → 自动选矿优先未被同席位认领的格（全被认领才回退）；
  2. `field_96` 初始 MCV 只按格子点对称，2×2 占地实际差 1 格 → 座位 1 改到
     `(82,82)`，并加地图占地对称测试；
  3. AI 建筑放置候选改为偏向地图中心（与出兵点同向），降低“一方往中心、
     一方往边缘”的布局偏差。
- 仍未解决（需用户/设计决策）：
  - **镜像座位偏差**：修复后弱版镜像仍约 16:4 偏 seat1，大师镜像约 9:1；
    根因与 2×2 MCV → 3×2 建造厂、不同建筑 footprint 在点对称地图上的偏移有关。
    彻底解决要么重做地图基地/占地布局，要么部署时按中心对齐（会改规则手感）。
  - 后续按“闲钱转产能”加动态扩建：资金 ≥2500、单位队列忙、陆军 ≥5 时扩生产
    建筑；中 2 兵营/1 车厂，大师 2/2，大师第二车厂延迟到陆军 ≥6。
  - 同一 seed 交换座位复测 40 局（每等级对 20 seed × 两方向）：大师 vs 弱
    大师 38/40；中 vs 大师中 21/40、大师 19/40。但中/大师组 seat0 赢 39/40，
    19/20 配对结果随 seat0 翻转——当前强烈座位优势盖过等级差，不能据此判断
    中/大师强弱。
  - 低电应急目标固定；动态矿车采用卡钱阈值（矿车成本 + 400），前 2 台保底。
- 低电应急补电厂：初版每 tick 用「当前电厂数 +1」当目标，放下后会无限补
  （大师一局造到 10 座）；已改为**触发时固定目标**，补足即停；单测覆盖
  「低电发 Build → 来电后阶段结束」。
- 中/大师额外矿车改为**经济压力驱动**：资金 < 矿车价 + 缓冲时优先矿车，
  资金宽裕时优先作战单位；前 2 台矿车始终优先。单测覆盖 1700 资金出矿车、
  5000 资金出步兵。
- 中/大师**高资金动态扩建**：核心建造序完成后，资金 ≥2500、单位队列忙、
  陆军 ≥5 时补第二兵营/车厂（供电不足先补电厂）；上限中 2 兵营/1 车厂，
  大师 2/2，第二车厂等陆军 ≥6 再上。单测覆盖扩建与补电优先级。

### 0.5.1 2026-12-14 Blender 精灵接入（电厂 + 坦克）

用户拍板方案 B：**Blender 只做离线建模/渲染，输出 PNG 精灵**，运行时保持像素等轴，
程序化 fallback 保留。已完成的链路：

- **样片迭代**：v1（像玩具）→ v2 厚重版（水泥/钢铁材质、积灰渐变、屋顶改橄榄灰、
  履带改上下导轨 + 外露负重轮）→ 用户确认风格。
- **投影标定**：Blender 相机方位 45°、仰角 20.7°（2:1 等轴）、对准世界原点；
  精灵按 `zoom=64`（1 格 = 64×32 px）换算；**渲染后水平镜像**，让 +x/+y 的屏幕方向
  与 `art::IsoCam` 一致（方向序号 d 与 `Facings` 一一对应）。
- **资产**：`assets/sprites/power_plant/f0..f7.png`（2×2 单朝向）、
  `assets/sprites/tank/f0..f7.png`（8 列方向 × 5 行：车体 4 帧 + 炮塔层）。
  8 套阵营离线烘焙（蓝红绿黄青紫橙白），运行时**不染色**。
- **代码**：`crates/client/src/sprites.rs`（加载/贴图，缺失返回 `None`）、
  `sprites_meta.rs`（脚本生成的尺寸与锚点常量）、`render.rs` 的 `SpriteSlot`
  按规则表判定走精灵还是程序化几何、`art::FACTION` 扩到 8 色。
- **校验工具**：`cargo run -p client -- --sprite-sheet out/shots` 出接触表 BMP。

已知取舍：坦克纵向用 `scale.z = 1.3`（不是 1.5）——按 1.5 严格对齐游戏 `Z_SCALE`
会让车体变"面包"，1.0 又太扁。批量做其它单位时应先标定一次统一比例。

### 0.5.1b 2026-12-14 补齐其余 7 个条目（9/9 全部精灵化）

上一版只有电厂 + 坦克是 Blender 精灵，其余 7 个条目还是 `art.rs` 的运行时几何。
本轮补齐：**建造厂 / 精炼厂 / 兵营 / 战车工厂 / 矿车 / 基地车 / 步兵**。

- **可复跑建模脚本**：新增 `tools/art/blender_models.py`（之前只有 `.blend` 在 `out/` 里，
  不可复跑）。材质（噪波 + 色带 + 按世界 Z 的积灰压暗）、灯光、相机参数**抄自**
  `sample_v2.blend`，所以新建筑与既有电厂同一套质感；8 阵营按材质换色离线烘焙。
- **坐标约定**：与 `art.rs` 完全一致（1 单位 = 1 格）。建筑占 `[0,fw]×[0,fh]`、
  单位占 `[0,1]` 且 y 对称、**+x = 车头**；发射时平移到「锚点 = 占地中心」，
  8 方向靠绕原点旋转 45°×d + 后期水平镜像（与坦克同一约定，已用 alpha IoU=1.000 对齐验证）。
- **纵轴标定**：建筑 `scale.z = 1.5`、车辆/步兵 `1.3`（与既有电厂/坦克一致）。
- **`make_sprites.py` 泛化**：条目表驱动，读 `out/blender_models/raw/<item>/render.json`
  拿 `ortho/帧数/占地`（不再硬编码尺寸），产出 `assets/sprites/<item>/f0..f7.png`
  + 生成 `sprites_meta.rs` 的 `Meta` 规格表（cell/origin/dirs/frames/turret）。
  裁切留 1px 余量给描边。电厂/坦克标记为 legacy，仍从 `out/blender_sample_v2/raw_game/` 烘。
- **客户端**：`render.rs` 的 `SpriteSlot` 枚举换成 `sprite_key(def, is_unit) -> Option<&str>`
  （按规则表字段判，不硬编码 id）；`sprites.rs` 改成表驱动 `draw(key, seat, dir, frame, …)`
  与 `draw_icon`；**侧栏 / 选中面板图标也改走精灵**（之前是程序化网格，与场上两套长相）。
- **新模型要点**：建筑统一「底座 + 倒角墙 + 阵营色檐带 + 女儿墙 + 屋顶设施 + 门窗卷帘 +
  爬梯/管廊/危险条 + 污渍锈斑」；矿车/基地车车头朝 +x（旧 `art.rs` 矿车驾驶室在车尾，
  精灵版已纠正），基地车是「驾驶室 + 设备舱 + 折叠臂 + 打包的建造厂钢板」，2×2。
- **校验**：`cargo run -p client -- --sprite-sheet out/shots` 一张图看 8 阵营（建筑）
  与 8 方向（单位）。

耗时参考：全量重渲 `8 阵营 × 100 张 ≈ 3 分钟`（EEVEE 0.25s/张），改参数时先
`--faction 0 --res 400` 出试片，别直接全量。

### 0.5.1c 2026-12-14 步兵放大 + 炮塔独立瞄准（顺手修掉 8 方向镜像）

用户试玩反馈：① 步兵太小认不出来 ② 坦克炮塔要能独立转向。

**步兵**：总高 0.41 → 0.62 格、头盔直径 0.17 格（≈8px）、上身加宽，纵轴拉伸 1.3 → 1.42、
平面 1.06；精灵格 22×28 → **28×44**。原则是**刻意夸张**（大头/大盔/粗腿），
靠剪影读「这是个人」——1 格只有 64×32 px，真比例必然糊成一坨。

**炮塔独立瞄准**（不改引擎状态、不动确定性）：
- `EntityView.turret: Option<u8>`（protocol **0.10.0**）：**只在有攻击目标时下发**，
  引擎在 `entity_view` 里按 `attack_target` 相对位移算 `facing8`——观察期派生、
  **不入状态哈希**（world hash domain 仍 v14，引擎 **0.23.0** 只是线格式变了）。
- 客户端 `input::Turrets`：`Some` 就更新、`None` 沿用上次（目标死了炮塔不乱转）；
  渲染时车体列 = `Facings`，炮塔行 = `Turrets`，坦克图集第 5 行（`meta.turret`）。
- 8 方向口径统一到 `protocol::facing8(dx, dy)`（纯整数，22.5° 扇区，`tan22.5 ≈ 0.4142`），
  **顺手修了一个老 bug**：客户端 `Facings` 早先是手写的 `atan2` + 偏转，实际是
  `d = (6 − k) mod 8` 的**镜像映射**（+x 被映射到第 6 列），车体会横着开。
  现在车体/炮塔/精灵列号三处同一个函数，单测 `protocol/tests/facing.rs` 逐点对齐
  `atan2` 取整口径。
- 引擎侧测试 `test_observation_reports_turret_facing`：东/南/西北三个目标方向 +
  「无目标不下发」；炮塔角度用 `facing8` 断言，防再次漂移。

### 0.5.2 2026-12-14 修复「敌军来袭」误报

现象：对局里一直频繁播「敌军来袭」，但根本没交战。

原因：`enemy_incoming` 的触发条件是「**任何新的敌方单位出现在观察里**」，
而 AI 只要有矿就持续出兵（`build_time = 1`），于是每 5s（节流）报一次，
与「有没有打过来」完全无关。

改为威胁判定：敌方**带武器的单位**进入己方任意实体 `THREAT_RADIUS = 8` 格内才算威胁；
只在「有新的敌人进入威胁圈」时播一次（限流 8s），持续贴近不重复刷屏。
实测：master AI 一局里只播 1 次（威胁 2 个，随即被推平）。

### 0.5 状态

- `cargo test --workspace` 全绿；`cargo build --release --workspace` 通过。
- engine **0.23.0**、protocol **0.10.0**、world hash domain **v14**、LOG_FORMAT **2**。
- 以上代码改动已提交；并发对局脚本在 `scripts/`（`run_multi_matches.py` /
  `spectate.py` / 说明 `scripts/README.md`）。

---

## 1. 用户要什么（一句话）

做**尽量还原红警 2 手感**的单机 RTS；技术倾向 Rust；**自定义 AI（进程外 Bot）是必须能力**；当前只要单机，形态是 **玩家 AI vs 电脑 AI**（官方电脑也是 Bot）。人手可玩，但架构按可挂 Bot 优先。

---

## 2. 已拍板决策（勿重新问，除非用户改口）

| 主题 | 决定 |
|------|------|
| 手感 | 红警式核心循环优先，不是泛 RTS 壳 |
| MVP 玩法 | 矿车经济、兵营/战车工厂、基础兵种对撞、小地图、成组编队 |
| 明确后置 | 海空军、超武、完整双阵营科技、战役、真人联网 |
| Bot 接入 | **方案 1：进程外**（本地 socket + 结构化消息，JSON 起步） |
| 运行时 | **方案 A：本机 Rust 权威引擎 + 薄客户端**（对局不在浏览器里算） |
| 实现路径 | **路径 1：自研确定性 `engine` crate + 轻量原生客户端**；Bevy 若用只进 client |
| 第一版客户端 | **原生窗口**；浏览器/WASM 壳后置（M4） |
| 画面 | 第一版**正俯视素颜**；规则按红警式格子/占地；斜 45° 以后换皮 |
| 电脑 AI | **官方也是 Bot**，同一观察/指令协议，无引擎内开挂大脑 |
| 阵营 | **数据驱动 + 能力组件**；第一版只填一张表 |
| 开局 | **基地车部署**；**不要第二基地** |
| 胜负 | **击溃为主**（无可重建建造手段）+ **软超时兜底**；双清非默认；击溃优先于超时 |
| 确定性 | 世界状态整数/定点；统一舍入；确定性寻路；回放读**指令日志**不重驱 Bot |
| 输入 | 逻辑 tick 推进；世界不因 Bot 停表；建议 N=1；人类本机小宽限；迟到以引擎入队为准 |
| 电力 | 第一版**最小闭环**（低电主要罚生产） |
| 旁观 | 双 Bot 时客户端**上帝全图只读**；参赛 Bot 走过滤观察 |
| 观察公平 | 实体 + **经济摘要**都过滤；参赛默认**不含敌方经济** |

细节、约束原文、分期 M0–M4、验收标准 → **以设计文档为准**（本文是索引，冲突时信设计文档）。

---

## 3. 会话里走过的取舍（避免接盘 agent 再推销已否决方案）

1. 用户先要「设计」；空仓 brainstorming。  
2. 动机澄清：手感 + 自定义 AI 都必须。  
3. MVP 内容由用户列出（矿车/兵营车厂/对撞/小地图/编队）。  
4. Bot：否决 WASM 插件与纯内嵌脚本 → **进程外**。  
5. 运行时：详细对比 A/B/C 后用户选 **A**（不是纯浏览器权威模拟 B，也不是长期一体桌面 C）。  
6. 呈现：选 **3**（规则红警式 + 顶视素颜）。  
7. 前端：选 **2**（先原生窗）。  
8. 电脑 AI：选 **1**（也是 Bot）。  
9. 阵营：选 **3**（结构多阵营，内容一张表）。  
10. 实现：选 **路径 1**。  
11. Builder-check 三问用户答：胜负要素、基地车开局、上帝旁观 → 文档先写成「双清」合成规则。  
12. 外部 review #1：浮点/超时/胜负/电力等 → 用户同意按建议改胜负为**击溃+软超时**，并吸收 P0/P1/P2。  
13. 外部 review #2：寻路确定性、定点舍入、部署过渡态、击溃优先、数据前提、人类宽限、经济摘要 → **已全部属实并写入文档**。  
14. 用户本轮要求：把上下文写成其他 agent 可读文件（即本文）。  
15. 第三轮 review：P0/P1 已吸收进设计文档（席位离场语义、矿车自动寻矿 + 矿区储量、协议世界量整数化、状态哈希覆盖 + 确定性卫生红线、握手/日志元数据、部署过渡态归宿写死、tick 默认 20 Hz、M0 自检三件套）；P2 留备忘在「留给 builder 的决定」。  
16. 第四轮 review（外部明细 8 条）：采纳 6 条并改写文档（部署过渡态**原子化建模**、数值语义契约、同 tick 终局优先级**离场 > rout > timeout**、低电惩罚非零下限、哈希剔除日志游标、日志头部补 tick 速率/换算表版本、rout 引用建造手段抽象）；**纠正 2 条**——「deploy 抖动免死」不成立（活 MCV 本身即否决 rout，抖动无增益，仍采纳原子化作简化）；「trunc 负向不对称」不成立（trunc 奇对称），换记真坑「小增量截断吞零」。  
17. 第五轮 review（6 条全收）：终局两规则内部矛盾消歧——**「双方各有败因→一律平局」为第一原则**，reason 优先级仅作细分，废止「离场→离场方负」的跨类表述；「建造中实体不计电力」上提硬约束（自救链条闭合）；移动积分器状态入哈希 + 跨格判定 tick 规则；验收 2 改「合法终局含平局」；「建造厂（在建）」与「未放置建筑」互斥澄清；离场落 tick 的一致性口径（回放层承诺，by design）。  
18. 第六轮 review（4 条全收）：废止「resign 立即判负」——**所有败因在稳定评估点齐套后裁决、无抢跑终局**（否则 resign/disconnect 同类败因裁决不一致，且绕过双败平局）；终局事件结构写死为**每席位 `result`+`reason`**、平局统一口径（互灭与跨类双败同记录）；M0 三件套改为**随里程碑递进的回归套件**（M0 骨架、M2 起须含移动/交战日志）；M2 补离场类终局验收。  
19. 第七轮 review（3 条全收）：**裁决条款收敛为「终局裁决（唯一权威）」单一小节**（终结三次同构自撞的结构性根源）；废止 rout「立即终局」无条件措辞（rout 与其它同 tick 败因齐套、可升平局；rout>timeout 由超时前置条件天然保证，timeout 仅在无席位败因时走计分）；验收第 6 条改为「三件套按里程碑递进」。  
20. 第八轮 review（他人清单：6 实质 + 5 次要）：1 条（timeout/rout 交互）已被七次修订实质覆盖，补显式声明「timeout 不参与双败平局」；其余全收——部署过渡态**状态转移表**（取消≠击毁）、电力结算时点、宽限指令按生效 tick 入日志、M0 用例替换升级硬要求、握手必须显式带 `coord_scale` 等字段、元数据不符中止、M2 补 resign+disconnect 用例、已知债务补引擎主动 kill Bot。  
21. 第九轮 review（他人清单：4 必须 + 5 优化 + 5 注释 + 用例清单，全收）：日志持久化/引擎崩溃语义、指令应用顺序（`player_id`+`seq`，禁依赖到达序）、地图初始实体校验、MineOre 干预边界（方案 A）；队列退款升 M1、指令上限升 M0、溢出定死饱和、哈希性能口径、客户端预测限渲染层、小地图数据禁出协议、by-design 单测警示、软超时默认权重、附录 12 条边界回归用例。  
22. **用户批准设计（2026-12-12「设计通过」）**，并提供 `docs/测试规约.md`（TDD 用例清单，自称对齐八次修订版）。已对照**九次修订版**补齐 8 处缺口：溢出饱和、游标不入哈希、握手 scale 字段、2^53 精度、日志版本拒绝、指令上限、队列退款、未放置建筑不否决 rout、timeout 不凑平局、小地图禁聚合。随后按 `writing-plans` 产出实现计划。

---

## 4. 硬性流程门闩（superpowers）

当前停在 **brainstorming → 设计文档待批准**。

1. **用户批准设计文档**（明确说通过 / LGTM / 可以写计划 等）。  
2. 将设计文档状态改为「已批准」，必要时记批准日期。  
3. **下一步技能**：读取并执行  
   `~/.claude/plugins/cache/claude-plugins-official/superpowers/7.0.2/skills/writing-plans/SKILL.md`  
   （或用户环境中等价的 `writing-plans`），产出实现计划（通常落在 `docs/superpowers/plans/`）。  
4. **在此之前禁止**：创建 Rust workspace、写 engine 代码、装依赖、当「已经开干」。  
5. 例外：用户明确要求 throwaway spike 时可做，且须标明可丢弃，保留成果需重新过设计门闩。

用户规则摘要（接盘时仍有效）：

- 回复 **中文**。  
- **不要**在未要求时 git commit / 开 PR。  
- 前端若做落地页另有视觉规则；本项目第一版是游戏客户端，以设计文档为准。

---

## 5. 建议仓库形态（设计已写，实施时再建）

```
crates/engine      # 权威模拟（定点、确定性、指令日志）
crates/protocol    # 可选拆出
crates/client      # 原生顶视
crates/bot_sdk
bots/official
bots/examples/*    # 含非 Rust（如 Python）示例
data/factions/*
data/maps/*
```

现有 `backend/`、`frontend/` 为空占位；实施时可迁移或删除，**以 crate 边界为准**。

---

## 6. 接盘后立刻该做的事（清单）

第一版已交付（M0–M3 合并入 `main`），当前交接面向**下一步迭代**：

- [ ] 通读设计文档 + 本交接 §2（已拍板决策）——不要重开已定的东西。  
- [ ] 剩余**只有用户能做的验收**：真人用客户端打一局（部署→采矿→造兵营/车厂→出兵→编队交战）；双 Bot 局开上帝旁观。  
- [ ] 之后若要继续：M4（Web/WASM 壳、斜视客户端、第二阵营、真雾战）或补已知债务。  
- [ ] 法律：不要用红警 2 商业资产/正式商标作为发布内容（设计已写）。

---

## 7. 已知债务 / 易踩坑

- **第一版残余债务（终审裁定交付，未返工）**：`bots/examples/rust_echo/README.md` 一处事实过期；`map.rs` 模块注释称「不新增哈希覆盖字段」（`ore_regen_per_tick` 已入哈希）；`LOG_FORMAT` 未随世界域 v8→v9 升且 `replay` 不比 `engine_version`（实际风险为零：旧日志必被 map_hash/矿量门禁拒）；TCP 宿主 accept 超时路径未 join 已启动席位线程（bin 退出无影响，库调用者会泄漏）。
- Bot 资源隔离（第一版：崩溃/断开不连坐引擎即可，已由 EOF/RST/写失败检测 + kick 实现；CPU/内存配额未做）。  
- 真雾战表现可后补，**过滤管线第一天就存在**（`observe.rs::visible` 单一入口，已是事实）。
- 「第二阵营只加数据」= 已有能力组合；新能力仍要加代码。  
- 官方弱 AI 存在资金竞态与「被毁后不重建」的局限（弱水平可接受）。
- 性能：每 tick 每个有目标实体重算 A* + 每 tick 全量哈希，百单位级以下够用，更大规模是后续优化点。
- 寻路/伤害舍入/击溃优先级若再被「留给 builder 随便做」会毁掉确定性与终局——约束已实现且有测试锁住，**改动必须同步改测试**。

---

## 8. 相关路径速查

| 路径 | 用途 |
|------|------|
| `docs/AGENT_HANDOFF.md` | 本交接（会话上下文） |
| `docs/superpowers/specs/2026-12-12-ra2-like-rts-design.md` | **设计真源（已批准）** |
| `docs/测试规约.md` | **测试真源**（TDD 用例清单，M0→M3 分层） |
| `docs/superpowers/plans/2026-12-12-ra2-like-rts-implementation.md` | **实现计划**（22 个任务，已全部完成） |
| `crates/protocol` | 消息/整数 JSON 契约/定点算术/握手 |
| `crates/engine` | 权威模拟（tick/经济/生产/战斗/终局裁决/观察/日志/宿主） |
| `crates/bot_sdk` | Bot 连接层（TCP + 内存） |
| `bots/official`、`bots/examples/python_miner` | 官方 AI、第三方示例 |
| `crates/client` | macroquad 顶视薄客户端 |
| `data/{maps,factions}` | 地图与规则表 |
| `scripts/run_bot_match.sh` | 一键无头双 Bot 对局 |
| `.github/workflows/ci.yml` | CI（全量测试 + M0/M1/M2 回归） |
| `backend/` / `frontend/` | 空占位，可删 |

---

## 9. 给接盘 agent 的开场白建议

> 第一版（M0–M3）已实现并合并入 main，184 测试全绿。设计在 `docs/superpowers/specs/2026-12-12-ra2-like-rts-design.md`，交接在本文件。先确认用户是要做验收（真人一局 / 双 Bot 旁观）还是要开下一阶段（M4 或补债务）。

---

## 10. 流程门闩状态

**已解除**：设计已批准（2026-12-12）、实现计划已执行完毕、分支已合并（`023218a`）、工作树已清理。
下一步由用户决定：人工验收 → 或开 M4 / 债务清理（届时重新走 brainstorming → writing-plans）。

---

## 11. 2026-12-14 地图：像素化地形 + 随机生成

**设计/计划**：`docs/superpowers/specs/2026-12-14-pixel-terrain-and-mapgen-design.md`、
`docs/superpowers/plans/2026-12-14-pixel-terrain-and-mapgen-implementation.md`（Native 执行，任务级 TDD）。

**已拍板**
- 视觉走「连续地形 + 像素化」：地面绘制阶段整体套自定义材质，量化到 `art::TERRAIN_PALETTE`（26 色）
  + 4×4 Bayer 抖动；不做 tile 资产（`style-bible §6` 已修订）。
- 随机图由引擎内 `mapgen` 生成：全整数、`(MAPGEN_VERSION, MapGenParams)` 决定性、180° 点对称、
  2 格边框、按 seed 取 94 分位定岩地、3 块矿田/半区、两席 MCV 镜像、出生点连通性重试（≤8 次）。
- 菜单地图列表末尾新增「随机地图」：开局时生成 `data/maps/gen_<unix>-seed<seed>.toml`；
  `scan_maps()` 过滤 `gen_` 前缀，避免污染可选列表。

**约束与债务**
- **`MAPGEN_VERSION` 升级 = 回放破坏性变更**（旧 seed 不再得到同一张图）。改噪声/阈值/矿田/出生点必须 +1。
- 随机图落盘目录必须是 `data/maps/`（`load_data` 靠 `parent().parent()` 找 `factions/first.toml`）。
- `data/maps/gen_*.toml` 目前只增不减，需要后续按对局日志存活期清理（未实现）。
- 地形材质双后端（MSL/GLSL）；本机实测走 OpenGL 分支，Metal 分支未在真机验证。
- 随机图第一版无内部水体（`MapData` 无水域层），内部障碍一律按岩地渲染。

---

## 12. 2026-12-14 多席位（2–5）/ 1v4

**状态**：功能实现、`cargo test --workspace` 全绿；**性能闸门已过**（见下），分支 `multi-seat-5p`
（未提交，按项目规则不自动 commit）。
**版本**：engine 0.24.0、protocol 0.11.0、LOG_FORMAT 3、MAPGEN_VERSION 2。

**规则**
- 最多 5 席（1 真人 + 4 AI）；模式 1v1 / 自由混战(5) / 1v4。
- 队伍是比赛配置（`TeamAssignment`，握手/日志头传递），不进 `WorldState`/状态哈希。
- 逐席位淘汰：有败因即出局；**对局继续时**销毁残军、清队列；**终局 tick 不销毁**
  （1v1 终局世界状态不变）。≥3 席世界才做指令闸门（2 席夹具兼容）。
- 最后一队获胜；最后存活席位同 tick 全灭 → 平局；软超时在存活队伍间按总分。
- 真人出局 → 客户端显示 DEFEAT/DRAW 并退出；不做死后观战。

**地图**
- `data/maps/arena_128_5p.toml`：128×128，中心 + 四向中点，不做对称复制；
  每席 15×15 净区、一块等量矿、全图连通。
- mapgen v2 只支持 players=2/5；旧 2 席点对称路径未变。

**已知取舍/债务**
- 1v4 里拆掉一个 AI 基地会连带销毁其残军（斩首收益高）。
- 超时在 1v4 通常由 AI 队总分获胜（有意的“拖时间不算真人赢”）。
- 地图不做严格对称：座位间地形有差异，按 2–5 席多 seed 抽样看胜率。
- **5 席基地净区 15×15、矿田外偏 18 格**：早期 5×5 净区会让 AI 的精炼厂/车厂
  永远放不下去（钱扣了、pening 卡死），表现为“基地只造 1 座电厂、0 兵”。
- **AI 主对手顺序**：每个 Bot 开局按 slot 轮转排列敌方席位，只打当前主对手，
  出局后切下一个；FFA 不再全员挤最近一家，1v4 下自然只剩真人一个目标。
- **5 席推线阈值降到 2**（`alive_players.len()>2`）；1v1 仍按等级 3/4/5。
- **性能路径缓存（仅 ≥3 席启用）**：每条 leg 的 A* 只算一次；目标变化/下一路点
  被新建建筑挡住/路径耗尽才重算；每 tick 最多 8 条重算（固定预算 + 升序），
  避免换目标时的 0.5s 卡顿。1v1 仍走原逐 tick A*，行为不变。
- **闸门结果**：`integration_multi_seat::test_perf_five_seats_250_units`（release，
  250 单位/6000 tick/5 份观察）**p50 0.10ms、p95 1.04ms、max 23.47ms**（闸门 25ms）。
  真实 5 Bot 1v4 100×：p95 0.26ms、max 4.46ms，**6502 tick 终局**；
  5 Bot FFA 100×：p95 0.26ms，**9313 tick 终局**（seed 7）。
- 5 Bot 低倍速（20×/4000–6000 tick）有时仍在建造期、未终局；这是对局时长问题，
  可用 12000 tick 上限或 100× 压测复现终局。
- 5 Bot FFA 40×/6000 tick 冒烟未终局（AI 未打起来），端到端终局仍需更长时间/调参验证。

---

## 13. 2026-12-14 本地 LLM 全权代打（Local LLM Commander）

**设计/计划**：`docs/superpowers/specs/2026-12-14-local-llm-commander-design.md`（已批准）、
`docs/superpowers/plans/2026-12-14-local-llm-commander-implementation.md`。

**是什么**：菜单「我的席位」可切成 **本地 AI**——开局前配置/检测一个 OpenAI 兼容端点
（Ollama / LM Studio / vLLM 都行），开局后由该模型**全权**发指令（建造/放置/出兵/采矿/移动/攻击），
玩家以旁观身份看它打。引擎、协议、哈希、日志、回放**零改动**。

**文件**：
- 客户端：`crates/client/src/llm.rs`（档案 + 检测状态机 + 开局参数）、`menu.rs`（我的席位行 + 配置模态 + 闸门）、
  `main.rs`（旁观闸门 + 看门狗 + Bot stdout 泵）、`ui.rs`（`draw_ai_panel`）、`l10n.rs`（文案键）。
  客户端新增依赖 `serde`/`serde_json`（依赖图里已有，只读写档案）。
- Bot：`bots/llm_commander/{protocol,commander,main}.py`（规则表在 `commander.py`；仅标准库；`--check` / `--selftest`）。
- 脚本：`scripts/run_llm_match.py`（`--mock` 冒烟 / `--report` 里程碑报告）。

**关键机制**：
- 就绪闸门 = 客户端**先以旁观席位 8 连上**，再拉 official(slot 0) 与 LLM Bot(slot 1)；20 秒看门狗。
- 检测 = Bot 自己的 `--check`（`GET /models` + 一次 JSON 合规补全），25 秒看门狗，菜单不阻塞。
- 档案在用户配置目录（0600、原子写、不进仓库）；密钥走环境变量 `LLM_API_KEY`。
- 失败策略：单轮 15 秒超时，连续 3 轮失败 → Bot 退出 → 宿主按 `disconnect` 判负。

**已知限制 / 债务**：
- 模型水平决定观感（7B 级大概率打不好）；`--report` 是可打性的客观标尺。
- 思考型模型（deepseek-flash / qwen3 thinking 等）会先写一大段思考再给 JSON：
  单轮 `max_tokens` 默认 1536（`--max-tokens` 可调）；若面板频繁出现
  「只输出了一堆思考、没等到 JSON」→ 换非思考模型（如 `deepseek-chat`）或调大上限。
- 菜单输入不支持 IME（中文名只能粘贴）。
- 文本输入没有选区模型：**粘贴 = 整栏替换**（`⌘V` 或模态里的「粘贴」按钮），没有逐字光标。
- 档案可存多份（最多 20），配置模态有 `新建 / < > / 保存 / 删除`；配置文件路径直接印在模态底部，
  也可以手改文件（macOS `~/Library/Application Support/show-me-your-ai/llm_profiles.json`、
  Linux `$XDG_CONFIG_HOME/show-me-your-ai/llm_profiles.json`、
  Windows `%APPDATA%\show-me-your-ai\llm_profiles.json`）。
- 若端点只支持 `/v1/models` 但 chat 返回 HTML，检测会停在 `chat_json` 并给提示。
- **建筑计划队列在 Bot 侧**（引擎建筑是单槽）：模型用 `plan_build`（上限 10、`front` 插队）排队，
  `unplan_build` 按「名字+同名序号」撤、`cancel_build` 取消在造的那栋；读线程每帧检查，
  槽空+钱够就自动派发队头（面板显示「自动：开始建造 X」），不等模型下一轮。
- **观战看不到参赛方生产队列是协议设计**（`Observation.production` 只发给参赛席位）：
  Bot 每轮自己发一行 `[Q] 生产：… ｜ 待放置：… ｜ 部队：… ｜ 在建：…`，客户端把 `[Q]`
  行固定在左侧栏顶部显示（不进滚动历史）；已放置建筑的施工进度由实体 `constructing` 画在图上。
- **「指挥」模式（混合，2026-12-15）**：启动器「代打风格 [全权/指挥]」→ `--mode hybrid`。
  `bots/llm_commander/hybrid.py`：意图 JSON（`build_order`≤10 / `miner_target` / `train` 配比 /
  `army_target` / `stance` / `attack_target`）→ `Executor.tick` 每帧产指令：
  开局 deploy、待放置螺旋找合法格（`BUILD_RADIUS=8` 与引擎 `map.rs` 同步债务）、
  `build_order`（替换语义、同列表幂等、开头 awaiting 同名被吞）、采矿/补矿车/配比出兵、
  逐单位 10 格索敌（威胁分 `damage*1000//cooldown` 优先，再比距离、再比 id）。
  **执行器不造 `build_order` 之外的建筑**。默认 cadence 5s、超时 60s 不变、传输失败退避
  2/4/8/15s 且不判负；schema 错误按正常 cadence 回喂。全权模式不受影响（`Link` 改为 on_obs 回调）。
- **本地 AI 只支持 1v1**：切到自由混战/1v4 会自动退回「我自己」；强行开局会被闸门拦下。
  替身 Bot 目前固定坐 1v1 的真人席位（1），客户端旁观席位 8。
- 与多席位已合并：启动器同时有「模式」与「我的席位」两行；`prepare_game` 用
  `mode.seats()/teams()/human_slot()` 拼宿主与握手，LLM 分支只覆盖席位号与旁观角色。

---

## 14. 2026-12-14 降低真人 vs NPC 难度（A+B）

**设计/计划**：`docs/superpowers/specs/2026-12-14-lower-ai-difficulty-design.md`、
`docs/superpowers/plans/2026-12-14-lower-ai-difficulty-implementation.md`。

**状态**：实现完成，分支 `lower-ai-difficulty`（按项目规则**未 commit**，待用户提交）。
**版本**：engine **0.25.0**；protocol / `LOG_FORMAT` / 世界哈希域 / `ruleset_hash` /
`MAPGEN_VERSION` 均未变。

**改动**：
- **新手 AI 档**（`AiLevel::Rookie`，CLI `rookie`，菜单默认，循环 新手→弱→中→大师）：
  两座电厂（不建第三座冗余）、2 台矿车、步兵/载具正常交替；首波延迟 4800 tick
  （4 分钟），之后每 900 tick（45 秒）派最多 2 个**尚未派出过**的陆军（`sent_wave`
  记录 id）；不扩建、低电不自动补电厂；目标选择同弱版（最近实体）。
- **移动中还击**（`combat.rs`）：有武器且无攻击目标的移动单位也能自动索敌并开火，
  只开火、不站桩、不追击、**不打断 `move_target`**；目标死亡/走出射程只清
  `attack_target`/`auto_attack`；`apply_damage` 与 `apply_sell`（`economy/repair.rs`）
  对 `auto_attack` 单位不清 `move_target`。
  `test_auto_acquire_respects_orders_and_tie_break` 更名为
  `test_auto_acquire_keeps_move_orders_and_tie_break` 并更新口径。
- **客户端**：`S` = `Stop`；`Ctrl+A` = 全选己方带武器单位；双击己方单位/非生产建筑 =
  选中屏幕内同类（双击生产建筑仍设主生产建筑）。**右键保持不变**（左键选中/下令，
  右键取消）——用户明确要求。测试里加了 `now_secs()` 时间源（`#[cfg(test)]` 返回 0，
  避免 macroquad 未初始化时 `get_time()` panic）。

**验证**：
- `cargo test --workspace 2>&1 | grep -E "^test result|FAILED|error\["` 全绿。
- `cargo build --release --workspace` 成功（宿主/Bot 握手 engine_version 一致）。
- `scripts/run_multi_matches.py --seeds 1..10 --level0 rookie --level1 weak`（修正前）：
  弱版 **10/10** 胜，全部约 8234–8351 tick 击溃（无超时/卡死）。修正后 8/8，见 §17。
- 独立代码审查（fresh-context subagent）：0 Critical / 1 Important（`apply_sell`
  清移动中还击单位的 `move_target`，已修并补测）/ 5 Minor（见会话记录，未修）。

**已知取舍**：
- 未做方案 C（AI 收入/伤害/生产倍率让分）、未做集结点（`SetRally` 仍为空操作）。
- 新手不重建/不维修（与所有档一致）；仍正常造 2 台矿车与坦克，靠晚出兵/添油/
  不扩建/不补电变弱，而不是靠“不出矿车”。
- 移动中还击是全局规则（AI 也受益），但 AI 主要用显式 `Attack`，实际主要帮到真人。
- 20 seed 抽样未跑；10 seed 已足以确认新手明显弱于弱版（可选继续抽样）。

---

## 15. 2026-12-14 启动器表单优化

- **种子行从界面移除**：`run()` 仍每次启动 `random_seed()`，传给宿主、随机地图生成与
  日志路径；实际 seed 仍保留在 `out/matches/<时间>-seed<种子>.ndjson` 与
  `data/maps/gen_<时间>-seed<种子>.toml` 文件名里。菜单里随机地图标签改为
  「每次随机生成」，日志占位改 `<随机>`。
- **布局抽成 `menu_layout()` / `FORM_ROWS = 5`**（`crates/client/src/menu.rs`）：
  5 行表单（地图 / 模式 / 对手 / 我的席位 / 初始速度）→ 端口 → 日志 → 默认规则/错误行
  → 开始/退出按钮；面板高 508。修复默认规则行与日志行重叠（旧：状态 y=py+400 与
  日志基线 y=504 重叠）。
- 单测 `test_menu_layout_has_no_log_status_overlap` 锁住日志/状态/按钮/面板不重叠。
- 验证：`cargo test -p client` 73 passed；`cargo build --release -p client` 通过。

---

## 16. 2026-12-14 基准生产速度再翻倍（2× → 4×）

- `PRODUCTION_RATE_PERMILLE`（`crates/engine/src/economy/production.rs`）**2000 → 4000**：
  基础建造耗时从 2× 加速变为 4×（再减半）。20 Hz 下参考耗时：步兵（200）50 tick =
  2.5s、载具（700）175 tick = 8.75s、矿车（1400）350 tick = 17.5s、电厂（600）150 tick =
  7.5s、精炼/车厂（2000）500 tick = 25s。仍与电力倍率、多生产建筑倍率相乘。
- engine 版本 **0.25.0 → 0.26.0**；protocol / 世界哈希域 / `LOG_FORMAT` /
  `ruleset_hash` / `MAPGEN_VERSION` 均未变。
- 官方 AI 的 `ready_est` 兜底估算同步到 4×（充足档 `cost/4` tick、低电地板 `cost` tick；
  正常仍以 `pending_placement` 一出现就放置为准）。
- 测试：同步更新引擎单测/集成测试里依赖 2× 的精确进度、tick 数与渐进扣款断言
  （4× 下每 tick 进度 +4000‰、每 tick 扣款 = 4 资金当量；低电地板 250‰×4 =
  1000‰/tick）。`cargo test --workspace` 全绿，`cargo build --release --workspace` 成功。
- 注意：生产速度属于模拟规则，旧 engine 宿主/Bot 会被 `engine_version` 握手拒连；
  同 seed 旧回放也会因规则变化与新版不同。

---

## 17. 2026-12-15 新手档恢复正常经济（修复「发展停滞」）

**现象**：用户实战（`out/matches/1797264180-seed720055.ndjson`）发现 rookie AI 造完电厂/
精炼/兵营/车厂后只出步兵，不再造矿车和坦克，经济完全停滞。

**根因**（用 match.ndjson 复核：player 0 只 `Train` 步兵 14 次、矿车 0 次）：
- 旧设计 `Rookie.miner_target = 1` + `infantry_only = true`。
- 「只出步兵」绕过了弱版靠「奇数队容→想出载具→无车厂则等待」形成的资金节流；
  车厂建成前它会持续买步兵，把资金花到 < 矿车价 + 缓冲（1600）。
- 车厂建成后也永远凑不出第一台矿车；没有矿车 → 没有收入 → 一直卡死。

**修复**：
- `Rookie.miner_target` 1 → **2**（与弱版相同）；删除 `infantry_only`，恢复
  步兵/载具交替（会正常出坦克）。
- 保留真正降低难度的部分：两座电厂、首波 4 分钟延迟、每 45 秒最多 2 个添油、
  不扩建、低电不补电厂。

**验证**：
- 官方 bot 新单测 `rookie_builds_miners_and_trains_both_infantry_and_vehicles`：
  无车厂/无矿车时不继续买步兵；2 台矿车后奇数队容出载具、偶数出步兵。
- 实战 1 seed 解析 match.ndjson：player 0 `Train` 矿车 2、步兵 6、载具 6。
- `run_multi_matches.py` rookie vs weak 8 seeds：弱版 8/8 胜（仍明显更弱）。

---

## 18. 2026-12-15 建筑建造范围（Build Radius）

**需求**：不能在全图任意位置放建筑，必须靠近已有建筑；允许链式外扩。

**规则**：
- 新建筑足迹与**己方任意已有建筑**足迹的**边到边 Chebyshev 距离** ≤ **8 格**。
- 敌建筑不计入；MCV 部署不受限（首个建造厂由部署产生）。
- 超范围 `Place` → `PlaceError::TooFarFromBase { at, radius }`，保留
  `pending_placement` 可重试；客户端预览同口径显示红框。

**实现**：
- `crates/engine/src/map.rs`：`pub const BUILD_RADIUS = 8`、
  `rects_within_radius(...)`、`in_build_radius(world, rules, player, item, at)`；
  `can_place` 保持只查边界/地形/占地（部署复用）。
- `crates/engine/src/economy/production.rs::apply_place`：`can_place` 通过后追加
  `in_build_radius` 权威校验。
- `crates/client/src/input.rs::placement_ok` 增加 `owner` 参数，与引擎同一
  `rects_within_radius` / `BUILD_RADIUS` 口径；`render.rs` / `main.rs` 调用同步。
- engine **0.28.0**；protocol / 哈希域 / `LOG_FORMAT` / `ruleset_hash` /
  `MAPGEN_VERSION` 不变。

**测试**：
- engine `test_place_building_requires_own_building_within_radius`：远放置拒绝 +
  保留 pending、近处成功、链式扩建、敌建筑不扩范围。
- client `test_placement_preview_requires_nearby_own_building`：绿框/红框/敌建筑。
- `cargo test --workspace` 全绿；`cargo build --release --workspace` 成功；
  2 局 AI 冒烟正常终局（placed 建筑未被半径误杀）。

**设计文档**：`docs/superpowers/specs/2026-12-15-build-radius-design.md`。
**调参**：8 格是单点常量（`map.rs`），约基地贴脸一圈；想够到更远的矿/位置需要
先造前哨建筑再继续铺。若要更紧/更松只改这个常量并升 engine 版本（本次 16→8 已
升到 engine **0.28.0**）。

---

## 19. 2026-12-15 200 局多场景压测 + 修复

测试矩阵（最终版 200 局，`run_multi_matches.py`，20× 实时节拍）：1v1 ×35、1v2 ×30、1v3 ×30、1v4 ×35、5 席 FFA ×35、5 席全 Bot 混合难度 FFA ×35。

**修复**：
- **3/4 席支持**：`mapgen` 支持 `players ∈ {2,3,4,5}`（`MAPGEN_VERSION` 2→3）；新增 `data/maps/arena_128_3p.toml`、`arena_128_4p.toml`；`run_multi_matches.py` 支持 `--players 2..5` / `--mode 1v1|1v2|1v3|1v4|ffa` / `--teams` / `--levels`。
- **竞技场地图公平性**：3/5 席中心+镜像对 spawn 点严格点对称（上下对故意偏中轴 4 格，避免偶数宽地图上 2×2 MCV 自镜像后 3×2 建造厂无法镜像）；16×16 净区保证偶/奇 footprint 镜像仍可放；矿心统一偏移 16 格且镜像对按点对称取心（修掉贴边钳位导致某席矿更近）。
- **部署居中**：MCV(2×2) 部署 3×2 建造厂时宽度差 1 格，选让建造厂中心最接近 MCV 中心的一侧，平局朝地图中心偏半格（`deploy.rs::deploy_anchor`）；首选不可放回退旧锚点。修复 1v1 地图两侧建造厂/建筑布局不对称。
- **精炼厂卸货入口格**：`economy/mining.rs::entry_cell` 取占地矩形内最靠近地图中心的格，替代直接用左上角锚点（3×2 精炼厂锚点不对称会让一侧矿车少走 1–3 格 → 经济雪球）。
- **AI 摆位对称化**：`bots/official` 放置候选改为以建造厂中心为原点按建筑中心偏移生成，按地图中心距离 + 归一化偏移决胜；镜像地图两侧选互为镜像的格。
- **战斗追击槽位**：`combat.rs::attack_slot` 改为离自己最近的外围槽位，用目标方向投影/叉积做无方向偏置 tie-break（不再 `id % len` 抽槽）。
- **版本**：engine 0.29.0、MAPGEN_VERSION 3；`cargo test --workspace` 全绿。

**仍存在（已记录，未完全解决）**：
- **1v1 镜像局仍有座位偏差**：剩余来源在寻路 A* 的固定邻居序/弹出序与实体 id 决胜等确定性 tie-break 的方向偏置（不在部署/摆位/矿点）；本次压测弱版镜像仍偏 seat1。`duel_64` 互换座位 40 局结论见 §0.4，彻底公平需要重做寻路/战斗 tie-break 的旋转对称性（破坏性确定性变更，须同步改大量测试与版本）。
- **5 席 FFA 胜率仍偏座位**：地图两侧已镜像，但 AI 主对手按 slot 轮转固定成顺时针攻击环，且 A* tie-break 有方向性；测试中胜者集中在 1–2 个席位。属于 AI 策略/寻路对称性遗留问题。
- 1v2/1v3/1v4 中 seat0 全部落败符合人数劣势预期（未发现卡死/异常终局/越界/负资金/矿量回升）。

## 16. 2026-12-15 欠款入队 + 同类别队列上限 100（engine 0.30.0）

**设计**：`docs/superpowers/specs/2026-12-15-prepaid-enqueue-design.md`（已批准）。

- `apply_enqueue` **不再校验资金**（删除 `CmdError::InsufficientFunds`）：`Build`/`Train` 可 0 元入队；
  `tick_production` 仍按进度逐 tick 扣款，`资金 < 应付` 当 tick 停滞（不推进不扣款），钱到继续；
  取消/被毁按已付退款。建筑单槽不变；单位类别同类别队列上限 `MAX_QUEUE_PER_CATEGORY = 100`
  （第 101 条 `CmdError::QueueFull`）。
- 客户端 `ui::can_enqueue`：去掉「资金不足」置灰；同类别 ≥100 置灰「队列已满」。
- Bot：`PlanQueue.dispatch` 与指挥模式 `Executor._economy` 去掉「资金 ≥ 全价才下单」门槛。
- engine **0.30.0**（协议/哈希域/日志格式不变；ruleset_hash 不变）。官方 AI / python 示例仍自己攒钱下单，不受影响。


---

## 20. 2026-12-15 代码审查修复 P3：启动器 / 子进程 / Windows / 脚本 / CI

**范围**：Task L1–L12（未改引擎规则、protocol、bot_sdk，未升 engine 版本；客户端/脚本/CI 改动）。

- **Python 解释器探测**（`crates/client/src/platform.rs`）：`SHOWME_PYTHON` 覆盖 →
  Windows `py -3` → `python` → `python3`；只接受 `--version` 输出含 `Python 3` 的候选
  （Python 2 版本在 stderr 也看）；结果进程内缓存。客户端启动的所有 Python 子进程走
  `python_command()`，统一注入 `PYTHONUTF8=1` / `PYTHONIOENCODING=utf-8`。
  `SHOWME_PYTHON` 可指向某个 `python.exe`，检测日志可确认实际解释器。
- **可执行文件后缀**：客户端 `platform::exe_name` / `resolve_bin_in`，脚本 `scripts/_platform.py`
  `exe("tcp_host")` / `exe("official")`；Windows 补 `.exe`。
- **启动器后台化 + 生命周期**（`crates/client/src/launcher.rs`）：
  - `spawn_launch` 在后台线程跑 `prepare_game`，逐阶段发 `LaunchMsg::Stage`，启动画面显示阶段
    与「取消」按钮；`wait_until` 可取消等待（连接重试 / meta / 首帧）。
  - `ChildGuard` 在 Drop 时 kill + wait；`prepare_game` 任何 `?` 失败路径都由 Drop 回收。
    Windows 用 `windows-sys` Job Object（`KILL_ON_JOB_CLOSE`）回收整棵子进程树（含 `py -3`
    拉起的 `python.exe`）；panic hook 兜底杀登记 PID。设置面板确认退出/关窗口都会归还子进程。
  - 连接改用 `bot_sdk::connection::connect_with_timeout(..., 300ms)`。
- **端口自动分配（客户端/脚本侧回退）**：菜单端口行显示自动（`Launch.port = 0`），
  `launcher` 在开局前一刻 `pick_port`；宿主早退时自动换端口最多重试 3 次。
  `tcp_host` 的 `LISTENING` 行与 `--listen 127.0.0.1:0` 主动回报因文件归属未改
  （客户端已备好 `parse_listening_line`，脚本 `_platform.parse_listening`，待宿主侧接入）。
  `run_multi_matches.py` 同样在宿主早退时换端口重试。
- **Windows 中文字体 / l10n**：`l10n::font_candidates(Os, windir)` 追加
  `%WINDIR%\Fonts\simhei.ttf`（排第一，避开 `.ttc` 支持不确定性）、`msyh.ttc`、`msyhbd.ttc`、
  `simsun.ttc`。所有用户可见文案统一走 `l10n::ui / fmt / fmt_lang`（全局当前语言由 main 设置；
  状态栏文案按当前语言生成，删除 `translate_status`）。`l10n.rs` 单测遍历表保证中英齐全。
- **LLM 档案/检测**：`Os::Windows` → `%APPDATA%\show-me-your-ai\llm_profiles.json`
  （APPDATA 为空退 `USERPROFILE\AppData\Roaming`）；`pretty_path_for` 显示 `%APPDATA%`；
  配置模态提示密钥明文风险（建议 `LLM_API_KEY`）；`save` 的 rename 遇 `PermissionDenied`
  等 100ms 重试一次并保留 `.tmp`、错误含目标路径。检测子进程 stderr 独立线程并发读（留最后 4KB），
  stdout 当前线程读，避免管道互锁；新增 `run_and_capture` 单测覆盖。
- **菜单开局闸门**：`start_gate(Option<BlockReason>) -> GateAction` 纯函数；`Checking` /
  `NeedCheck` 分支在 `continue` 前 `next_frame().await`，不再冻结窗口。
- **脚本**：`scripts/_platform.py` 提供 `exe / python_cmd / spawn / reap / parse_listening` 与
  自测（UTF-8/非法字节/reap/端口解析）。`run_llm_match.py` 全部 Popen 强制 UTF-8 解码 +
  注入 UTF-8 环境变量 + finally 清理全部进程（含宿主）；`run_multi_matches.py` 同样统一
  `_platform`，`--self-check` 检查二进制路径 + `parse_end_state` 精确终局解析（不做 "none"
  子串匹配）+ 单局异常隔离（`run_one_isolated` / `summary_lines`）+ rmtree 重试。
- **CI / 溢出检查**：根 `Cargo.toml` 加 `[profile.release] overflow-checks = true`；
  `.github/workflows/ci.yml` 恢复 `push`（main，忽略 `docs/**` 与 `**/*.md`）、
  `concurrency` cancel-in-progress、Python LLM/miner/脚本自测、Linux 新增 Windows job、
  release 回归 `regression_m0/m1/m2`。
- **未在 macOS 本机完成的手动项**：Windows 真机三种开局、关窗口无残留进程、中文无方块、
  双客户端并行开局、`overflow-checks` 全量 `cargo test --release --workspace` 需在 CI/Windows 复跑。
  `tcp_host` 零端口回报（L7 宿主侧）与 engine 0.31 批次联调待 P1/P2 合并后在 Windows 验证。


---

## P6 规则口径、兵种平衡与 FFA 地图（2026-12-16，engine 0.32.0 / MAPGEN_VERSION 4）

- **R1（Q6）**：`first.toml` 新增必填 `build_radius = 8`、`max_queue_per_category = 100`、
  `production_rate_permille = 4000`；`Ruleset` 同名字段并计入 `ruleset_hash`（域 v9）。
  引擎建造半径/队列上限/生产速率改读规则表；客户端 `input/ui` 的规则复用留给 P4。
  官方 AI `BotRules` 从 engine `Ruleset` 注入（main.rs 转换），LLM `commander.load_rules`
  返回带全局字段的 `Rules`（`rules["build_radius"]`），`hybrid` 读半径并过滤矿格。
- **R2（Q7）**：R2a `can_place` 矿格禁建（`PlaceError::OnOre`，MCV 部署同口径）；
  初始 MCV 部署位/mapgen 图均有测试锁住不压矿。R2b 精炼厂除入口格外挡路已实现并按
  D 层弱 vs 弱 20 seed 对比保留：平均矿车周期（按 summary 积分）109.8→114.3（≤1.1×）、
  每分钟收入 7207.7→7713.1（≥0.9×）、连续 ≥200 tick 静止采样 0 新增（汇总计数基线 810 /
  修改后 292，属采样口径含采矿停顿，非严格 phase 统计；原始输出 `out/analysis/baseline_v1/` 与
  `out/analysis/post_p6/`）。
- **R3（Q8 方案 A）**：载具 `hp 300→550`；官方 AI 出兵配比按 `hp×damage/cooldown/cost²`
  推导（向上取整偏步兵），`hybrid.threat_score` 同步同一公式。D 层弱 vs 弱 20 seed：
  终局 tick 基线均值 6004 → 6131（≥0.7×，节奏未缩短）；载具军费占比 54.2%（30–60% 内）；
  大师 vs 弱胜率 20/20（=基线 20/20）；1v1 镜像座位胜差 seat1 20 / seat0 0（与基线一致，未恶化）；
  无超时局。
- **R4（Q9）**：`Layout::Ring` + `data/maps/ring_128_{3,4,5}p.toml`（净区 16×16、等量矿田、
  开阔平地）；旧布局输出哈希与升级前一致（`test_center_layout_unchanged`）；
  `--mode ffa` 与菜单默认 ring，`1vN` 仍 arena。官方 AI 主对手最近建造厂（5% 容差视为
  等距 + 旋转对称 tie-break）、300 tick 内被攻击反击切换。D 层 FFA 全大师 20/10 seed
  （`out/analysis/post_p6/`）：4 席 10 seed 胜场 {seat2:7, seat3:2, seat1:1}（max 7 ≤ 均值×2 通过）；
  3 席 10 seed {seat0:6, seat1:2, seat2:2}（max 6 ≤ 6.67 通过）；**5 席 20 seed
  {seat4:9, seat3:7, seat2:3, seat1:1, seat0:0}，max 9 > 均值 4×2 = 8，差 1 未达标**。
  残余：正方格上无法构造 5 重旋转对称，整数化五边形仍有约 1–2 格/路径代价的各向异性，
  首个 1–2 席位仍占优；已无超时局，需后续决定是否接受或为 5 席另设补偿/非规则布局。
- **版本**：engine 0.32.0、`MAPGEN_VERSION` 4、`RULESET_DOMAIN` v9、`Cargo.lock` 已更新；
  protocol 与 LOG_FORMAT 不变。`out/analysis/baseline_v1_*` 与 `out/analysis/post_p6_*` 为原始日志。

---

## P5 官方 AI、LLM Bot 与 Python 示例（2026-12-16）

- **A1**：官方 AI 资金门槛统一走 `free_funds`（余额 − 各生产队列条目未支付部分
  `cost × (1 − progress/total)`）；Build、矿车、出兵三处门槛已切换。
- **A2**：删除生产完成 tick 估算（`ready_est`/`EST_MARGIN`），只在 `pending_placement`
  出现后放置；`BuildStage` 内置阶段游标（阶段重置归零）；候选格预过滤矿格、与现有实体
  重叠、越界、地图 walk/build 不可建格与己方建造半径。`main.rs` 通过 `with_map_layers`
  注入地图两层。
- **A3**：放置失败 40 次后扩大候选环重试（最多 3 圈），仍失败发一次
  `CancelProduction{Building}` 并重置阶段，不再重复 `Build`。
- **A4**：出兵首选兵种不可造（建筑被毁/队列忙）时改选另一种；保留 R3 性价比配比公式与
  「两队列各允许一单」口径。
- **A5**：多席位推线阈值按敌人数缩放（敌人数 ≥2 时 `base−1`、下限 2，盟友不计入），
  1v1 阈值不变；保留难度梯度。
- **A6（Q5 对比后未保留，已整体回退）**：实现并单测了集结点/整队推进/质心选目标/
  基地回防，并跑了 20 seed × 换座对比（`--speed 20`，6 并发，`out/analysis/a6_*`）：
  - 基线（A6 前）：弱 vs 弱 seat0:seat1 = 0:20（差 20，4 超时，均 tick 9483）；
    大师 vs 弱 40/40（mw 20:0 均 4482；wm 0:20 均 23051、19 超时）；新手 vs 弱弱胜 40/40。
  - A6 全量：弱 vs 弱 seat0:seat1 = 20:0（差 20，0 超时，均 5551）；
    大师 vs 弱 32/40（mw 19:1；wm 弱 7:13），**大师胜率 80% < 基线 100%，不通过**。
  - 按 Q5 先回退第 3 点矿车规则：大师 33/40（mw 20:0，wm 弱 7:13），仍不通过；
    再回退回防：大师 34/40（mw 20:0，wm 弱 6:14），仍不通过；
    仅保留回防（旧推进逻辑）：大师 40/40，但 wm 超时 20 > 基线 19，仍不通过。
  - 结论：整队集结/推进把弱 AI 提升到可与大师拼一次性会战，压低了大师胜率；按 Q5
    验收红线整体回退 A6（推进恢复原「队容变化即重发 Attack」逻辑，无集结/无回防）。
    A6 附录 7 个单测随功能回退移除（跳过原因即本行）；最终代码行为回到基线。
- **A7**：`BotRules` 注入数值覆盖建造序成本（`build_order` 不再携带 cost）、扩建/应急
  造价与耗电（不再硬编码 30/60/600/2000/500）；`main.rs` 的
  `bot_rules_default_matches_first_toml` + `bot_uses_injected_costs` 锁住默认值与注入。
- **A12**：`commander.build_ticks/item_table_lines` 读取规则表
  `production_rate_permille`（`protocol.PRODUCTION_RATE_PERMILLE` 仅作缺省回退），
  selftest 增加 4000 与 1000 速率断言；A8–A15 其余 Python 改动沿用上一 agent 实现。
- **A16**：官方 Bot 主循环改用 `flush_commands` → `bot_sdk::Connection::send_batch`
  （同帧指令一次写出，单测 mock 计数 3→1）；TCP_NODELAY 由 `bot_sdk::connect` 已有实现，
  Python 侧 `send_commands` 已由上一 agent 完成。
- **其他**：`crates/engine/src/map.rs::within_build_radius` 的迭代器参数缺 `mut` 导致
  当前工作树无法编译，已做一行 `mut occupants` 修复（无行为变化）；P4 并行改动的 client
  测试不在此范围。
- **验证**：`cargo test --workspace` 全绿（39 official lib + 2 main + 2 integration）；
  `python3 bots/llm_commander/main.py --selftest`、`python3 bots/examples/python_miner/main.py --selftest`
  通过；最终弱 vs 弱/大师 vs 弱使用基线原始输出 `out/analysis/a6_base/`，
  新手 vs 弱最终结果 `out/analysis/p5_final/`（weak 40/40，均 tick 3483/3434，0 超时）。
  pending 永久残留由 A3 单测与 E5 引擎槽位校验覆盖；summary 日志不含 pending 字段，未从对局日志直接统计。

---

## P1/P2/P4/P7 与最终整合（2026-12-16 代码审查修复批次）

**版本**：engine **0.33.0**、protocol **0.12.0**、世界哈希域 **v15**、`MAPGEN_VERSION` **4**、
`RULESET_DOMAIN` **v9**、`LOG_FORMAT` 3；`Cargo.lock` 已更新。

### P1 引擎核心（E1–E11）
- E1 `Entity.order` 只存 `OrderSummary`（指令选择集去重，上限=本席位实体数）；
  E2/E3 矿车 `Mine` 应用期不再寻路、卡死自愈（`stuck_ticks` 入哈希）、无武器忽略 Attack；
  E4 多生产建筑被毁保留队列；E5（Q2）待放置占用建筑槽、可 `CancelProduction{Building}` 全额退款；
  E6 部署清理移动/攻击字段并记录 `orig`；E7 多席位寻路预算按 `tick % pending` 轮转；
  E8 败因集合入哈希；E9 实体移除统一 `lifecycle::remove_entity`；E10 哈希域 v15 + 静态地形层摘要；
  E11 drain 空操作与 submit 共享 `NO_OP_RECORD_CAP`。

### P2 宿主网络（H1–H9）
- 每席位独立指令通道（阻塞背压，单 Bot 刷屏不影响他人）+ 读端断开 `closed` 兜底集合；
  握手总截止时间、收尾 3s 排空截止、发送线程可限时 join；
  H5 仅真人席位 SetSpeed 生效；H6 观察队列满淘汰最旧帧；H7 realtime 真人 10ms 宽限窗口；
  H8 `--ticks` 预分配封顶；H9 `bot_sdk` connect 超时、握手超时、NODELAY、整行 `write_all` + `send_batch`。
- **整合补充（human-slot）**：宿主新增 `--human-slot <n>`（`run_tcp_host_with_human_slots`），
  客户端启动器在真人模式下传入 `mode.human_slot()`；local-LLM 旁观模式不传。这样 TCP 对局里
  真人席位的 SetSpeed 权限与 10ms 宽限窗口才真正生效；未传时所有参赛席位按 Bot 处理（兼容脚本/压测）。
- 遗留：`--listen 127.0.0.1:0` 主动回报 `LISTENING` 行宿主侧未实现；客户端/脚本已有
  “开局前选端口 + 早退换端口重试”回退。

### P4 客户端玩法（C1–C10）
- C1 `HudLayout`/`hud_hit` 统一吞掉 HUD 点击（删除旧 `minimap_rect`）；C2 选择集/编队剔除死亡、
  框选优先单位、拾取用显示坐标；C3 客户端 TCP 读写分线程 + `bot_sdk::ConnReader/ConnWriter`；
  C4 基地遭攻击只在己方建筑掉血时播报（节流 5s）；C5 失焦/停滞停止边缘滚屏、物理数字键编队；
  C6 AI 面板全局行号锚点；C7 客户端放置/入队复用 engine `placement_check` 与
  `rules.max_queue_per_category`（E5 pending 占槽置灰）；C8 席位常量 `SPECTATOR_SLOT=8`；
  C9 精灵目录按运行目录解析、逐条目降级；C10 拆分 `main.rs`（`run()` 17 行，新建
  `hud_input.rs`/`obs_cache.rs`，`UiState` 拆出 `SettingsState`）。
- 遗留：真机手动验收（C3 0.25×/终局 F10、C5 Windows 失焦与 Ctrl+数字、C9 改名 exe、试玩清单）待用户。

### P7 性能（PF0–PF12，哈希等价）
- **PF0 金标准**：新增 `crates/engine/tests/regression/golden_hash.rs`（5 场景逐 tick 哈希摘要，
  release ~5s，连续 3 次一致；临时伤害 +1 灵敏度验证会失败并点名场景）与
  `regression/perf_bench.rs`（`--ignored` release）。
- **引擎性能**（release macOS arm64；优化前 → 优化后 3 次中位数）：
  | 场景 | 指标 | 前 | 后 |
  |---|---|---|---|
  | synthetic_250_units_5_seats | step p50/p95/max ms | 0.209/10.245/24.579 | 0.178/10.106/23.853 |
  | arena_128_5p FFA | step p95 ms | 0.849 | 0.433 |
  | field_96 1v1 | step p95 ms | 3.996 | 3.792 |
  | duel_64 weak vs weak | step p95 ms | 0.301 | 0.286 |
  - PF1+PF2 追击槽位索引 + 8×8 索敌分桶（保留 naive 对拍）；PF3 `can_place_ignoring` 去部署世界克隆；
    PF4 矿车阻挡集每 tick 一次 + 不可达时一次 BFS（首个候选 A* 快路径，结果对拍等价）；
    PF5 协议 0.12.0：`Observation.ore_tick`，ore 每 20 tick 全量一次（Q10 默认，不做增量），
    5 席局观察平均字节数 5091.9 → 932.8（-81.7%）；PF6 `keep_applied_log`/`CommandLog::create`
    不双份保留（24k tick 峰值 RSS 8.98 → 1.75 MB）；PF7 日志 20 tick flush + Condvar 发送唤醒 +
    删除 admit 重复计数（flush 调用约 -95%）。
- **客户端性能**（`client --demo --bench`，1280×720，3 次中位数 CPU 帧耗时）：
  | 地图 | 前 avg/p95 ms | 后 avg/p95 ms |
  |---|---|---|
  | duel_64 | 6.4/6.5 | 0.306/0.360 |
  | field_96 | 7.9/8.05 | 0.422/0.787 |
  | ring_128_5p | 7.7/7.9 | 0.601/0.847 |
  - PF8 地形 16×16 分块 Mesh 缓存（实现为屏幕空间分块 + 相机整数像素平移顶点，缩放/窗口变化
    重建可见块；因 GPU 浮点/像素化抖动等价性要求偏离计划的纯世界坐标矩阵方案）；PF9 雷达纹理
    （Nearest，区域像素差 0）；PF10 观察差分只在新帧 + 威胁分桶 + 无每帧分配；PF11 AI 面板入队折行 +
    只拷可见窗口；PF12 程序化回退几何按 `(模型, yaw8, 阵营)` 缓存。客户端 PF5 矿量缓存已接入。
  - 等价性：无精灵 6 张截图 `getbbox() is None`；有精灵 5 张一致，`shot_drag` 仅 3 px 为 OS
    光标位置波动（重复运行可复现，与渲染改动无关）。

### 最终验证
- `cargo test --workspace`：全部 test result ok，0 failed（含 golden_hash）。
- `cargo test --release -p engine --test regression_golden_hash`：通过。
- `cargo clippy --workspace --all-targets`：无编译错误（剩余为仓库既有风格告警）。
- `cargo build --release --workspace`：通过。
- `python3 scripts/run_multi_matches.py --seeds 1 2 --jobs 2 --speed 20`：2 局均正常终局。
- Python：`bots/llm_commander/main.py --selftest`、`bots/examples/python_miner/main.py --selftest`、
  `scripts/run_multi_matches.py --self-check` 全部 OK。
- 已知遗留：R4 5 席 FFA 胜场 max=9 > 8 差 1；A6 已按 Q5 回退；Windows 真机手动项待验。

### 2026-12-16 启动失败「等待超时」热修
- 根因：`launcher.rs` 连接重试循环用 `wait_until(|| false, 150ms, cancel)` 当 sleep，
  但 `wait_until` 在超时返回 `Err(WaitErr::Timeout)`，调用方把它当致命错误直接报
  `err_wait_timeout`，宿主刚打印元数据就被放弃（日志只剩头部）。
- 修复：新增 `connect_retry_wait`（Timeout = 正常等待结束，仅 Cancelled 返回错误）并替换该处；
  回归单测 `test_connect_retry_wait_timeout_is_not_fatal`。`cargo test -p client` 155 passed；
  release 客户端已重建。

---

## 21. 2026-12-16 防御建筑（机枪碉堡 / 反坦克炮塔）+ 威胁触发守家 AI

**设计/计划**：`docs/superpowers/specs/2026-12-16-defensive-buildings-design.md`、
`docs/superpowers/plans/2026-12-16-defensive-buildings.md`。
**状态**：实现完成（分支 `defensive-buildings`，按项目规则**未 commit**）。

**规则数据（`data/factions/first.toml`）**：engine **0.34.0**（protocol / `LOG_FORMAT` /
世界哈希域 / `MAPGEN_VERSION` 不变；ruleset hash 变化）。
- id 10 `bunker` 机枪碉堡：1×1，HP 650，造价 500，**耗电 0（用户指定不耗电）**，武器 14/5/10。
- id 11 `anti_tank_turret` 反坦克炮塔：1×1，HP 750，造价 900，**耗电 -40**，武器 60/6/40。
- 分类口径（`engine::ruleset::ItemDef`）：`is_defense()` = Building 且有 weapon；
  `is_anti_tank_turret()` = 防御建筑且 weapon.cooldown_ticks > 20，否则为机枪碉堡。
- 引擎战斗本来支持带武器建筑自动索敌、原地开火、不追击（新增 `unit_combat` 回归测试锁住）。

**客户端**：
- 右侧栏改 4 页签：建造 / 防御 / 步兵 / 载具（`ui::sidebar_tab`、`tab_rects_for` 返回 4 矩形；
  `progress_for` 按队列条目归属页签显示建筑进度）；`l10n` 新增 `infantry_tab`/`vehicle_tab`
  与两防御建筑名；`render::sprite_key` 映射 `bunker` / `anti_tank_turret`，缺精灵时回退通用建筑盒。
- 精灵：`tools/art/blender_models.py` 新增 `bunker()` / `anti_tank_turret()` 与 ITEMS 条目；
  `make_sprites.py` ORDER 追加两 key；已烘焙 `assets/sprites/{bunker,anti_tank_turret}/f0..f7.png`
  并重新生成 `sprites_meta.rs`（全 8 阵营）。

**官方 Bot（AI 守家）**：
- 纯函数 `defense_threat(obs, rules, player)`：敌方带武器**单位**（无武器/建筑/友军不计）进入
  己方任意建筑边到边切比雪夫 ≤ `DEFENSE_THREAT_RADIUS = 10` 格 → 按步兵/载具计数并给出相对
  建造厂的方向；`DEFENSE_HOLD = 200` tick 迟滞（看到敌人或最近 200 tick 建筑掉血即延续）。
- `pick_defense_item`：载具 > 步兵 → 反坦克炮塔，否则机枪碉堡；首选已建则补另一种；
  上限 `AiLevel::defense_cap`：新手/弱 1 座，中/大师 2 座（每种各 1）。
- `tick_build` 中独立防御阶段（与低电应急同级）：仅建筑槽空闲、威胁保持期内、距上次发起
  ≥ `DEFENSE_COOLDOWN = 300` tick、且 `available_funds ≥ 造价` 时发起；**不推进正常建造游标**；
  建造槽忙时让位；防御建造绕过「保底矿车」预留（免被扣住不出手）。放置候选在合法格内按
  「靠近建造厂 + 偏向来袭方向」排序（`candidate_at` 防御分支）。
- `BotRules::first_faction_default` 同步两条目（`main.rs` 转换自动覆盖，默认表一致性测试通过）。

**测试/验证**：
- `cargo test --workspace` 全绿；`cargo build --release --workspace` 通过。
- `golden_hash` 4 个 Bot 场景期望摘要已更新（本批次 AI 会造防御建筑 → 世界演进有意变化；
  synthetic 场景未变）。
- `scripts/run_multi_matches.py --seeds 1 --speed 20`：正常终局（4757 tick，seat1 胜）；
  对局日志（`out/analysis/batch_1/match.ndjson`）可见 seat 发起 2 次 bunker Build 并放置。
- 客户端 `--demo --shot-dir out/shots/def` 冒烟通过，截图确认 4 页签显示正常。

**最终审查修复（TDD）**：
- 防御建造阶段收敛：威胁过期（按需发 `CancelProduction` 退款）、建造厂丢失/在建、阶段超时
  `DEFENSE_STAGE_TIMEOUT = 600` tick、放置耗尽（`BuildStage.failed`）都会清空 `defense_st`
  并进入冷却，不再无限重试卡住正常建造序；补 4 个回归测试。
- 仅「基地掉血」（无敌方单位可见）现在也会直接开启/延续威胁窗口并触发守家防御；
  `refresh_defense_threat` 去掉对旧威胁窗口的依赖；补 `threat_damage_alone_triggers_defense`。
- 规格口径对齐：载具数 > 步兵数 → 反坦克炮塔，平手先机枪碉堡（计划与实现一致，已改设计文档措辞）。
- 受影响 4 个 Bot golden hash 摘要再次更新；全量测试通过。

**守家触发前置（避免前期卡资金，用户明确诉求）**：
- 防御建造仅在 **核心建造序完成（`stage == build_order.len()`）且至少已有 1 台矿车**
  后触发；前期即使受威胁也先走正常发展与出矿车，避免 500 元防御费把矿车/电厂资金卡死
  （压测发现：无此门前，weak/medium 开局被袭会先造碉堡，funds 卡在 600 永久停摆 →
  24000 tick 超时平局）。
- 补回归测试 `threat_defense_waits_for_core_order_and_first_miner`；重录 golden hash后
  `run_multi_matches` 冒烟：weak vs weak seed1 4506 tick 正常击溃（双方均造过碉堡），
  medium vs weak 4804 tick 正常击溃。

**前置建筑（2026-12-16 追加，用户要求）**：
- 规则表条目新增可选字段 `requires`（前置建筑 ItemId，计入 `ruleset_hash`，域 v9→**v10**）；
  `bunker`/`anti_tank_turret` 设 `requires = 6`（兵营）。engine **0.35.0**（protocol 不变）。
- 引擎 `apply_enqueue`：无已完成前置建筑 → `CmdError::MissingPrerequisite { player, item, requires }`；
  加载期校验 `requires` 非自身且指向存在的条目。client `can_enqueue` 同口径，缺兵营置灰提示
  「缺少前置建筑（需要兵营）」；`BotRules::BotItem.requires` 注入，AI 防御触发额外要求兵营已完成。
- 测试：engine `test_defense_buildings_require_completed_barracks` + ruleset 断言；
  client 无兵营/兵营在建/兵营完成三态；AI `threat_defense_requires_completed_barracks`；
  全量 workspace 通过；golden hash 不变。

**防御建筑造型调整（2026-12-16）**：`blender_models.py` 压低机枪碉堡（矮胖掩体，顶高约 0.47 格），
加高反坦克炮塔（八角炮座+高置炮塔，顶高约 0.76 格）；重烘 8 阵营并更新 `sprites_meta.rs`：
bunker `67×50`（origin 34,38）、anti_tank_turret `54×62`（origin 27,52）。client 测试通过。

**四栏独立队列（2026-12-16 用户要求）**：
- 新增 `ItemCategory::Defense` / 协议 `ProductionCategory::Defense`（线格式 `"defense"`），
  `first.toml` 的 `bunker`/`anti_tank_turret` 改为 `category = "defense"`，形成独立「防御」栏队列：
  核心建筑（Building）与防御建筑（Defense）各自单槽、并行推进、待放置互不占用；步兵/载具照旧独立。
- 引擎：`ItemDef::is_structure()` = Building|Defense（维修/出售、占建筑格/建造半径、击溃/超时建筑判定、
  pending 完成语义共用）；`apply_enqueue` 防御队列要求已完成建造厂（produces=Building）并受 `requires`
  前置限制；pending 占槽/取消按类别过滤；`complete_entry` 结构建筑进 `pending_placement`；
  世界哈希域 **v16**（`put_item_category` 新增 3）、`RULESET_DOMAIN` **v11**、engine **0.36.0**、
  protocol **0.13.0**（均不兼容旧运行）。
- 客户端：`sidebar_tab` 直接按类别 0..3；`can_enqueue` 核心/防御各自单槽并检查对应 pending；
  维修/出售面板、图标/精灵/选中判定用 `is_structure()`；右键取消按条目类别；守卫/建筑类逻辑同步。
- 官方 AI：`BotRules` 防御条目类别 `Defense`；`building_busy` 只看核心栏、`defense_busy` 只看防御栏；
  防御阶段不再 `return` 阻塞其它阶段；`advance_stage` 的扣款/取消类别按条目规则表类别；
  建造范围锚点含防御建筑；放置/生产中确认独立。LLM 指挥 hybrid 的 building 类判定包含 `defense`。
- 测试：引擎 `test_defense_and_building_queues_are_independent`（双队列并行/各自单槽/双 pending/按栏取消退款）、
  client can_enqueue 双向不阻塞、AI/协议用例；`cargo test --workspace` 全绿；golden hash 全部重录；
  Python 三个自检 + `run_multi_matches.py --self-check` OK；medium vs weak seed1 4801 tick 正常击溃（双方造碉堡）。

**开火画面特效 + 炮塔实时瞄准（2026-12-16）**：
- 协议 `EntityView` 新增观察期派生字段 `attack_target: Option<EntityId>`、
  `attack_cooldown: u64`（不入世界哈希；protocol **0.14.0**、engine **0.37.0**，world hash/规则哈希不变）。
- 客户端 `obs_cache`：
  - 炮塔朝向优先由当前 `attack_target` 与射手相对位移实时计算（目标移动即转），无目标沿用 `turret`/上次朝向；
  - 以「攻击冷却重置（本帧 cooldown > 上一帧）」识别开火事件，生成 `ShotFx`（寿命 3 tick ≈150ms）：
    记录射手/目标中心格坐标、轻重武器、tick；目标同 tick 被击毁时沿用上一帧目标位置，缺失时沿炮塔朝向延伸。
- 渲染 `render.rs::draw_shots`：所有带武器单位/防御建筑开火都画 **枪口焰（橙黄光斑+白热核+四向火星）**、
  **曳光弹（暖色光晕+亮芯+推进亮头）**、**命中火花（光斑+放射线；重武器更大/8 向，轻武器 5 向）**；
  在实体之后、HUD 之前绘制。重武器判定 `damage >= 30`（坦克/反坦克炮塔）。
- 测试：engine 观察面下发 attack_target/attack_cooldown（开火当 tick 重置满冷却、下一 tick 递减）；
  client `test_shot_fx_and_turret_aim_follow_attack_target`（开火事件去重/淡出、目标移动炮塔转向）；
  protocol serde 新字段契约；`cargo test --workspace` 全绿。

**炮塔朝向规则补充（2026-12-16）**：无攻击目标时，移动中的单位炮塔跟随移动方向（`Facings::observe_motion`
返回本帧是否移动）；移动中有攻击目标时优先朝攻击目标；静止且未攻击保持上一次朝向。新增
`obs_cache::test_turret_follows_movement_and_attack_overrides`；client 159 tests 通过，release 已重建。

**受击反击追击（2026-12-16，engine 0.38.0）**：
- `combat.rs::tick_combat_with_teams`：射击记录携带攻击者 id；统一扣血后，若被击中的实体
  ① 有武器 ② `speed > 0`（有移动能力）③ 当前 `attack_target` 为 None ④ 攻击者仍是敌方且存活
  → 设置 `attack_target = 攻击者`、`auto_attack = false`（按有序攻击追击），清原 `move_target`；
  后续 `engage` 射程外会 `chase` 靠近，进入射程后 `hold` 站桩开火。
- 静止的建筑/速度 0 守备（机枪碉堡/反坦克炮塔等）不追；已有攻击目标的单位不被换目标；
  移动中被射程外敌人击中也会放弃原移动令转为反击（射程内还击仍按原「自动索敌不打断移动」逻辑）。
- 测试：`test_hit_mobile_unit_chases_out_of_range_attacker`（命中→锁定→靠近→反击开火）、
  `test_hit_immobile_turret_does_not_chase`、`test_hit_moving_unit_diverts_to_attacker`；
  golden hash 重录；`cargo test --workspace` 全绿。

**受击反击细则（2026-12-16，engine 0.39.0）**：
- 移动中的单位被射程外敌人击中**不放弃原移动指令**（有 `move_target` 不触发反击追击）；
  显式 `Stop`（OrderSummary::Stop）也不自动追出去；空闲无指令的机动武装单位才自动靠近反击。
- 玩家（真人或本地 AI 接管的真人席位，均走同一 PlayerCommand）指令优先级最高：
  显式 Attack 目标不被自动反击替换；后续玩家 Attack 指令覆盖先前自动反击目标（真实 Engine
  + `Session::human_player` 提交测试锁住）。移动/攻击指令存续期间自动索敌与反击不改其目标/移动。
- 测试：`test_hit_moving_unit_keeps_move_order`、`test_hit_stopped_unit_does_not_chase`、
  `test_hit_unit_with_explicit_attack_keeps_target`、`test_player_attack_order_overrides_auto_retaliation`；
  golden hash 更新；`cargo test --workspace` 全绿。

**50 轮跨级 AI 对战 QA（2026-12-16，engine 0.40.0）**：
- 设计：5 组跨级对抗 × 10 seed（每组正反座位各 5 局），产物 `out/analysis/qa50/` 与修复后复跑 `out/analysis/qa50_fix/`。
- 发现异常 1（已修）：`pick_defense_item` 原先在首选已建后会无脑补另一种防御，导致 medium/master
  在纯步兵威胁下也浪费 900 造/重建反坦克炮塔，弱档 seat0 反而 5:0 击败 medium seat1。
  改为**只造当前威胁里实际存在兵种对应的防御**（无载具威胁不造炮塔；无步兵威胁不造碉堡；
  两者都有才按占优优先补齐上限；仅掉血无构成信息时默认碉堡）。补单测
  `threat_defense_only_builds_matching_composition`；复跑 medium(seat1) vs weak(seat0) 转为 medium 5:0 胜。
- 发现异常 2（未改设计，待决策）：master 仍 5:0 负于 weak/medium 的 seat0；复跑 50 局显示
  seat0 在 weak/medium/master 跨级对局几乎全胜（rookie 仍稳定输）。实验去掉 master 第 4 台矿车
  目标后 master(seat1) 能胜 weak，但 master 行为与 medium 相同后仍负于 medium(seat0)——即
  seat0 寻路/战斗座位偏差（handoff §19）叠加 master 4 矿车/扩张投资在长局中拖累部队；
  属于难度设计 + 已知座位公平性债务，不在 QA 中擅自改平衡。
- 所有 50 局 status=ok 正常击溃，无超时/崩溃/负资金/越界/矿量回升。

---

## 22. 2026-12-16 官方 AI 休息节奏 + 新手档改全军出击（工作/休息窗口已由 §23 取代）

**设计/计划**：`docs/superpowers/specs/2026-12-16-ai-rest-rhythm-design.md`、
`docs/superpowers/plans/2026-12-16-ai-rest-rhythm.md`。
**状态**：实现完成（按项目规则**未 commit**；仅改 `bots/official`、新配置文件、金标准期望与文档；
engine 仍 **0.40.0** / protocol 仍 0.14.0 / 世界哈希/规则哈希均未变）。

**背景**：用户发现默认「新手」NPC 在家囤兵不出击。对局日志
`out/matches/1797412106-seed102242.ndjson` 确认：新手 tick 4800 才第一次 Attack 且只派 2 个，
当时已训练 51 步兵 + 9 坦克（4× 生产远快于每 45 秒 2 个的添油）。根因是 `tick_push_rookie`
的 4 分钟首波延迟 + 每波 2 个未派出单位；弱/中/大师攒够阈值即全军 Attack，不囤兵。

**改动**：
- 删除 `tick_push_rookie` / `first_push_tick` / `wave_size` / `wave_interval` / `sent_wave`；
  新手走通用 `tick_push`：达标（2 个）即**全部陆军**出击，队容变化自动补发含新单位的 Attack。
- 新增 `AiRhythm { work_ticks, rest_ticks }` 与 `AiLevelsConfig`（`serde` derive + `toml 0.8`
  依赖，二者 workspace 已有；`Cargo.lock` 仅 official 依赖清单 +2 行）。
- 新配置 `data/ai/levels.toml`（每档 `work_ticks`/`rest_ticks`）：
  **rookie 100/150**（工作 5s / 休息 7.5s，约 40% 活跃）、**weak 150/50**（7.5s/2.5s，75% 活跃）、
  **medium/master 0/0**（禁用休息，全速）。缺字段/未知字段/单边为 0/`work+rest` 溢出报错。
- 语义：周期从 Bot **首次收到观察的 tick** 起算（开局不睡）；`pos=(tick-cycle_start)%(work+rest)`，
  `pos>=work` 为休息；休息期间 `on_observation` 直接返回空（不发指令、不推进 `seq`、不处理内部状态）；
  引擎内已入队生产、采矿与既有移动/攻击照常推进。`work=rest=0` 永不休息。
- `official` 入口默认读取 `data/ai/levels.toml`，新增 `--ai-config <path>` 覆盖；缺失/非法配置
  启动失败并打印路径错误；日志新增「节奏配置 …: 工作 X tick / 休息 Y tick」。
- 内置默认配置与 `data/ai/levels.toml` 由单测 `ai_levels_config_parses_and_default_matches_file` /
  `ai_levels_config_default_matches_file` 锁住一致；`OfficialBot::with_rhythm` 供测试注入。
- README §7.4/§7.5 与模块注释同步（新手不再囤兵添油，改为休息节奏降难度）。

**测试/验证**：
- `cargo test --workspace` 全绿（含 64 个 official lib 单测 + 3 个 main 单测 + 2 个集成）。
  新增单测：`ai_levels_config_parses_and_default_matches_file`、`ai_levels_config_rejects_invalid`、
  `rhythm_rest_window_boundaries`、`rest_rhythm_suppresses_all_commands_then_resumes`、
  `rhythm_disabled_never_rests`、`rookie_pushes_all_army_without_hoarding`；
  `rookie_level_identity_and_economy` 更新为校验默认节奏值。
- `golden_hash`：两个含 weak 的场景摘要因弱档默认休息节奏（调优后 150/50）世界演进有意变化，已重录
  `duel_64_official_weak_vs_weak_seed1_3000=94090cd6…ae8e`、
  `duel_64_official_master_vs_weak_seed2_3000=a2b33f98…acdc`；medium/ffa/synthetic 未变。
  放置扩圈/取消单测夹具 `pending_refinery_bot` 显式禁用节奏（语义与节奏无关，避免休息窗口吞 tick）。
- `cargo build --release --workspace` 成功。
- `run_multi_matches.py --speed 20 --no-build` 冒烟（`out/analysis/rest_smoke/`）：
  rookie(seat0) vs weak(seat1) seeds 1/2 均 weak 胜（3917/4314 tick）；
  weak(seat0) vs rookie(seat1) seeds 3/4 均 weak 胜（5153/5157 tick）；
  weak 镜像 seeds 5/6 正常终局（6925/7252 tick），无超时/异常。解析 `rw_1/match.ndjson`：
  新手共 12 次 Attack，首条 `Attack { units: [19, 22] }` 后随新兵增加
  `[19, 22, 24]`、`[19, 22, 24, 26]`…（全军推进，不再留家）。
- 缺失配置冒烟：`official --ai-config /nonexistent/levels.toml` 退出码 1 并打印清晰错误。
- 注意：休息期间 `record_incoming_damage` / 守家威胁刷新也暂停，醒来后按当前观察重新评估
  （掉血对比上次观察，仍能触发守家防御）。

**观感调优（2026-12-16 晚）**：用户对局 `out/matches/1797425862-seed224195.ndjson` 反馈
前期慢、1–2 分钟后突然很快。日志确认长周期（新手 600/900）导致：253 tick 开造精炼厂后
进入 600–1500 休息，pending 拖到 1500 才放置；1502 起集中下兵营/连出步兵/发 Attack，
车厂又在 2100–3000 休息后 3000 才放置 → 长停顿 + 醒来爆发。已改为同活跃占比的短周期：
新手 100/150（5s/7.5s）、弱 150/50（7.5s/2.5s），改 `data/ai/levels.toml` 与默认值/单测
（`pending_refinery_bot` 夹具禁用节奏）；弱档 golden hash 再次重录，`cargo test --workspace`
全绿（`out/ws_test.log`）。冒烟 `out/analysis/rest_short/`：rookie vs weak 双向各 2 局弱档全胜
（3570/3570、4820/4821 tick），weak 镜像 2 局正常终局（6298/5798 tick），无超时；
`rw_1` 新手首条命令 250 tick（12.5s），最大纯休息间隔 7.5s，不再出现 45s 冻结。未动逻辑与版本。

## 23. 2026-12-16 官方 AI 改用平滑建造速度配置（移除工作/休息窗口）

**设计/计划**：`docs/superpowers/specs/2026-12-16-ai-build-speed-design.md`、
`docs/superpowers/plans/2026-12-16-ai-build-speed.md`。
**状态**：实现完成（按项目规则**未 commit**）；仅 `bots/official` + `data/ai/levels.toml` + 金标准/文档；
engine **0.40.0** / protocol / 哈希 / 规则表未变。

**背景**：短周期休息虽消除了长冻结，但仍是全局停发指令且用户仍觉新手强度高；
方案对比后用户选「只慢建造、不慢其它」的彻底方案：删 `work_ticks/rest_ticks` 窗口，
每档只配 `build_speed_permille`（1..=1000 整数，1000 满速）。

**实现**：
- `AiLevelsConfig {rookie, weak, medium, master}: u64` 解析 `[<level>] build_speed_permille`
  （raw serde `deny_unknown_fields`；缺字段/未知字段/0/>1000/浮点报错；`official` 启动失败退出）。
- `OfficialBot` 删 `rhythm/cycle_start`（`on_observation` 不再有休息 early-return）；
  新增 `build_speed_permille`、`next_order: [u64; 4]`（Building/Defense/Infantry/Vehicle 独立），
  `with_build_speed` builder。
- `order_interval_ticks(item) = ceil(base_ticks × 1000 / permille)`，
  `base_ticks = ceil(cost × 1000 / production_rate_permille)`（与引擎造价耗时同公式）；
  `permille=1000` 完全跳过节流（medium/master 行为与旧版无休息逐 tick 等价）。
- 发单点接入：`advance_stage` 的 `Build` 分支（核心/低电/重建/扩建/防御通用）与
  `tick_train` 的矿车/步兵/载具 `Train`：发前 `order_ready`、发后 `note_order`
  （矿车与载具共享 Vehicle 队列冷却）。`Place`/Attack/Move/防守/采矿不受节流。
- 默认值经对局校准：**rookie 300、weak 600、medium/master 1000**。
  先试 400/700 时弱档胜局用时与原版接近甚至略长（新手不够弱），调至 300/600 后
  新手/弱产出明显更慢；数值可在 `data/ai/levels.toml` 随时改。
- 测试：配置解析/默认一致/非法输入；`build_speed_interval_math`（步兵50→125@400、
  坦克175→438@400、电厂150→300@500）；`build_speed_delays_next_order_per_category`、
  `build_speed_delays_train_orders_without_blocking_others`（冷却中 Attack 仍发）、
  `build_speed_full_does_not_delay_orders`；放置扩圈/`rejected_build_still_retries`
  夹具显式 `.with_build_speed(1000)` 隔离；删除 `AiRhythm` 相关单测。
- 金标准：medium/ffa 仍是旧版无休息摘要（未变）；weak 两场景重录
  `duel_64_official_weak_vs_weak_seed1_3000=0ae73cea…0e2f`、
  `duel_64_official_master_vs_weak_seed2_3000=c3149cb9…d3bd`。
- 验证：`cargo test --workspace` 全绿（official 65 lib + 3 main + 2 集成）；
  `cargo build --release --workspace` 成功。
  冒烟 `out/analysis/build_speed_300_600/`：rookie(seat0) vs weak seeds1/2 弱胜（3608/3608 tick）；
  weak(seat0) vs rookie seeds3/4 弱胜（4461/4461 tick）；weak 镜像 seeds5/6 正常终局
  （5275/5270 tick），无超时/异常。新技能日志打印「建造速度配置 … build_speed_permille = N」。
  400/700（`build_speed/`）、350/650（`build_speed_350_650/`）为调参样本。

## 24. 2026-12-16 新手档再弱化：教学守家档

**需求**：最简单的新手档继续降低难度，让不懂规则的玩家摸索时也能生存。
**状态**：实现完成（未 commit）；仅 `bots/official` / `data/ai/levels.toml` / 文档；引擎/协议/哈希未变。

- `data/ai/levels.toml` + `AiLevelsConfig::default()` 新手 `build_speed_permille` **300 → 200**；
  弱 600、中/大师 1000 不变。
- `AiLevel` 新增：
  - `initiates_attacks()`：Rookie=false，其余 true；`tick_push` 开头直接返回（不发 Attack/Move；
    守家靠引擎自动索敌与受击反击）。
  - `army_cap()`：Rookie=Some(3)，其余 None；`tick_train` 矿车分支之后统计
    「存活 + 队列中 + pending_spend 未确认」的作战单位，达 3 停练陆军（矿车不受限）。
- 测试：新增 `rookie_holds_small_garrison_and_never_initiates_attacks`（不主动 Attack/Move、
  未满练兵、满 3/在造停练、弱档仍进攻对照）；`rookie_level_identity_and_economy` 补 cap/姿态断言；
  `trains_infantry_when_factory_destroyed_and_army_odd`、`trains_vehicle_when_barracks_busy`
  改用弱档（新手 cap 会干扰 A4 语义测试）。金标准不含 Rookie → 无需重录。
- 验证：`cargo test --workspace` 全绿；`cargo build --release --workspace`；
  冒烟 `out/analysis/rookie_tutorial/`（rookie vs weak / weak 镜像）日志确认 Rookie
  整局 0 Attack/Move、spectate 采样单位峰值 ≤3、弱档正常击溃无超时。

---

## 25. 2026-12-17 对局录制、单文件对局包与回放

**设计/计划**：`docs/superpowers/specs/2026-12-17-match-record-replay-design.md`（已批准）、
`docs/superpowers/plans/2026-12-17-match-record-replay.md`。
**状态**：实现完成（工作树未提交；engine 仍 **0.40.0** / protocol **0.14.0** / `LOG_FORMAT` 3 /
世界哈希与 `MAPGEN_VERSION` 未变；`golden_hash` 不变）。

**功能**：
- 菜单「录制对局 开/关」默认开；关闭时 `tcp_host` 不写 `.ndjson`/`.replay.json`/`.match.json`，
  仍写握手元数据 `*.handshake.json`（Bot 握手用，字段与大小不变）。
- 录制开启：旁车 `*.replay.json`（`ReplayMeta`：`format/format_version/created_unix/map_path/map_toml`）
  单独存放地图快照，**绝不放进 `.handshake.json`**（Python/LLM Bot 会整份回发握手，受 64 KiB
  单行上限约束）；宿主每 tick flush；正常结束（胜利/平局/认输/断线/超时/tick 上限）后由
  `--bundle` 自动生成单个 `*.match.json`（`MatchFile`：日志原文 + 旁车 + `log_blake3`）。
- 宿主新增 `--meta <path>`（缺省由 `--log` 推导）、`--log` 可选、`--bundle`、
  `--stop-on-seat-leave <slot>`（多席位 FFA/1v4 真人席位被淘汰/离场即停止推进并收尾打包；
  无 `end_state` 的录像回放标注未终局/席位出局）。库入口 `run_tcp_host_with_options` / `HostOptions`。
- 客户端退出收尾：人类先发 `Resign` 且**无论是否已看到终局横幅都等待宿主进程退出（上限 5 秒）**
  再清理子进程；本地 AI 代打模式先终止替身 Bot 触发宿主收尾。
- 回放：引擎 `engine::replay` 模块提供 `open_replay(path, rules, maps_dir)`（支持对局包、
  旁车日志、旧日志按 `map_hash` 扫 `data/maps` 兜底；严格校验 engine/rules/map/tick/coord/
  unit_table/log_format/teams + 完整账本预校验）与 `ReplayPlayer`（step/seek/旁观观察帧，
  seek 向后重建引擎快进）。客户端 `--replay <file>` 或菜单「回放对局」列表/路径粘贴导入，
  新模块 `crates/client/src/replay.rs`（`ReplayUi`/`ReplayStep`/控制条）与 `replay_picker.rs`；
  控制条支持暂停/倍速/单 tick/进度条拖动；seek 重置缓存并抑制音效；全部文案走 `l10n`。

**测试**：`cargo test --workspace` 全绿；新增 engine `replay` 7 个单测、`tcp_host` 停止/无日志测试、
bin CLI/路径/握手字段测试；client picker/replay/clock/layout/菜单/退出等待/CLI 测试
（client 170 passed）。`python` 两个 selftest 与 release build 见最终验证。

**已知限制**：跨 engine/规则版本旧录像按严格门禁拒绝；被强杀且未正常结束的录制没有
`*.match.json`（原始 ndjson + 旁车仍可回放）；本地 AI 替身 Bot 在 `guard.children` 中
固定为最后压入的子进程；`handshake_meta_path` 在无 `--log` 无 `--meta` 时不写元数据。

**终审 8 条 minor 已处理（2026-12-17）**：
- `ReplayUi::advance` 普通帧改回 `observation()`（全量矿量只在首帧/seek/step）；回放推进出错
  暂停并写入状态栏；`ReplayPlayer` 账本不符后 `poisoned` 中止不再重放同一 tick。
- 加载线程异常退出错误按当前语言格式化 `{0}`（新增 `replay_worker_died`/`replay_play_error`）；
  进度条拖动时暂停推进并实时预览 tick（`drag_preview`，松手才 seek）；倍速两端夹紧不循环。
- 控制条窄屏缩放、选择模态按窗口高度动态行数（最多 8 行）；清理未用字段/文案与参数；
  清空重开模态的路径输入；补 `ReplayUi` 真实对局测试、`--stop-on-seat-leave` 主循环测试。
- 最终验证：`cargo test --workspace` 621 passed / 0 failed（含 golden_hash）；
  `cargo build --release --workspace` 无警告；两个 Python selftest OK。

## 26. 2026-12-17 100 局录制/回放 QA（duel_64, --speed 0）

- 工具：`run_multi_matches.py` 新增 `--record-every N` / `--bundle-every N`；
  `crates/engine/examples/verify_replays.rs` 对 `.ndjson`/`.match.json` 用 `open_replay` +
  `ReplayPlayer` 逐 tick 回放并检查观察帧（tick 递增、实体 id 唯一、hp≥0、坐标在界内）。
- 批次：seeds 1..100，8 并发，map=duel_64，speed=0（--fast；按 AGENTS 用于冒烟/数据校验，
  不用于评估 AI 强弱），weak vs weak，`--record-every 2 --bundle-every 4`：
  100 局全部 status=ok/host_rc=0；50 局录制（含 `ndjson + replay.json`）、25 局另生成
  `match.match.json`、50 局确认未生成任何录制文件；50 个握手元数据均 ≤64KiB 且键集不变。
- 校验：结果 TSV `notes` 全空；host summary/ticks/final_hash/spectate end tick 全一致；
  summary.jsonl 无 `out_of_bounds`、资金非负、矿量单调不回升、无非法 JSON；
  75 个录制文件（50 ndjson + 25 bundle）逐 tick 回放 0 失败，steps 全部等于 host ticks；
  日志无 panic/Traceback/ERROR。10 局 24000 tick 为合法 `timeout score` 终局（--fast 节拍下
  的 AI 来不及行动，非数据异常；其中 4 局录制、2 局打包并逐 tick 回放通过）。
- 顺手修复：`ReplayUi` 默认倍速索引修正为 1000‰（1×，原索引 2 误为 2×），并补
  `ReplayUi` 真实对局单测。
- 验证：`cargo test --workspace` 全绿；`cargo build --release --workspace` 成功；
  新增 example 构建成功；脚本 `--self-check` 通过。

## 27. 2026-12-17 回放偶发卡顿修复：回放引擎移出渲染线程

**现象**：用户回放真实对局整体正常，但偶尔卡顿。
**根因（实测 `out/matches/1797483052-seed961387.match.json`，field_96，10120 tick）**：
- `ReplayUi::advance` 在 macroquad 渲染线程同步调用 `ReplayPlayer::seek/step_forward`；
- 该局 p95 tick 仅 0.11ms，但 **145 个 tick >16ms**：`t3813..3848` 36 tick ~16.7ms，
  **`t9600..9708` 109 tick 每 tick 26–33ms**（战斗/寻路阶段）；同步执行直接阻塞渲染帧，
  且旧逻辑按帧 dt 累计推进会在卡顿后追帧放大卡顿；实时对局宿主在独立进程/线程所以不卡。
**修复**：
- `crates/client/src/replay.rs` 的 `ReplayUi` 改为控制器 + 后台 `replay-sim` 线程：
  线程持有 `ReplayPlayer`，按真实时钟 deadline 推进（1× 固定 20Hz，不随帧率抖动/不暴追），
  只通过 `Mutex<SharedState>` 发布最新 `ReplayFrame` 与状态；渲染线程只发非阻塞命令
  （播放/暂停/倍速/单步/seek）并 `take_frame`/`take_error`，不在主线程跑引擎。
- seek/step 在后台执行（不再冻结界面，目标 tick 暂存为进度条预览）；暂停/倍速/命令
  通过共享状态 + `Condvar` 通知；错误经 `take_error` 回主线程写状态栏并暂停。
- 测试更新：`ReplayUi` 真实对局单测改为异步帧/非阻塞 seek/暂停/单步/预览/倍速夹紧。
**验证**：`cargo test -p client` 173 passed；`cargo test --workspace` 全绿；
`cargo build --release --workspace` 成功；`client --replay` 加载该真实对局包首帧正常。
