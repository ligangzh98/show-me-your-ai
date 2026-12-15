# 降低真人 vs NPC 难度（A+B）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 新增「新手」AI 档，并让真人移动中的单位还击、补齐 Stop/全选/同类多选，降低真人 1v1 对 AI 的难度。

**Architecture:** 三块独立改动：engine 战斗规则（移动中还击）、client 输入（S/Ctrl+A/双击）、bot+menu（新手档）。引擎行为变更升 engine 版本，协议线格式不变。

**Tech Stack:** Rust workspace（protocol / engine / client / bots/official），macroquad 客户端，TDD。

**Spec:** `docs/superpowers/specs/2026-12-14-lower-ai-difficulty-design.md`

## Global Constraints

- 不改右键映射：左键选中/左键下令/右键取消。
- 不新增协议指令；`Stop` 已在 `protocol::CommandKind`。
- 不改 `world hash domain`、`LOG_FORMAT`、`ruleset_hash`、`MAPGEN_VERSION`。
- engine 版本 `0.24.0 → 0.25.0`。
- 每条改动先写失败测试，再实现。
- 收尾必须 `cargo build --release --workspace`（宿主/Bot 握手校验 engine_version）。

## Review Focus

- 移动中还击不能打断玩家已下的 `Move`（目标死亡、走出射程两种路径）。
- 移动中还击不能变成「自动追击」：射程外必须放弃目标、继续原移动。
- `Stop`/`Ctrl+A` 在旁观/设置面板打开时不能误发指令。
- 新手档不能因为「只出步兵」把训练队列卡死（奇数队容不能停训）。
- 新手档添油不能每 tick 重复派同一批单位（要记录已派出的 id）。

---

### Task 1: Engine — 移动中还击

**Files:**
- Modify: `crates/engine/src/combat.rs`
- Modify: `crates/engine/Cargo.toml`（版本号）
- Test: `crates/engine/tests/unit/combat_moving_fire.rs`（新建）或现有 combat 测试文件

**Interfaces:**
- Consumes: `tick_combat_with_teams(world, rules, teams)`、`Entity::{move_target, attack_target, auto_attack}`。
- Produces: 无新公开 API；行为变更。

- [ ] **Step 1: 写失败测试**

测试 1：移动中的步兵在射程内对敌人造成伤害，且自身位置朝 `move_target` 前进。
测试 2：移动中单位的自动目标死亡后，`move_target` 仍保留。
测试 3：移动中单位的目标走出射程后，只清 `attack_target`，`move_target` 保留。
测试 4：静止守备单位仍不追击（回归）。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p engine combat_moving -- --nocapture`
Expected: 至少测试 1/2/3 失败（当前移动单位不还击/被清移动目标）。

- [ ] **Step 3: 实现**

`acquire_targets`：去掉 `move_target.is_some()` 的跳过条件（保留 `attack_target.is_some()` 跳过）。
`engage`：
- 新增 `clear_auto_target(world, id)`：只清 `attack_target` 与 `auto_attack`，不动 `move_target`/`move_int.path_param`。
- 目标死亡/丢失分支：`auto_attack` 为真 → `clear_auto_target`，否则 `clear_engagement`。
- 射程内：若 `auto_attack && move_target.is_some()`，跳过 `hold`，只开火。
- 射程外自动目标分支：`clear_auto_target`（原为 `clear_engagement`）。
`apply_damage`：清死者引用时，若 `e.auto_attack` 为真则不清 `move_target`/`path_param`。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p engine combat -- --nocapture`
Expected: PASS。

- [ ] **Step 5: 升版本 + 提交**

`crates/engine/Cargo.toml` version `0.25.0`；`cargo test -p engine` 全绿后提交。

---

### Task 2: Client — Stop / Ctrl+A / 双击同类

**Files:**
- Modify: `crates/client/src/input.rs`
- Modify: `crates/client/src/main.rs`（键位转发）
- Test: `crates/client/src/input.rs` 内 `#[cfg(test)]`

**Interfaces:**
- Consumes: `UiState::selection`、`View::{entities, rules, screen}`、`CommandKind::Stop`。
- Produces: `Ev::CtrlA`；`UiState` 内部 `stop()` / `select_all_army()` 辅助函数。

- [ ] **Step 1: 写失败测试**

- 选中 2 个单位 → `Ev::Key('s')` → 产出 1 条 `CommandKind::Stop { units: [..2 个] }`。
- `Ev::CtrlA` → `selection` = 全部己方带 `weapon` 的实体（不含矿车/建筑）。
- 双击己方步兵 → `selection` = 屏幕内全部同类；双击兵营仍发 `SetPrimaryProducer`。
- 旁观席位按 S/Ctrl+A → 不产出指令。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p client input -- --nocapture`
Expected: 新用例失败（无 `CtrlA` 变体 / 无 Stop 处理）。

- [ ] **Step 3: 实现**

`input.rs`：
- `Ev` 增加 `CtrlA`。
- `on_event` 增加 `Ev::Key('s')` 分支：`settings_open`/`spectator`/空选中 → 空；否则 `cmd(CommandKind::Stop { units: selection.clone() })`。
- `Ev::CtrlA`：`settings_open`/`spectator` → 空；否则选己方 `weapon.is_some()` 实体，按 id 排序。
- `on_up` 双击分支：生产建筑保持 `SetPrimaryProducer`；否则用全屏 `select_screen_rect` 再按 `kind` 过滤。

`main.rs`：
- `is_key_pressed(KeyCode::S)` → `Ev::Key('s')`。
- `ctrl && is_key_pressed(KeyCode::A)` → `Ev::CtrlA`（放在数字键处理之前/之后均可，避免与文本输入冲突：仅游戏内事件路径）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p client -- --nocapture`
Expected: PASS。

- [ ] **Step 5: 提交**

---

### Task 3: Bot — 新手 AI 档行为

**Files:**
- Modify: `bots/official/src/lib.rs`
- Test: `bots/official/src/lib.rs` 内 `#[cfg(test)]`

**Interfaces:**
- Consumes: `AiLevel`、`build_order()`、`tick_train`、`tick_push`、`next_expansion`。
- Produces: `AiLevel::Rookie`（`id() == "rookie"`）；`level.wave_size()` / `level.wave_interval()` / `level.first_push_tick()`；`OfficialBot::sent_wave: BTreeSet<EntityId>`。

- [ ] **Step 1: 写失败测试**

- `AiLevel::Rookie.id() == "rookie"`、`parse("rookie") == Some(Rookie)`、`miner_target() == 1`。
- 新手建造序不含第三座电厂（`build_order()` 长度 5，POWER_PLANT 出现 2 次）。
- 队容为 1（奇数）时，新手仍训练步兵（不因「想要载具」停训）。
- 4800 tick 前 `tick_push` 不发 `Attack`；4800 tick 后每波最多 2 个单位，且第二次波不重复派同一批 id。
- 新手 `next_expansion` 返回 `None`。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p official -- --nocapture`
Expected: 新用例失败（无 Rookie）。

- [ ] **Step 3: 实现**

- `AiLevel` 增加 `Rookie`；`id`/`parse`/`label`（label 在 menu，见 Task 4）。
- `build_order()`：按等级返回不同静态表；Rookie 去掉第三座电厂。
- `miner_target()`：Rookie = 1。
- `push_min()`：Rookie = 2。
- 新增 `wave_size()`（Rookie 2，其余 usize::MAX）、`wave_interval()`（Rookie 900，其余 0）、`first_push_tick()`（Rookie 4800，其余 0）。
- `tick_train`：Rookie 在 `counts.get(MINER) >= 1` 后固定选步兵（忽略 `army % 2`）。
- `tick_build`：Rookie 不进入低电应急分支（`if self.level != Rookie && ...`）。
- `next_expansion`：Rookie 直接返回 `None`（与 Weak 同）。
- `tick_push`：Rookie 走独立分支——`obs.tick < first_push_tick()` 直接返回；每 `wave_interval` 从陆军里按 id 升序取最多 `wave_size` 个不在 `sent_wave` 的 id，加入 `sent_wave` 后发 `Attack`；目标选择沿用弱版（最近实体）。非 Rookie 走原逻辑。
- `OfficialBot` 增加 `sent_wave: BTreeSet<EntityId>` 字段并在构造器初始化。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p official -- --nocapture`
Expected: PASS。

- [ ] **Step 5: 提交**

---

### Task 4: Client menu — 新手档入口与默认

**Files:**
- Modify: `crates/client/src/menu.rs`
- Test: `crates/client/src/menu.rs` 内 `#[cfg(test)]`（若有）

**Interfaces:**
- Consumes: `menu::AiLevel`（客户端独立枚举）。
- Produces: `menu::AiLevel::Rookie`，`label()`、`cycle()`、`cli()` 支持。

- [ ] **Step 1: 写失败测试**

- `AiLevel::Rookie.cli() == "rookie"`、`label(true) == "新手"`。
- `cycle()` 顺序：Rookie → Weak → Medium → Master → Rookie。
- `default_launch().ai_level == Rookie`、`run()` 初始 `ai_level == Rookie`。

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p client menu -- --nocapture`
Expected: 失败（无 Rookie）。

- [ ] **Step 3: 实现**

- 枚举加 `Rookie`，`label/cycle/cli` 补分支。
- `default_launch()` 与 `run()` 初始值改 `Rookie`。
- 菜单提示文案如需补一句「新手：更晚出兵、添油进攻」。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p client -- --nocapture`
Expected: PASS。

- [ ] **Step 5: 提交**

---

### Task 5: 文档 + 全量验证

**Files:**
- Modify: `README.md`（键位表、AI 难度说明）
- Modify: `docs/AGENT_HANDOFF.md`（新增一节本次改动）
- Test: 全 workspace

- [ ] **Step 1: 更新 README**

键位表补：`S` 停止、`Ctrl+A` 全选作战单位、双击同类；AI 难度补「新手」及行为差异。

- [ ] **Step 2: 更新 HANDOFF**

新增「2026-12-14 降低真人 vs NPC 难度」小节：改动、版本、验收命令、已知取舍。

- [ ] **Step 3: 全量验证**

Run: `cargo test --workspace 2>&1 | grep -E "^test result|FAILED|error\["`
Expected: 全部 `ok`，0 failed。

Run: `cargo build --release --workspace`
Expected: 成功（宿主/Bot 握手版本一致）。

- [ ] **Step 4: 提交**

---

## 验证补充（非阻塞）

- 新手 vs 弱：`python3 scripts/run_multi_matches.py --seeds 1 2 3 4 5 --jobs 5 --speed 20`，看新手胜率明显偏低。
- 移动还击的量化：临时写一个「只 Move、不 Attack」的笨 Bot，对比改动前后战损（可选）。
