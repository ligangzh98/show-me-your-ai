# 官方 AI 休息节奏实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 撤销新手档囤兵式添油，改为全军推进；四档官方 AI 支持文件配置的工作/休息周期，休息期间停发全部指令。

**Architecture:** 在 `bots/official`（零 engine 依赖的大脑层）新增 `AiRhythm` / `AiLevelsConfig`（serde+toml 解析 `data/ai/levels.toml`）；`OfficialBot` 保存本档节奏与 `cycle_start`，`on_observation` 在休息窗口直接返回空。删除 `tick_push_rookie`/`sent_wave` 等添油逻辑，新手走通用 `tick_push`。`official` 入口加载配置文件（支持 `--ai-config`）并注入节奏。

**Tech Stack:** Rust 2021，`serde` derive + `toml 0.8`（workspace 已有），cargo test。

**Spec:** `docs/superpowers/specs/2026-12-16-ai-rest-rhythm-design.md`

## Global Constraints

- 不改 engine / protocol / 世界哈希 / 规则表；不升 engine 版本。
- `data/ai/levels.toml` 默认值：rookie 100/150、weak 150/50、medium 0/0、master 0/0（短周期版；初版 600/900、900/300 因长停顿/爆发观感被调优）。
- `work_ticks`/`rest_ticks` 必须同时为 0 或同时 > 0；`work+rest` 检查溢出；拒绝未知/缺失字段。
- 休息期间不产出任何指令、不推进 `seq`；引擎内既有命令与生产照常。
- 周期从首次收到观察的 tick 起算；`work=0 && rest=0` 永不休息。
- 不自动 git commit。

## Review Focus

- 首次观察 tick 非 0 时周期从该 tick 起算且开局不立即休息。
- `--ai-config` 指向缺失/非法文件时必须启动失败并给出清晰错误。
- 新手档达标后 Attack 包含全部陆军；新单位产生后队容变化会补发，不再留下未派出单位。
- `work+rest` 边界正确：`pos == work` 起休息，`pos == period` 回到工作。
- 配置缺失字段/未知字段/单边为 0 不得被静默接受。

---

### Task 1: `data/ai/levels.toml` + `AiRhythm` / `AiLevelsConfig` 类型与解析

**Files:**
- Modify: `bots/official/Cargo.toml`（加 `serde`、`toml`）
- Create: `data/ai/levels.toml`
- Modify: `bots/official/src/lib.rs`（类型、解析、默认值、单测）

**Interfaces:**
- Produces:
  - `pub struct AiRhythm { pub work_ticks: u64, pub rest_ticks: u64 }`，方法 `pub fn is_resting(&self, tick: u64, cycle_start: u64) -> bool`
  - `pub struct AiLevelsConfig { pub rookie: AiRhythm, pub weak: AiRhythm, pub medium: AiRhythm, pub master: AiRhythm }`，方法 `pub fn from_toml(text: &str) -> Result<Self, String>`、`pub fn get(&self, level: AiLevel) -> AiRhythm`，实现 `Default` 与 `PartialEq, Eq, Clone, Debug`
- 测试：`ai_levels_config_parses_and_default_matches_file`、`ai_levels_config_rejects_invalid`、`rhythm_rest_window_boundaries`。

- [ ] **Step 1:** 写失败测试（因缺类型/函数失败）。
- [ ] **Step 2:** 在 `bots/official/Cargo.toml` 加 `serde`/`toml`；新建 `data/ai/levels.toml`（含中文注释，内容按 spec）；在 lib.rs 实现类型、`#[serde(deny_unknown_fields)]` 原始结构、校验与 `is_resting`。
- [ ] **Step 3:** `cargo test -p official`，解析/边界测试通过。

### Task 2: `OfficialBot` 接入节奏 + 删除新手添油逻辑

**Files:**
- Modify: `bots/official/src/lib.rs`（字段 `rhythm: AiRhythm`、`cycle_start: Option<u64>`；builder `pub fn with_rhythm(mut self, rhythm: AiRhythm) -> Self`；`on_observation` 休息短路；删除 `sent_wave`、`first_push_tick`、`wave_size`、`wave_interval`、`tick_push_rookie`；`tick_push` 统一）
- Tests: `bots/official/src/lib.rs`

**Interfaces:**
- Consumes: Task 1 的 `AiRhythm`、`AiLevelsConfig`。
- Produces: `OfficialBot::with_rhythm`；默认构造器用 `AiLevelsConfig::default().get(level)`；新手档走通用 `tick_push`。

- [ ] **Step 1:** 更新/新增失败测试：`rookie_pushes_all_army_without_hoarding`（达标即对全部陆军发 Attack，新增单位后补发且 units 含新单位）、`rest_rhythm_suppresses_all_commands_then_resumes`（自定义 100/50 周期，休息窗口返回空、醒来恢复、下一周期再次休息）、`rhythm_disabled_never_rests`；把旧的 `rookie_level_identity_and_economy` 断言改为引用默认节奏配置。
- [ ] **Step 2:** 实现字段/builder/短路与分支删除。
- [ ] **Step 3:** `cargo test -p official` 通过。

### Task 3: `main.rs` 配置加载 + 文档 + 金标准重录 + 端到端验证

**Files:**
- Modify: `bots/official/src/main.rs`（`--ai-config`、默认 `data/ai/levels.toml`、读取解析失败报错、`.with_rhythm(...)`、启动日志）
- Modify: `crates/engine/tests/regression/golden_hash.rs`（weak 场景预期摘要重录）
- Modify: `README.md` §7.4 / §7.5、`docs/AGENT_HANDOFF.md`（新增小节）
- Tests: `bots/official/src/main.rs` 增加 `ai_levels_config_default_matches_file`。

- [ ] **Step 1:** 写 `main.rs` 配置一致性失败测试（或在实现后补齐并验证能失败/通过）。
- [ ] **Step 2:** 实现参数解析与加载。
- [ ] **Step 3:** `cargo test --workspace 2>&1 | grep -E "^test result|FAILED|error\["`；重录 weak 场景 golden 摘要；确认 synthetic 不变。
- [ ] **Step 4:** `cargo build --release --workspace`；跑 `python3 scripts/run_multi_matches.py --seeds 1 2 --jobs 2 --speed 20 --level0 rookie --level1 weak` 与 weak 镜像小样本，检查无超时/异常终局、新手 Attack 覆盖全军；更新 README 与 HANDOFF。
