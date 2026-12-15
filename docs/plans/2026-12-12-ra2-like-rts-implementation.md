# 类红警 2 单机 RTS（show-me-your-ai）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用 Rust 交付 M0–M3 可玩切片：确定性权威引擎（20 Hz tick、定点状态、指令日志回放）+ 原生顶视客户端 + 进程外 Bot 协议（官方 Bot 与 Python 第三方 Bot），核心循环为矿车经济 → 生产 → 交战 → 击溃终局。

**Architecture:** Cargo workspace 三个核心 crate：`crates/protocol`（消息/定点/契约，JSON 整数协议）、`crates/engine`（唯一写世界的确定性模拟 + 指令日志 + 状态哈希）、`crates/bot_sdk` 与 `bots/*`（进程外 AI）。`crates/client` 只做薄渲染与输入，权威逻辑全在 engine。对局由无头宿主推进，回放只消费日志。

**Tech Stack:** Rust 2021 edition、serde/serde_json（NDJSON over TCP）、blake3（状态哈希）、macroquad（客户端 2D）、标准库线程（无异步运行时）。测试布局见 `docs/测试规约.md`。

**Spec:** `docs/superpowers/specs/2026-12-12-ra2-like-rts-design.md`（已批准，九次修订；下称「设计」） + `docs/测试规约.md`（测试真源，下称「规约」）。任务中的测试名与规约一一对应，**改规则先改规约测试再改实现**。

## Global Constraints

（每条任务隐含本节；值取自设计「留给 builder 的决定」，此处一次钉死）

- 权威状态**禁 f32/f64**；坐标 `Fixed(i64)`，1 格 = `COORD_SCALE = 1024`；生命 `hp_scale = 256`；资金整数（`money_scale = 1`）；百分比结算走 `mul_trunc` / `div_trunc`（向零截断，奇对称）。
- 定点溢出**一律饱和**（wrapping 废止），debug 构建 `debug_assert` 溢出事件。
- tick_hz = 20；N = 1（本 tick 收集的指令下 tick 生效）；人类宽限 `grace_ms = 10`；软超时 `soft_timeout_ticks = 24000`（默认可配）。
- 指令顺序：`player_id` 升序 → 席位内 `seq` 升序；同 `seq` 丢弃记空操作；上限 `cmd_cap_per_tick = 256`/tick/席位。
- 状态哈希 = blake3（规范化序列化全状态，含移动积分器余数/RNG/tick 序号；**不含**日志游标）；回归与回放**逐 tick** 全哈希。
- 协议 JSON 世界量一律整数且 ≤ 2^53；握手必带 `engine_version`、`ruleset_hash`、`map_hash`、`coord_scale`、`hp_scale`、`money_scale`、`tick_hz`、`slot`、`role`，不匹配拒连。
- 指令日志：追加写、头部元数据先落盘、逐 tick 校验码；**截断/错版本 → 拒绝加载**；回放只重放日志。
- 终局裁决只在 **tick 末稳定评估点**：双方各有席位败因 → 平局；单方败因 → 该方负；reason 细分 `resign > disconnect > rout > timeout`；`timeout` 仅在无任何席位败因时走计分；崩溃/投降永远不能赢。
- 电力：每 tick **步进前**结算；建造中实体不计供需；建成**下一 tick** 供电；低电惩罚下限 **1/4** 速（含建筑生产）。
- 矿车：`MineOre` 引擎自动；显式移动指令接管退出，「采矿」指令恢复（方案 A）。
- 测试禁 `HashMap`（用 `BTreeMap`/`BTreeSet`）；测试不依赖墙钟；不测客户端渲染；集成测试用内存指令流，不起真实 socket（协议契约测试走内存编解码；真实 TCP 仅冒烟）。
- 每个 Task 结束即 commit；CI 跑全部测试 + M0/M1/M2 回归套件，哈希不一致直接失败。

## Review Focus

（规约测试未直接覆盖、但最可能咬人的输入/失败模式；每条已折入对应任务的测试步骤）

1. **慢消费者背压**：client/Bot 读 socket 慢 → 引擎发送缓冲堆积阻塞模拟。期望：观察发送走有界队列，满则丢观察帧，**模拟永不阻塞**。→ Task 6 `test_slow_consumer_never_blocks_tick`。
2. **旁观/越权指令**：spectator 发指令、A 席位冒用 B 的 `player` 字段。期望：一律拒绝并记协议违规，不入世界。→ Task 6 `test_spectator_command_rejected`。
3. **JSON 大整数失真**：世界量 > 2^53 在 Python/JS 被静默舍入。期望：序列化即报错。→ Task 1 `test_protocol_ints_within_53_bits`。
4. **旧日志回放「尽力兼容」**：版本不匹配仍加载 → 静默错位。期望：拒绝加载并报 `VersionMismatch`。→ Task 5 `test_replay_version_mismatch_rejected`。
5. **人类宽限与日志归属**：宽限内指令记到错误 tick → 回放错位。期望：记**生效 tick**（当前 tick），晚到记空操作。→ Task 4 `test_grace_window_command_attributed_to_current_tick`。

---

## Task 1: Workspace 脚手架 + `crates/protocol` 核心类型与整数 JSON 契约

**Files:**
- Create: `Cargo.toml`（workspace）、`crates/protocol/Cargo.toml`、`crates/protocol/src/lib.rs`、`crates/protocol/src/types.rs`、`crates/protocol/src/serde_int.rs`
- Test: `crates/protocol/tests/serde_contract.rs`

**Interfaces:**
- Consumes: 无
- Produces（后续任务全部依赖，名字勿改）:
  - `pub type PlayerId = u8; pub type EntityId = u64; pub type ItemId = u32;`
  - `pub struct Fixed(pub i64);` `pub const COORD_SCALE: i64 = 1024; pub const HP_SCALE: i64 = 256; pub const MONEY_SCALE: i64 = 1;`
  - `pub struct GridPos { pub x: i32, pub y: i32 }`
  - `pub enum Role { Player, Spectator }`
  - `pub enum CommandKind { Move{to:GridPos}, Attack{target:EntityId}, Stop, Deploy, CancelDeploy, Build{item:ItemId}, Place{item:ItemId,at:GridPos}, Train{item:ItemId}, SetRally{at:GridPos}, Mine{target:Option<EntityId>}, Resign }`
  - `pub struct PlayerCommand { pub player: PlayerId, pub seq: u64, pub tick: u64, pub kind: CommandKind }`
  - `pub struct Handshake { pub engine_version: String, pub ruleset_hash: String, pub map_hash: String, pub coord_scale: u32, pub hp_scale: u32, pub money_scale: u32, pub tick_hz: u32, pub slot: PlayerId, pub role: Role }`
  - `pub struct Observation { pub tick: u64, pub you: PlayerId, pub entities: Vec<EntityView>, pub economy: EconomySummary }`（`EntityView`/`EconomySummary` 本任务先定空壳字段：`EntityView{id:EntityId, owner:PlayerId, kind:u32, pos_x:i64, pos_y:i64, hp:i64}`、`EconomySummary{ funds:i64, power_supply:i64, power_demand:i64 }`）
  - JSON 线格式：NDJSON（每行一个 JSON 对象、UTF-8）。

- [ ] **Step 1: 写失败测试**（`crates/protocol/tests/serde_contract.rs`）

```rust
// 规约 M0-PROTO 1/3/5
#[test] fn test_json_reject_float_values()      // Observation/Command JSON 含 1.5 → Err
#[test] fn test_message_roundtrip_all_core_types() // 每个消息类型 serde_json::to_string → from_str == 原值
#[test] fn test_protocol_ints_within_53_bits()  // 世界量 i64 > 2^53 序列化 → Err；2^53-1 通过
```
断言用规约值：浮点 `1.5` 必须 `Err`；`2^53` **通过**、`2^53 + 1` 必须 `Err`（精度边界 `|v| ≤ 2^53`）。

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p protocol` → FAIL（crate 不存在/类型未定义）

- [ ] **Step 3: 实现**（`crates/protocol/src/types.rs` + `serde_int.rs`）

按上列 Produces 定义全部类型；`serde_int.rs` 提供 `mod strict_int`：反序列化拒绝非整数 JSON number（`Deserializer` 里 `visit_f64` 直接 `Err`），序列化对 > 2^53 的 `i64`/`u64` 报 `Err`。所有消息 `#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]`。

- [ ] **Step 4: 运行确认通过** Run: `cargo test -p protocol` → PASS
- [ ] **Step 5: Commit** `git add Cargo.toml crates/protocol && git commit -m "feat(protocol): 核心消息类型与整数 JSON 契约"`

## Task 2: 定点算术 `Fixed`（trunc 舍入 / 饱和溢出）

**Files:**
- Create: `crates/protocol/src/fixed.rs`
- Test: `crates/engine/tests/unit/deterministic.rs`（先建 `crates/engine` 骨架 + 该测试文件）

**Interfaces:**
- Consumes: `Fixed`（Task 1）
- Produces:
  - `impl Fixed { pub fn from_int(v: i64) -> Fixed; pub fn to_int(self) -> i64; pub fn add_sat(self, o: Fixed) -> Fixed; pub fn sub_sat(self, o: Fixed) -> Fixed; pub fn mul_trunc(self, o: Fixed) -> Fixed; pub fn div_trunc(self, o: Fixed) -> Fixed; pub fn mul_pct_trunc(self, milli: i64) -> Fixed }`（`mul_pct_trunc`：千分比乘法，`self.0 * milli / 1000` 向零截断）
  - 溢出走 `i64::saturating_*`，每次饱和触发 `debug_assert!(false, "fixed overflow")` 的等价断言点（实现里用 `#[cfg(debug_assertions)]` 检测）。

- [ ] **Step 1: 写失败测试**

```rust
// 规约 M0-UNIT 1/5
#[test] fn test_trunc_symmetric()               // trunc(-3/2) == -trunc(3/2) == ±1；mul_pct_trunc 同规
#[test] fn test_overflow_saturating_no_wraparound() // i64::MAX 加 1 == i64::MAX（饱和）；debug 断言位被触发
```

- [ ] **Step 2: 运行** `cargo test -p engine trunc` → FAIL
- [ ] **Step 3: 实现** `crates/protocol/src/fixed.rs`（签名见 Produces；乘除注意先 `i128` 中间值再饱和回 `i64`，仍向零截断。**注意**：`tests/` 子目录不会被 cargo 自动发现，`crates/engine/Cargo.toml` 需为 `tests/unit/deterministic.rs` 等每个测试文件声明 `[[test]] name+path`，规约中全部测试文件同此）
- [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(protocol): 定点算术 trunc/饱和"`

## Task 3: `WorldState`、稳定容器与状态哈希

**Files:**
- Create: `crates/engine/src/state.rs`、`crates/engine/src/hash.rs`、`crates/engine/src/rng.rs`
- Test: `crates/engine/tests/unit/deterministic.rs`（追加）

**Interfaces:**
- Consumes: `Fixed`（Task 2）
- Produces:
  - `pub struct RngState(pub u64)`（xorshift64*：`fn next(&mut self) -> u64`）
  - `pub struct MoveIntegrator { pub path_param: u64, pub remainder: Fixed }`
  - `pub struct Entity { pub id: EntityId, pub owner: PlayerId, pub kind: u32, pub pos_x: Fixed, pub pos_y: Fixed, pub hp: i64, pub move_int: MoveIntegrator, pub order: Option<CommandKind> }`
  - `pub struct WorldState { pub tick: u64, pub rng: RngState, pub players: BTreeMap<PlayerId, PlayerState>, pub entities: BTreeMap<EntityId, Entity>, pub map: MapState }`（`PlayerState`/`MapState` 本任务最小字段：资金 `funds: i64`、格子 `cells: Vec<u8>`）
  - `pub fn hash_state(state: &WorldState) -> [u8; 32]`（blake3；规范化序列化：实体按 `EntityId` 排序、BTreeMap 序、**不序列化日志游标**）

- [ ] **Step 1: 写失败测试**

```rust
// 规约 M0-UNIT 3/4/6
#[test] fn test_hash_changes_on_any_authoritative_field() // 逐字段扰动（tick/rng/funds/pos/hp/path_param）→ 哈希必变
#[test] fn test_integrator_remainder_in_state_hash()      // 只改 move_int.remainder → 哈希变
#[test] fn test_log_cursor_not_in_world_hash()            // 哈希输入不含游标（结构上不接受该参数，编译期即证）
#[test] fn test_forbid_float_in_authoritative_state()     // 类型里无 f32/f64（宏/编译断言）
```

- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（签名见 Produces；哈希先 `bincode` 或手写 `Vec<u8>` 规范化后 `blake3::hash`）
- [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(engine): WorldState 与确定性状态哈希"`

## Task 4: Tick 循环与指令入队（排序 / 上限 / 宽限）

**Files:**
- Create: `crates/engine/src/engine.rs`、`crates/engine/src/intake.rs`
- Test: `crates/engine/tests/integration/tick_loop.rs`

**Interfaces:**
- Consumes: Task 3 全部
- Produces:
  - `pub struct EngineConfig { pub tick_hz: u32, pub grace_ms: u64, pub cmd_cap_per_tick: u32, pub soft_timeout_ticks: u64 }`（默认 `20, 10, 256, 24000`）
  - `pub struct Engine { /* world, cfg, pending: BTreeMap<(PlayerId,u64), PlayerCommand> */ }`
  - `impl Engine { pub fn new(cfg: EngineConfig, seed: u64, map: MapState, rules: Ruleset) -> Result<Engine, InitError>; pub fn submit(&mut self, cmd: PlayerCommand) -> Result<(), SubmitError>; pub fn step(&mut self); pub fn state_hash(&self) -> [u8; 32] }`
  - `step()` 顺序（写死）：① 应用「已生效 tick」的排队指令（`player_id` → `seq` 排序，超 cap 丢弃记空操作）→ ② 电力结算 → ③ 模拟步进 → ④ 终局评估（Task 17 填充，先留 `verdict::evaluate` 调用点）。
  - `SubmitError::{ TooLate, OverCap, DuplicateSeq, WrongRole }`；宽限判定以**引擎入队时刻**相对 tick 截止计（注入可控时钟：`fn inject_now(&mut self, ms: u64)` 供测试，禁止真实墙钟）。

- [ ] **Step 1: 写失败测试**

```rust
// 规约 M0-REGRESSION 5/7 + Review Focus 5
#[test] fn test_same_tick_multi_command_stable_sort()      // 乱序 submit 同 tick 多指令 → step 后世界与按序输入完全一致（哈希相等）
#[test] fn test_command_cap_per_tick_drops_excess()        // 第 257 条 → Err(OverCap)/丢弃记空操作，step 不受影响
#[test] fn test_grace_window_command_attributed_to_current_tick() // 截止后 5ms（<10ms）到达 → 记入当前 tick；20ms → 空操作
```

- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（签名见 Produces；排序用 `BTreeMap<(PlayerId, u64), _>`；宽限用 `inject_now` 测试钩子）
- [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(engine): tick 循环与指令入队排序/上限/宽限"`

## Task 5: 指令日志与回放（元数据 / 校验码 / 拒绝截断与错版本）

**Files:**
- Create: `crates/engine/src/log.rs`
- Test: `crates/engine/tests/regression/m0_smoke.rs`

**Interfaces:**
- Consumes: Task 4 `Engine`
- Produces:
  - `pub struct LogMeta { pub seed: u64, pub engine_version: String, pub ruleset_hash: String, pub map_hash: String, pub tick_hz: u32, pub coord_scale: u32, pub unit_table_version: u32 }`
  - `pub enum LogError { Truncated, VersionMismatch, MissingField(&'static str), ChecksumMismatch, Io(std::io::Error) }`
  - `impl CommandLog { pub fn create(path:&Path, meta:&LogMeta) -> io::Result<CommandLog>; pub fn append_tick(&mut self, tick:u64, cmds:&[PlayerCommand]) -> io::Result<()>; pub fn open(path:&Path, expect:&LogMeta) -> Result<CommandLog, LogError>; pub fn ticks(&self) -> Vec<Result<(u64, Vec<PlayerCommand>), LogError>> }`
  - 文件格式：头部一行 JSON meta → 每 tick 一行 `{"t":..,"cmds":[..],"crc":..}`（crc 为该行内容校验码）。
  - 回放函数：`pub fn replay(log:&CommandLog, cfg:&EngineConfig) -> Result<Vec<[u8;32]>, LogError>` — 逐 tick 哈希序列（供回归比对）。

- [ ] **Step 1: 写失败测试**

```rust
// 规约 M0-REGRESSION 1/2/3/4/6
#[test] fn test_m0_log_header_contains_all_meta()          // 缺任一字段 → LogError::MissingField
#[test] fn test_log_truncated_replay_reject()              // 截掉尾部 3 行 → open/重放返回 Err(Truncated)，不产生任何哈希
#[test] fn test_replay_version_mismatch_rejected()         // 篡改 engine_version → Err(VersionMismatch)
#[test] fn test_m0_two_run_identical_seed_empty_commands() // 同 seed 两跑，逐 tick state_hash 全等
#[test] fn test_m0_replay_empty_log_yield_same_hash()      // 空操作日志回放哈希 == 原局
```

- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（签名见 Produces；追加写 `writeln!` + `flush`，crc 用 blake3 前 8 字节）
- [ ] **Step 4: 运行** → PASS（M0 确定性三件套骨架此时全绿）
- [ ] **Step 5: Commit** `git commit -m "feat(engine): 指令日志/回放与完整性拒绝"`

## Task 6: 握手、角色权限与慢消费者保护

**Files:**
- Create: `crates/protocol/src/session.rs`、`crates/engine/src/session.rs`
- Test: `crates/protocol/tests/handshake.rs`、`crates/engine/tests/integration/tick_loop.rs`（追加）

**Interfaces:**
- Consumes: Task 1 `Handshake`、Task 4 `Engine`
- Produces:
  - `pub fn verify_handshake(local:&Handshake, remote:&Handshake) -> Result<(), HandshakeError>`（逐字段比对；`HandshakeError::{VersionMismatch, MapMismatch, ScaleMismatch, RoleDenied}`）
  - `pub struct Session { pub role: Role, pub slot: PlayerId }`；`Engine::submit` 校验 `cmd.player == session.slot` 且 `role == Player`（旁观一律 `SubmitError::WrongRole`）
  - 有界观察队列：`pub fn push_observation(&self, q:&ObsQueue, obs:Observation) -> bool`（满则丢帧返回 false，**不阻塞**）

- [ ] **Step 1: 写失败测试**

```rust
// 规约 M0-PROTO 2/4 + Review Focus 1/2
#[test] fn test_handshake_metadata_hash_check()   // ruleset_hash 不符 → HandshakeError
#[test] fn test_handshake_carries_scale_fields()  // 缺 coord_scale → Err；scale 字段参与 ruleset_hash 计算
#[test] fn test_spectator_command_rejected()      // Spectator submit → Err(WrongRole)；A 席位冒用 B → Err
#[test] fn test_slow_consumer_never_blocks_tick() // 不消费 obs 队列 1000 tick → step 总耗时线性、无死锁（计步完成）
```

- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（签名见 Produces）
- [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(protocol,engine): 握手校验/角色权限/观察背压"`

## Task 7: 无头宿主与 echo 示例 Bot（M0 验收闸）

**Files:**
- Create: `crates/engine/src/bin/headless.rs`、`crates/bot_sdk/src/lib.rs`、`crates/bot_sdk/src/bin/echo_bot.rs`、`bots/examples/rust_echo/`
- Test: `crates/engine/tests/integration/tick_loop.rs`（追加冒烟）

**Interfaces:**
- Consumes: Task 4/5/6
- Produces:
  - `bot_sdk`：`pub fn connect(addr:&str, hs:&Handshake) -> Result<Connection, BotError>`；`impl Connection { pub fn recv_obs(&mut self) -> Result<Observation,BotError>; pub fn send(&mut self, cmd:PlayerCommand) -> Result<(),BotError> }`（内存版 `connect_memory(&Engine)` 供集成测试）
  - headless 二进制：`--seed --map --log out.ndjson`，跑 N tick 后打印终局（M0 阶段打印 `end_state: none`）。

- [ ] **Step 1: 写失败测试** `#[test] fn test_m0_headless_engine_echo()` — headless 起 2 个内存 echo Bot 跑 200 tick，日志落盘且 `replay` 哈希一致
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（签名见 Produces）
- [ ] **Step 4: 运行** → PASS。**M0 验收**：`cargo test` 全绿 + 三件套（两跑一致/重放一致/覆盖单测）通过。✅ 检查点
- [ ] **Step 5: Commit** `git commit -m "feat: M0 无头宿主与 echo Bot"`

## Task 8: 地图、放置校验与初始实体校验

**Files:**
- Create: `crates/engine/src/map.rs`、`data/maps/duel_64.toml`、`data/factions/first.toml`、`crates/engine/src/ruleset.rs`
- Test: `crates/engine/tests/unit/map.rs`

**Interfaces:**
- Consumes: Task 3 `MapState`
- Produces:
  - `pub struct MapData { pub w: u32, pub h: u32, pub walk: Vec<u8>, pub build: Vec<u8>, pub ore: Vec<u32>, pub initial: Vec<InitialEntity> }`（64×64）
  - `pub fn validate_map(map:&MapData, rules:&Ruleset) -> Result<(), MapError>`（`MapError::{ExtraDeployableFactory, OutOfBounds, BlockedCell, ...}`；第一版每席位 `CanDeploy→建造厂` 类初始实体 ≤ 1）
  - `pub fn can_place(map:&MapData, world:&WorldState, item:ItemId, at:GridPos) -> Result<Footprint, PlaceError>`（多格占地、地形、与实体碰撞）
  - `pub struct Ruleset { /* ItemId → {footprint, hp, cost, power, can_deploy, weapon, ...} */ }`（TOML 加载 `data/factions/first.toml`）

- [ ] **Step 1: 写失败测试**（规约 M1-UNIT map 1/2）`test_building_placement_multi_cell_collision`、`test_map_initial_entity_validation_no_extra_deployable_factory`（第二个 MCV → `Err(ExtraDeployableFactory)`）
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（签名见 Produces）
- [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(engine): 地图/放置/初始实体校验"`

## Task 9: MCV 部署状态机（原子转移表）

**Files:**
- Create: `crates/engine/src/deploy.rs`
- Test: `crates/engine/tests/unit/mcv_state.rs`

**Interfaces:**
- Consumes: Task 3/8
- Produces:
  - `pub enum DeployState { McvMobile, BuildingUnderConstruction { progress: u32 }, BuildingComplete }`（`Entity.deploy: DeployState`）
  - `pub fn apply_deploy(world:&mut WorldState, id:EntityId) -> Result<(),CmdError>`；`pub fn apply_cancel_deploy(...)`；转移严格按设计转移表：部署生效（tick 边界）→ 在建（带血量/进度）；取消 → 回 `McvMobile` 带当前血量；血量 ≤ 0 → 实体消失（**不生成 MCV**）；完成态无回退边。

- [ ] **Step 1: 写失败测试**（规约 M1-UNIT mcv 1/4）：`test_mcv_deploy_transition_atomically`、`test_under_construction_cancel_return_mobile_mcv`、`test_under_construction_destroyed_disappear_no_mcv`、`test_complete_building_no_revert_to_mcv`
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（签名见 Produces；状态只在 `step()` 的指令应用阶段变更）
- [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(engine): MCV 部署原子状态机"`

## Task 10: 矿车 `MineOre` 自动行为与干预边界

**Files:**
- Create: `crates/engine/src/economy/mining.rs`
- Test: `crates/engine/tests/unit/mine_ore.rs`

**Interfaces:**
- Consumes: Task 9
- Produces:
  - `pub fn tick_miners(world:&mut WorldState, rules:&Ruleset)`：自动就近寻矿 → 满载返精炼 → 卸货 `funds +=` → 回矿；矿脉储量递减（数据驱动，不再生）。
  - 干预边界（方案 A）：`Move` 指令作用于矿车 → 清除 `MineOre` 自动状态（`miner_override = true`）；`Mine` 指令 → 恢复；`Stop` 同 `Move`。

- [ ] **Step 1: 写失败测试**（规约 M1-UNIT mine 1/3 + 附录用例 12）：`test_miner_auto_mine_when_no_override`、`test_miner_explicit_move_command_override_auto_mine`、`test_miner_resume_auto_mine_after_mine_command`
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（签名见 Produces）
- [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(engine): 矿车自动采集与干预边界"`

## Task 11: 电力最小闭环

**Files:**
- Create: `crates/engine/src/economy/power.rs`
- Test: `crates/engine/tests/unit/economy_power.rs`

**Interfaces:**
- Consumes: Task 8 `Ruleset`（`power: i64` 字段）
- Produces:
  - `pub fn settle_power(world:&mut WorldState, rules:&Ruleset) -> BTreeMap<PlayerId, PowerState>`（每 tick **步进前**调用、**按席位**结算；建造中实体不计供需；建成下一 tick 计入供给）
  - `pub struct PowerState { pub supply: i64, pub demand: i64 }`；`pub fn production_speed_permille(p:&PowerState, rules:&Ruleset) -> i64`（充足 1000；不足按缺口降档，**下限 = `Ruleset.low_power_floor_permille`（默认 250，入 ruleset_hash）**，含建筑生产）

- [ ] **Step 1: 写失败测试**（规约 M1-UNIT power 1/3 + 附录用例 5/6/7）：`test_power_building_under_construction_no_consume_no_provide`、`test_low_power_non_zero_floor`、`test_power_settle_before_tick_step`
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（签名见 Produces）
- [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(engine): 电力结算与低电非零下限"`

## Task 12: 生产队列与建筑被毁退款

**Files:**
- Create: `crates/engine/src/economy/production.rs`
- Test: `crates/engine/tests/unit/production.rs`、`crates/engine/tests/integration/tick_loop.rs`（追加）

**Interfaces:**
- Consumes: Task 8–11
- Produces:
  - `pub fn tick_production(world:&mut WorldState, rules:&Ruleset, power:&BTreeMap<PlayerId, PowerState>)`（队列推进按 `production_speed_permille`（**按席位**取 power）；完成出兵至集结点；普通建筑走「队列产出 → 完成未放置 → 放置即完成」，放置生效的建筑下一 tick 计入电力）
  - `pub fn on_building_destroyed(world:&mut WorldState, id:EntityId, rules:&Ruleset)`：队列取消、**按剩余进度比例退款** `refund = cost * remaining_progress / total`（trunc）。
  - 完成但未放置建筑：`pending_placement: Vec<(PlayerId, ItemId)>`——**不是建造手段**（Task 16 判定用）。

- [ ] **Step 1: 写失败测试**：`test_production_building_destroyed_queue_refund_by_progress`（规约 M1 production 1）、`test_production_queue_honor_low_power_penalty_with_floor`（规约 M1-INT 2）
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（签名见 Produces）
- [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(engine): 生产队列/低电调制/被毁退款"`

## Task 13: M1 经济闭环集成与经济回归

**Files:**
- Test: `crates/engine/tests/integration/tick_loop.rs`（追加）、`crates/engine/tests/regression/m1_economic.rs`

**Interfaces:**
- Consumes: Task 8–12；Produces: 无新 API（集成缝合）

- [ ] **Step 1: 写失败测试**：`test_mcv_deploy_mine_ore_refinery_economic_loop`（部署→造精炼→出矿车→资金上涨）、`test_m1_replay_economic_log`（经济日志两跑 + 回放逐 tick 哈希全等，**不再允许空日志**）
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（补缝合逻辑；数据表 `data/factions/first.toml` 填齐 MCV/电厂/精炼/矿车/兵营/车厂条目。**Task 10 审查移交的必办项**：① `PlayerCommand` 实体寻址定案（`Mine{target}` 语义一并定）并接线 `apply_command` 派发；② `apply_miner_order` 接入管线；③ 地图初始实体与出兵创建 `Entity` 一律走 `initial_miner_state` 建立 `miner: Some ⟺ mine_ore` 不变量——不接线则干预边界在成品里静默失效）
- [ ] **Step 4: 运行** → PASS。**M1 验收**：设计「成功标准 1」上半程（部署→采矿→造建筑）可由引擎脚本跑通。✅ 检查点
- [ ] **Step 5: Commit** `git commit -m "test: M1 经济闭环集成与回归"`

## Task 14: 寻路与移动积分器

**Files:**
- Create: `crates/engine/src/move_/path.rs`、`crates/engine/src/move_/integrator.rs`
- Test: `crates/engine/tests/unit/deterministic.rs`（追加）

**Interfaces:**
- Consumes: Task 2/3
- Produces:
  - `pub fn find_path(map:&MapState, from:GridPos, to:GridPos) -> Option<Vec<GridPos>>`（网格 A*；代价整数；邻居展开固定 8 序；等代价 tie-break：先方向枚举序、再最小 `EntityId`——**禁浮点启发式**）
  - `pub fn step_movement(world:&mut WorldState)`：`pos += mul_trunc(speed, dt)` 的余数进 `MoveIntegrator.remainder`（小速度不吞零）；跨格判定 = `pos.0 / COORD_SCALE` 变化（同一谓词同一 tick）。

- [ ] **Step 1: 写失败测试**：`test_deterministic_pathfinding_tie_break`（对称多解地图 100 次调用路径全等）、`test_move_integrator_cross_grid_deterministic`（0.5 格/tick 速度 10 tick 后恰 5 格，含边界 tick）
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（签名见 Produces）
- [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(engine): 确定性寻路与移动积分器"`

## Task 15: 战斗与伤害定点结算

**Files:**
- Create: `crates/engine/src/combat.rs`
- Test: `crates/engine/tests/unit/deterministic.rs`（追加）

**Interfaces:**
- Consumes: Task 12（攻击目标选择用 `entities`）
- Produces: `pub fn tick_combat(world:&mut WorldState, rules:&Ruleset)`（射程/冷却/伤害表；护甲减伤 `damage * armor_permille / 1000` trunc；死亡实体移除并触发 `on_building_destroyed`）

- [ ] **Step 1: 写失败测试** `test_damage_fixed_point_trunc_rounding`（armor=750‰、damage=3 → 2；负向同规）
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现** → [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(engine): 战斗与定点伤害"`

## Task 16: 击溃判定（建造手段枚举）

**Files:**
- Create: `crates/engine/src/verdict/rout.rs`
- Test: `crates/engine/tests/unit/rout_judge.rs`

**Interfaces:**
- Consumes: Task 9/12
- Produces: `pub fn has_build_means(world:&WorldState, rules:&Ruleset, player:PlayerId) -> bool`（三参——`rules` 供查 `build_method()`，Task 16 实现口径）——否决项三条：存在建造厂（在建/完成）/ 存在可机动基地车 / 队列与数据仍有重建路径；`pending_placement` 与残兵**不**否决；数据/地图加载期校验复用同一「建造手段枚举」。

- [ ] **Step 1: 写失败测试**（规约 rout 1/4 + 附录用例 1）：`test_rout_check_includes_under_construction_factory`、`test_rout_no_factory_no_mcv_no_queue_trigger_rout`、`test_rout_surviving_units_do_not_prevent_rout`、`test_unplaced_completed_building_does_not_veto_rout`
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现** → [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(engine): 击溃判定与建造手段枚举"`

## Task 17: 终局裁决（唯一权威规则集）

**Files:**
- Create: `crates/engine/src/verdict/mod.rs`（含 `rout.rs`）、`crates/engine/src/verdict/decision_table.rs`
- Test: `crates/engine/tests/unit/final_verdict.rs`

**Interfaces:**
- Consumes: Task 16
- Produces:
  - `pub enum Reason { Rout, Timeout, Resign, Disconnect }` `pub enum Verdict { Win, Lose, Draw }` `pub enum Outcome { Winner(PlayerId), Draw }`
  - `pub struct PlayerResult { pub verdict: Verdict, pub reason: Reason }` `pub struct EndState { pub outcome: Outcome, pub detail: BTreeMap<PlayerId, PlayerResult> }`
  - `pub fn evaluate(world:&WorldState, resigned:&BTreeSet<PlayerId>, disconnected:&BTreeSet<PlayerId>) -> Option<EndState>`——**决策表单点实现**（唯一评估点、双败平局、timeout 仅无席位败因时计分、reason 只细分）。软超时计分 `fn timeout_score(world:&WorldState, p:PlayerId) -> (u32,i64,i64)`（存活建造厂 > 陆军总价值 > 资金，字典序）。
  - `impl Engine { pub fn end_state(&self) -> Option<&EndState> }`（`step()` 末调用 `evaluate` 并缓存；`resigned`/`disconnected` 集合由 `submit(Resign)` 与 Session 断开事件维护）。

- [ ] **Step 1: 写失败测试**（规约 final_verdict 1/10 + 附录用例 3/4/5）：`test_rout_does_not_trigger_mid_tick_only_post_tick_evaluation`、`test_same_tick_a_rout_b_resign_draw`、`test_same_tick_a_rout_b_disconnect_draw`、`test_both_side_rout_same_tick_draw`、`test_a_resign_b_disconnect_same_tick_draw`、`test_timeout_only_when_no_side_defeat`、`test_timeout_no_defeat_sides_apply_score`、`test_reason_priority_only_label_not_verdict`、`test_engine_crash_is_not_player_disconnect`、`test_timeout_never_pairs_into_draw`
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（签名见 Produces；决策表用枚举匹配穷举，`match` 穷尽使新增 reason 编译期提醒）
- [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(engine): 终局裁决决策表"`

## Task 18: 观察过滤与经济摘要

**Files:**
- Create: `crates/engine/src/observe.rs`
- Test: `crates/engine/tests/integration/endgame_cases.rs`（先建）内 `observe` 模块

**Interfaces:**
- Consumes: Task 1 `Observation`/`EntityView`/`EconomySummary`、Task 6 `push_observation`
- Produces: `pub fn build_observation(world:&WorldState, viewer:PlayerId, role:Role, vision:&VisionState) -> Observation`（并接入 `impl Engine { pub fn observation(&self, viewer:PlayerId, role:Role) -> Observation }`）——参赛席位只含可见实体 + 己方经济摘要（**永不**含敌方资金/产量）；Spectator 全图 + 全部经济；**不含任何小地图/空间聚合字段**。

- [ ] **Step 1: 写失败测试**：`test_observation_filter_enemy_economic_hidden`、`test_observation_contains_no_spatial_aggregation`
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现** → [ ] **Step 4: 运行** → PASS
- [ ] **Step 5: Commit** `git commit -m "feat(engine): 观察过滤与经济摘要"`

## Task 19: M2 对战集成与战斗回归

**Files:**
- Test: `crates/engine/tests/integration/battle_cases.rs`、`crates/engine/tests/integration/endgame_cases.rs`、`crates/engine/tests/regression/m2_combat_endgame.rs`

**Interfaces:**
- Consumes: Task 14–18；Produces: 无新 API

- [ ] **Step 1: 写失败测试**：`test_full_combat_rout_endgame_scenario`、`test_disconnect_in_middle_game_produce_disconnect_reason`、`test_m2_replay_combat_log`（对战日志两跑 + 回放逐 tick 哈希全等，**必须含移动/交战**）
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现**（补集成缝合）→ [ ] **Step 4: 运行** → PASS。**M2 验收**：附录 12 条用例全部有对应测试且绿。✅ 检查点
- [ ] **Step 5: Commit** `git commit -m "test: M2 对战/终局回归"`

## Task 20: 原生客户端薄渲染（手动验收）

**Files:**
- Create: `crates/client/src/main.rs`、`crates/client/src/render.rs`、`crates/client/src/input.rs`

**Interfaces:**
- Consumes: `bot_sdk` 连接层（复用）；Produces: 可执行 `client`（框选/编队/移动攻击/放置预览/生产队列/部署/小地图）

- [ ] **Step 1: 实现薄渲染**（macroquad；**零模拟逻辑**：预测只改渲染层，状态全来自引擎回包；小地图由 Observation 实体本地绘制）
- [ ] **Step 2: 手动验收清单**（无自动化测试，逐项过）：基地车部署 → 采矿 → 造兵营/车厂 → 出兵 → 框选编队 → 交战；放置非法格有红色预览拒绝；生产队列可见；双 Bot 局可开上帝旁观且**无法发指令**。
- [ ] **Step 3: Commit** `git commit -m "feat(client): 顶视薄渲染与操作"`

## Task 21: 官方 Bot 与 Python 示例 Bot

**Files:**
- Create: `bots/official/src/main.rs`、`bots/examples/python_miner/main.py`、`bots/examples/python_miner/README.md`

**Interfaces:**
- Consumes: `bot_sdk`（官方）/ NDJSON 协议（Python 标准库 socket + json）
- Produces: 官方 Bot「能采能造能推」弱水平；Python Bot：握手 + 读 Observation + 发 `Train/Mine/Move/Attack`（**手写 scale 解码**，验证数值语义契约）。

- [ ] **Step 1: 写失败测试**（内存模拟第三方 Bot）`test_third_party_bot_follows_public_observation_api`——Bot 只经公开 API 收发，行为受同一校验（非法指令被拒）
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现** 两个 Bot + README（连接步骤写清）→ [ ] **Step 4: 运行** 测试 PASS；**手动验收**：真实 Python 进程连引擎对战官方 Bot 一局（成功标准 3）。✅ 检查点
- [ ] **Step 5: Commit** `git commit -m "feat(bots): 官方 AI 与 Python 示例"`

## Task 22: M3 无头双 Bot 对战与收尾验收

**Files:**
- Create: `scripts/run_bot_match.sh`（或 `cargo run -p engine --bin headless -- --bots official,python`）
- Test: `crates/engine/tests/integration/endgame_cases.rs`（追加）

**Interfaces:**
- Consumes: Task 19–21；Produces: 一键无头对局

- [ ] **Step 1: 写失败测试**：`test_headless_bot_vs_official_bot_completes_with_valid_endstate`（终局 ∈ win/lose/draw、reason 合法、无死循环）、`test_bot_late_command_dropped_not_block_tick`（过期指令丢弃、tick 照常推进）
- [ ] **Step 2: 运行** → FAIL
- [ ] **Step 3: 实现** → [ ] **Step 4: 运行** → PASS。**M3/第一版总验收**：设计「成功标准 1–7」逐条过（7 = 地图矿量支撑一局，脚本跑空矿地图计时验证）；CI 配置：全部测试 + M0/M1/M2 回归，哈希不一致阻断。✅ 检查点
- [ ] **Step 5: Commit** `git commit -m "feat: M3 无头双 Bot 对战与第一版验收"`

---

## 明确不做（本计划范围外）

- M4 Web/WASM 壳、斜视客户端、第二阵营内容、真雾战表现、delta Observation 实现（仅 schema 预留字段）、Bot 资源沙箱。对应测试在规约「债务相关测试」标 `#[ignore]`。
- 每个 Task 的 commit 均为本地 commit；不开 PR、不 push（用户要求时再做）。
