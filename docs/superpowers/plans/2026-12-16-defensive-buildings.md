# 防御建筑（机枪碉堡 / 反坦克炮塔）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: 按任务逐项执行（TDD：先写失败测试 → 实现 → 验证 → 勾选）。
>
> **Goal:** 右侧栏新增独立「防御」页签与机枪碉堡/反坦克炮塔两种可建造防御建筑（Blender 精灵），并让官方 Bot 仅在基地受威胁时按来袭兵种建造防御工事。
>
> **Architecture:** 规则表新增两条带武器的 building 条目，引擎战斗逻辑天然支持原地开火；客户端侧栏按「Building + weapon」派生防御分类并改 4 页签；精灵沿用 Blender 离线烘焙管线；官方 Bot 增加威胁判定纯函数与独立防御建造阶段，不侵入正常建造序。
>
> **Tech Stack:** Rust workspace（engine / client / bots/official）、TOML 规则表、Blender 3.x Python 脚本、Python 烘焙脚本。
>
> **Spec:** `docs/superpowers/specs/2026-12-16-defensive-buildings-design.md`

## Global Constraints

- 不改 protocol / `LOG_FORMAT` / 世界哈希域 / `MAPGEN_VERSION`。
- engine 版本升到 `0.34.0`（`crates/engine/Cargo.toml`，仅 Cargo 包版本；ruleset hash 随条目变化）。
- 防御建筑识别一律按规则字段：`category == Building && weapon.is_some()`；机枪碉堡 = 冷却 ≤ 20 tick，反坦克炮塔 = 冷却 > 20 tick。不硬编码 ItemId 做 UI 分类或精灵选择。
- AI 防御只做在 `bots/official`；不要改正常发展阶段建造序的既有行为（无威胁时输出必须与改动前一致）。
- 按项目规则**不要自动 git commit**（计划里的 commit 步骤在本仓库跳过，改为汇总改动交给用户）。
- 验证命令合并执行：`cargo test --workspace 2>&1 | grep -E "^test result|FAILED|error\["`。

## 文件结构

| 文件 | 责任 |
|---|---|
| `data/factions/first.toml` | 新增 `bunker`、`anti_tank_turret` 条目 |
| `crates/engine/src/ruleset.rs` | `ItemDef::is_defense()` / `is_anti_tank_turret()` 派生方法 + 单测 |
| `crates/engine/tests/unit/combat.rs` | 带武器建筑原地开火/不追击测试 |
| `crates/client/src/ui.rs` | 4 页签布局/分类/进度显示/测试 |
| `crates/client/src/hud_input.rs` | 页签命中已遍历 `tab_rects_for`，随数组长度自动适配（核对即可） |
| `crates/client/src/l10n.rs` | 页签文案 + 新条目名称/短名 |
| `crates/client/src/render.rs` | `sprite_key` 防御建筑分支 |
| `tools/art/blender_models.py` | `bunker()`、`anti_tank_turret()` 模型与 ITEMS 条目 |
| `assets/sprites/{bunker,anti_tank_turret}/`、`crates/client/src/sprites_meta.rs` | 烘焙产物（脚本生成） |
| `bots/official/src/lib.rs`、`rules.rs` | AI 常数、威胁判定、防御建造阶段、测试 |
| `bots/official/src/main.rs` | `BotRules` 转换已通用遍历规则表，核对测试即可 |
| `docs/AGENT_HANDOFF.md` | 追加一节记录本次改动 |

## Review Focus

- 无敌人时 AI 建造指令序列与改动前一致（不得因新分支产生额外 Build/Place）。
- 防御建筑被毁/维修/出售后，侧栏与 AI 防御计数恢复正确（不无限重建、不卡正常建造游标）。
- 建筑队列正忙（核心建筑在造/待放置）时来袭：不抢占当前槽、不丢 pending。
- 防御建筑精灵缺失（未烘焙/换目录运行）时客户端回退不崩溃。
- 引擎加载旧/未知规则表不因新方法受影响；旧 replay 因 engine_version/ruleset_hash 变化被拒是预期。

---

### Task 1: 规则表条目与分类派生方法

**Files:**
- Modify: `data/factions/first.toml`
- Modify: `crates/engine/src/ruleset.rs`
- Test: `crates/engine/src/ruleset.rs`（`#[cfg(test)]`，或已有规则表测试处）
- Modify: `crates/engine/Cargo.toml`（version → `0.34.0`）

**Interfaces:**
- Produces:
  - `data/factions/first.toml` 条目 id 10 `name = "bunker"`、id 11 `name = "anti_tank_turret"`，数值见 spec 表（bunker: hp 650 cost 500 power 0（不耗电，用户 2026-12-16 指定）；anti_tank_turret: hp 750 cost 900 power -40 weapon{damage 60, range 6, cooldown_ticks 40}；两者 footprint=[1,1]、build_time=1、speed=0、category="building"、can_deploy=false、produces_conyard=false、is_conyard=false）。
  - `impl ItemDef { pub fn is_defense(&self) -> bool; pub fn is_anti_tank_turret(&self) -> bool; }`（`is_defense = category == Building && weapon.is_some()`；`is_anti_tank_turret = is_defense && weapon.cooldown_ticks > 20`）。

- [ ] **Step 1: 写失败测试**（ruleset.rs 测试模块）
  - 加载 `data/factions/first.toml`（用已有 helper 或 `Ruleset::from_toml`），断言 items 10/11 存在、`is_defense()` 都为 true、`is_anti_tank_turret()` 分别 false/true；断言原有建筑 `is_defense()==false`、步兵/载具/坦克 `is_defense()==false`；断言两条目 weapon/footprint/cost/power/hp 与 spec 值一致。
- [ ] **Step 2: 运行** `cargo test -p engine ruleset` 确认失败。
- [ ] **Step 3: 实现** — first.toml 追加两条目；ruleset.rs 给 `ItemDef` 加两个方法；`crates/engine/Cargo.toml` 版本改 0.34.0。
- [ ] **Step 4: 运行** `cargo test -p engine ruleset` 通过。
- [ ] **注意** golden hash 测试若因 ruleset hash 变化失败：仅更新 `crates/engine/tests/regression/golden_hash.rs` 里的期望摘要（跑一次确认新值），不要改世界哈希域/版本常量，并在交付说明中写明。

### Task 2: 带武器建筑战斗行为测试

**Files:**
- Test: `crates/engine/tests/unit/combat.rs`

**Interfaces:**
- Consumes: Task 1 的两条规则。

- [ ] **Step 1: 写测试** `test_armed_building_fires_in_place_and_does_not_chase`：用最小单测世界放一座己方 `bunker`（或自定义 building+weapon 条目），敌方步兵进入射程 → tick 战斗后敌方掉血、建筑位置不变；敌方在射程外（且有攻击目标/无目标）时建筑不移动、不锁定射程外目标。
- [ ] **Step 2: 运行** `cargo test -p engine --test unit combat`（或实际测试二进制名，按仓库现有方式）确认新测试先失败/编译错后通过（若引擎逻辑无需改动则直接绿，说明已支持，保留测试锁住）。
- [ ] **Step 3:** 如发现建筑不会索敌，核对 `combat::acquire_targets`/`engage`（应无需改逻辑，不改确定性）。

### Task 3: 客户端 4 页签 + 文案 + 精灵 key

**Files:**
- Modify: `crates/client/src/ui.rs`、`crates/client/src/l10n.rs`、`crates/client/src/render.rs`
- Test: 上述文件内 `#[cfg(test)]`

**Interfaces:**
- Consumes: `ItemDef::is_defense()`、`ItemDef::is_anti_tank_turret()`（Task 1）。
- Produces:
  - `ui.rs` 侧栏 tab 常量：0 建造 / 1 防御 / 2 步兵 / 3 载具；`sidebar_tab(def: &ItemDef) -> usize`（Building: is_defense→1 else 0；Infantry→2；Vehicle→3）。`category_of` 替换为 `sidebar_tab`，所有调用点（draw_sidebar / icon_rects_for / 进度条匹配）同步。
  - `tab_rects_for(screen) -> [(f32,f32,f32,f32); 4]`，`tw = (SIDEBAR_W - 16.0) / 4.0`。
  - `l10n.rs`：STRINGS 新增/调整页签键（"build" 建造/BUILD、"def" 防御/DEF、"inf_tab" 步兵/INFANTRY 或复用 "unit" 改单位/载具，最终 4 页签中文为 建造/防御/步兵/载具，英文 BUILD/DEF/INFANTRY/VEHICLE）；`item_name`/`item_short` 对 `is_anti_tank_turret()` 返回 反坦克炮塔/炮塔（Anti-Tank Turret/AT），对其余 `is_defense()` 返回 机枪碉堡/碉堡（Bunker/BKR）。
  - `render::sprite_key`：Building 分支增加 `is_anti_tank_turret() → Some("anti_tank_turret")`，`is_defense() → Some("bunker")`；放在 conyard/refinery/produces/power 判断之前或之后均可，确保两条目命中。

- [ ] **Step 1: 写失败测试**
  - ui：加载测试 Ruleset（含 bunker/anti_tank_turret），断言 `sidebar_tab` 分类、`icon_rects_for(..., 1)` 只含两防御建筑、`tab_rects_for` 返回 4 个不重叠矩形；`can_enqueue` 对防御建筑在有建造厂时为可用、建筑队列忙时置灰（沿用既有逻辑）。
  - l10n：`test_all_keys_have_both_languages` 自动覆盖新键；新增断言中文名正确。
  - render：`sprite_key_for_icon` 对两新条目返回 `Some("bunker")` / `Some("anti_tank_turret")`。
- [ ] **Step 2: 运行** `cargo test -p client` 确认失败。
- [ ] **Step 3: 实现**上述 3 文件；`draw_sidebar` 页签循环改为 4 个 label；建筑进度条按生产队列条目的 `sidebar_tab` 归属显示；确认 `hud_input.rs` 的 `ui.active_tab = i` 和 `hud_hit` 随 4 页签自动工作（若有硬编码 3 处同步改，grep `tab_rects`/`3.0`）。
- [ ] **Step 4: 运行** `cargo test -p client` 通过。

### Task 4: Blender 模型与精灵烘焙

**Files:**
- Modify: `tools/art/blender_models.py`
- Generate: `assets/sprites/bunker/f0..f7.png`、`assets/sprites/anti_tank_turret/f0..f7.png`、`crates/client/src/sprites_meta.rs`（由 `make_sprites.py` 生成，勿手改）

**Interfaces:**
- Consumes: Task 3 的 sprite key 字符串 `"bunker"`、`"anti_tank_turret"`。

- [ ] **Step 1:** 在 `blender_models.py` 参照 `barracks()`/`war_factory()` 的 helper（base/plinth/taper/trim/parapet/camo/sandbag/crate/rivets/grime）新增 `bunker() -> Model`（1×1：低矮混凝土碉堡 + 射击孔 + 顶部沙袋/机枪，占 `[0,1]×[0,1]`）与 `anti_tank_turret() -> Model`（1×1：圆形/八角炮座 + 长炮管，炮口朝 +x）。ITEMS 增加：
  `("bunker", (bunker, "building", (1, 1), 1, 1.5, 1.08))`、`("anti_tank_turret", (anti_tank_turret, "building", (1, 1), 1, 1.5, 1.08))`。
- [ ] **Step 2:** 单阵营试片确认外观：
  `/Applications/Blender.app/Contents/MacOS/Blender -b --python tools/art/blender_models.py -- --item bunker --faction 0 --res 400 --out /tmp/def_preview`（anti_tank_turret 同理）；截图缩到长边 ≤ 720 查看 1 张确认后继续。
- [ ] **Step 3:** 只烘两条目全阵营：`... --item bunker --faction all --out out/blender_models/raw` 与 `... --item anti_tank_turret --faction all --out out/blender_models/raw`（避免全量重渲 9 旧条目）。
- [ ] **Step 4:** `python3 -m tools.art.make_sprites` 生成 `assets/sprites/{bunker,anti_tank_turret}/f*.png` 与 `sprites_meta.rs`；确认 `sprites_meta::SPRITES` 含两条 key。
- [ ] **Step 5:** `cargo test -p client` + `cargo run -p client -- --sprite-sheet out/shots` 核对接触表文件生成（缩图看 1 张）。
- [ ] **Step 6:** 检查 `render.rs` 程序化 fallback 路径对防御建筑不崩（未命中精灵时走既有 fallback；若 fallback 需要分支，补最小图形与测试）。

### Task 5: 官方 Bot 威胁触发防御建造

**Files:**
- Modify: `bots/official/src/lib.rs`、`bots/official/src/rules.rs`
- Test: `bots/official/src/lib.rs` `#[cfg(test)]`

**Interfaces:**
- Produces（`bots/official/src/lib.rs`）:
  - `pub const BUNKER: ItemId = 10; pub const ANTI_TANK_TURRET: ItemId = 11;`（在 `items` 模块）。
  - 常量：`DEFENSE_THREAT_RADIUS: i64 = 10`、`DEFENSE_HOLD: u64 = 200`、`DEFENSE_COOLDOWN: u64 = 300`、`DEFENSE_MIN_TICK: u64 = 0`。
  - `fn defense_threat(obs: &Observation, rules: &BotRules, player: PlayerId) -> Option<DefenseThreat>`（纯函数）：遍历敌方（`is_enemy`）且 `rules.item(kind).damage > 0`（带武器）的实体，若其格坐标到己方任意建筑（任何 kind、owner==player 且 category==Building）的边到边切比雪夫距离 ≤ `DEFENSE_THREAT_RADIUS`（或中心近似距 ≤ radius；实现统一纯函数并测试边界），计入威胁；`DefenseThreat { infantry: u32, vehicles: u32, dir: (i64, i64) }`，`dir` = 威胁质心 − 己方建造厂中心（无建造厂用威胁反方向/0）。`tick_build` 内结合 `self.damage_taken` 最近 200 tick 非空保持威胁，迟滞 `self.defense_until_tick = max(..., obs.tick + DEFENSE_HOLD)`。
  - `fn pick_defense_item(&self, threat: &DefenseThreat, counts: &Counts) -> Option<ItemId>`：载具 > 步兵 → ANTI_TANK_TURRET，否则 BUNKER；该条目存活数已达上限（Rookie/Weak：总防御 ≤1；Medium/Master：每种各 ≤1 且总数 ≤2）则尝试另一个未达上限的条目，否则 None。等级上限用 `AiLevel` 方法 `defense_cap`（Rookie/Weak 1，Medium/Master 2）。
  - `OfficialBot` 新字段：`defense_st: Option<BuildStage>`、`defense_item: ItemId`、`defense_until: u64`、`next_defense: u64`、`defense_dir: (i64, i64)`。
  - 防御放置：`candidate_cells_ring` 仍做合法性校验（矿格/重叠/边界/掩码/建造半径）；在 `candidate_at` 之上为防御建筑按新排序选格：以建造厂中心为基准，优先「中心到基地距离近 + 朝威胁方向投影靠前」（评分 `dist*4 - dot(dir, offset)` 的整数形式）的第一个合法格；无候选仍回退锚点。测试只断言合法且在半径内/偏向威胁方向。
  - `tick_build`：在正常 `stage` 推进之前、低电应急之后加入防御分支：仅当 `self.defense_st.is_some()` 或（`!building_busy` 且有威胁保持/新威胁、`free_funds >= cost(defense_item)`、`obs.tick >= next_defense`、`pick_defense_item` 有结果）时启动；用 `advance_stage` 走 Build→pending→Place，不推进 `self.stage`，期间暂停正常建造序（`return` 同 power_st）；完成/失败收敛后清 `defense_st` 并设 `next_defense = obs.tick + DEFENSE_COOLDOWN`。正常建造阶段在 `building_busy` 时天然优先，不抢槽。
  - `BotRules::first_faction_default()` 增加两条 BotItem：`item(10, 500, (1,1), 0, Building, 650, 14, 5, 10)`（不耗电）、`item(11, 900, (1,1), -40, Building, 750, 60, 6, 40)`。
- [ ] **Step 1: 写失败测试**
  - `normal_development_builds_no_defense`：无敌人观察，跑若干 tick/阶段，断言输出中无 BUNKER/ANTI_TANK_TURRET 的 Build。
  - `infantry_raid_builds_bunker` / `vehicle_raid_builds_anti_tank_turret`：己方建造厂+电厂+兵营+车厂+资金充足，敌方武装单位进入 10 格内，断言发出对应 Build、pending 后放置成功且在建造半径内、朝向威胁侧（比较候选评分/坐标）。
  - `threat_defense_respects_funds_and_does_not_stall_stage`：资金低于造价时不下防御单，正常建造序仍前进；资金恢复后才造。
  - `threat_defense_cap_and_cooldown`：连续威胁只造到等级上限；建造后 300 tick 内不重复发起；建筑被毁后可再次重建。
  - `defense_threat_pure`：测边界距离、非武装敌人不计、敌建筑/友军不计、按兵种计数与方向。
- [ ] **Step 2:** `cargo test -p official` 确认失败。
- [ ] **Step 3:** 实现上述逻辑；核对 `main.rs::bot_rules_from_engine` 自动包含新条目且 `bot_rules_default_matches_first_toml` 通过（若测试默认表需补两条则同步）。
- [ ] **Step 4:** `cargo test -p official` 通过；跑了 `scripts/run_multi_matches.py --seeds 1 --jobs 1 --speed 20` 冒烟 1 局正常终局。

### Task 6: 全量验证与交接文档

- [ ] **Step 1:** `cargo test --workspace 2>&1 | grep -E "^test result|FAILED|error\["` 全绿。
- [ ] **Step 2:** `cargo build --release --workspace` 成功。
- [ ] **Step 3:** 客户端冒烟：`cargo run -p client -- --demo --shot-dir out/shots/def`（或仓库既有 demo 命令）出图确认 4 页签/新图标显示正常（缩图 1 张）。
- [ ] **Step 4:** 更新 `docs/AGENT_HANDOFF.md` 追加「防御建筑 + 威胁触发 AI」一节（版本号、改动文件、测试结论、Blender 烘焙命令）。
