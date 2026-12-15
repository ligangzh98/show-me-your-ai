# 多席位（2–5）与 1v4 团队模式 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把第一版的 1v1 对局升级为「最多 5 席（1 真人 + 4 AI）」：自由混战每席一队，1v4 是 4 个结盟 AI 对真人；逐席位淘汰、最后一队获胜；启动器、客户端、官方 AI 与回放全链路支持。

**Architecture:** 队伍是**比赛配置**（`TeamAssignment`），经 `Engine` 构造参数、握手与日志头传递，不写入 `WorldState`、不进状态哈希。终局裁决从「两席决策表」升级为「每 tick 逐席位淘汰 + 队伍存活判定」；战斗只把 `owner` 比较换成 `teams.same_team` 判定。客户端与启动器只消费协议里新增的 `teams` / `allies` / `alive_players` / `eliminated` 字段。

**Tech Stack:** Rust 2021、serde/serde_json（NDJSON over TCP）、blake3、macroquad；测试沿用 `docs/测试规约.md` 的分层与命名。

**Spec:** `docs/superpowers/specs/2026-12-14-multi-seat-design.md`（已批准）。本计划与 spec 冲突时以 spec 为准；spec 未写死的实现细节以本计划为准。

## Global Constraints

（每条任务隐含本节；值取自 spec，禁止随手改）

- **席位数 2–5**，席位号连续 `0..N-1`；`protocol::MAX_SEATS = 5`。
- 模式预设（启动器生成）：
  - `1v1`：`seats=2`、`teams=[0,1]`、真人席位 **1**、AI 席位 0（与现状完全一致）。
  - `FFA`：`seats=5`、`teams=[0,1,2,3,4]`、真人席位 0、AI 席位 1..4。
  - `1v4`：`seats=5`、`teams=[0,1,1,1,1]`、真人席位 0（地图中心）、AI 席位 1..4。
- 队伍整局固定；配置进 `Handshake.teams` 与 `LogMeta.teams`；**不进 `WorldState`、不升世界哈希域**。`EngineConfig` 保持 `Copy`。
- **淘汰以席位为单位**：席位有败因（`resign > disconnect > rout`）即出局；**若出局后仍有 ≥2 队存活（对局继续）**，在出局 tick 按 `EntityId` 升序销毁其全部实体、清空其队列/待放置；**若出局直接终局（存活队 ≤1），不销毁实体、不清队列**（保持 1v1 终局世界状态与现状一致）。**指令闸门只在 ≥3 席世界生效**（2 席出局即终局，且既有战斗夹具依赖终局后继续 step；实际对局无差异）。队伍存活 ⟺ 队内至少一席未出局。
- 终局：存活队伍恰好 1 → 该队胜（`Outcome::Winner(胜队最小**存活**席位号)`）；0 → `Draw`；≥2 → 继续。最后一批出局席位记 `draw`，更早出局者保持 `lose`。胜队存活席位 `win` + 最后一次席位出局的 reason；失败席位记自己的败因首项。
- 软超时：仅当本 tick **没有任何席位出局**且 `world.tick >= soft_timeout_ticks`、存活队伍 ≥ 2 时，在存活队伍间计分（队内存活席位 `timeout_score` 逐分量饱和求和，字典序）；最高分并列 → 并列队伍 `draw`，其余 `lose`。
- 1v1（2 席）行为、回放、哈希口径必须与现状逐字节一致。
- 观察新增 `allies` / `alive_players` / `eliminated`，**宿主总是序列化这三个键**；参赛观察仍不含敌方经济。
- 地图：128×128、5 席（中心 + 四个方向中点附近），**不做对称复制**；公平性靠 15×15 净区、每席一块等量矿、两两连通；`MAPGEN_VERSION = 2`。
- 版本：`engine` 0.24.0、`protocol` 0.11.0、`LOG_FORMAT = 3`；握手/日志头不匹配即拒。
- 确定性红线不变：整数/定点、`BTreeMap`/`BTreeSet`、无浮点进世界、无墙钟。
- **本项目规则：未获用户明确许可前不执行 Commit 步骤**；任务完成即停下汇报（有许可时再按步骤提交）。

## Review Focus

（spec 隐含、但很容易被实现漏掉的失败模式；每条已折入对应任务的测试）

1. **出局席位变成僵尸军队**：基地被拆后残余实体仍在场开火 → 代理胜负/悬空引用。期望：**对局继续时**出局 tick 全量销毁、`attack_target` 清理、队列清空；终局 tick 保留实体（1v1 终局状态不变）。→ Task 3/4 `test_elimination_destroys_seat_entities_when_match_continues`、`test_eliminated_seat_commands_ignored`、`test_terminal_elimination_keeps_entities`。
2. **最后一轮同时出局被判成某一方胜**：应无胜者。期望：0 队存活 → `Draw`，本批 `draw`、更早出局 `lose`。→ Task 3 `test_simultaneous_final_seats_draw`。
3. **中期出局后超时失效**：只剩 2 队僵持时永远不终局。期望：存活队伍间照常计分。→ Task 3 `test_timeout_after_earlier_elimination`。
4. **队友被自动索敌/被攻击指令命中**：1v4 的 AI 互相开火。期望：自动索敌排除同队、`Attack` 打队友静默无效。→ Task 2 `test_ally_is_not_auto_acquired`、`test_attack_order_on_ally_is_ignored`。
5. **旧客户端/新宿主字段歧义**：`alive_players` 缺失被当成「已出局」立即判负。期望：宿主恒序列化三个字段，且握手版本门禁挡住旧宿主；回放校验 `teams`。→ Task 1 `test_observation_new_fields_always_serialized`、Task 7 `test_replay_rejects_teams_mismatch`。

---

## File Structure

**新建**

- `crates/engine/src/teams.rs` —— `TeamAssignment` / `TeamError`（席位→队伍映射、CSV 解析、盟友查询）。
- `crates/engine/src/verdict/update.rs` —— N 席逐 tick 淘汰与终局（`update`、`destroy_seat`）。
- `crates/engine/tests/unit/teams.rs` —— 队伍映射单测（新 `[[test]] name = "unit_teams"`）。
- `crates/engine/tests/integration/multi_seat.rs` —— 5 席引擎/观察/回放端到端（新 `[[test]] name = "integration_multi_seat"`）。
- `data/maps/arena_128_5p.toml` —— 5 席基准图（mapgen v2 固定 seed 生成后提交）。

**主要修改**

- `crates/protocol/src/types.rs`、`session.rs`：`MAX_SEATS`、`Handshake.teams`、`Observation` 三个字段、`HandshakeError::TeamsMismatch`。
- `crates/engine/src/{engine,combat,observe,map,mapgen,log,host,lib}.rs`：队伍参数、淘汰、观察、校验、生成、日志、宿主。
- `crates/engine/src/{bin/tcp_host.rs,bin/headless.rs}`：`--seats`/`--teams`、meta。
- `crates/bot_sdk/src/connection.rs`：暴露远端握手。
- `bots/official/src/{lib,main}.rs`、`bots/examples/python_miner/main.py`：盟友过滤 / `teams` 握手。
- `crates/client/src/{menu,main,ui,render,input}.rs`：模式、4 Bot、队伍、失败退出、5 行 UI。
- `scripts/run_multi_matches.py`、`scripts/README.md`、`README.md`、`docs/测试规约.md`、`docs/AGENT_HANDOFF.md`。

---

## Task 1: 协议面（MAX_SEATS / Handshake.teams / Observation 三字段）

**Files:**
- Modify: `crates/protocol/src/types.rs`、`crates/protocol/src/lib.rs`、`crates/protocol/src/session.rs`、`crates/protocol/Cargo.toml`（0.11.0）
- Test: `crates/protocol/tests/handshake.rs`、`crates/protocol/tests/serde_contract.rs`

**Interfaces:**
- Consumes: 现有 `Handshake`、`Observation`、`PlayerResultView`。
- Produces（后续任务按此调用）:
  - `pub const MAX_SEATS: u8 = 5;`
  - `Handshake.teams: Vec<PlayerId>`（`#[serde(default)]`；序列化时总是输出）。
  - `Observation.allies: Vec<PlayerId>`、`Observation.alive_players: Vec<PlayerId>`、`Observation.eliminated: Vec<(PlayerId, PlayerResultView)>`（均 `#[serde(default)]`，宿主总是序列化）。
  - `HandshakeError::TeamsMismatch`。

- [ ] **Step 1: 写失败测试**

在 `crates/protocol/tests/handshake.rs` 补：
```rust
#[test]
fn test_handshake_teams_mismatch_rejected() {
    let mut local = local();
    local.teams = vec![0, 1, 1, 1, 1];
    let mut remote = local.clone();
    remote.teams = vec![0, 1, 2, 3, 4];
    assert_eq!(verify_handshake(&local, &remote), Err(HandshakeError::TeamsMismatch));
}
#[test]
fn test_handshake_teams_default_empty() {
    let json = r#"{"engine_version":"0.1.0","ruleset_hash":"r","map_hash":"m","coord_scale":1024,"hp_scale":256,"money_scale":1,"tick_hz":20,"slot":0,"role":"Player"}"#;
    assert_eq!(serde_json::from_str::<Handshake>(json).unwrap().teams, Vec::<u8>::new());
}
```
在 `crates/protocol/tests/serde_contract.rs` 补：
```rust
#[test]
fn test_max_seats_is_five() { assert_eq!(protocol::MAX_SEATS, 5); }

#[test]
fn test_observation_new_fields_always_serialized() {
    let obs = Observation {
        tick: 1, you: 0, entities: vec![],
        economy: EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
        production: vec![], pending_placement: vec![], ore: vec![],
        spectator_economy: None, end_state: None, delta: None,
        allies: vec![], alive_players: vec![], eliminated: vec![],
    };
    let v: serde_json::Value = serde_json::from_str(&serde_json::to_string(&obs).unwrap()).unwrap();
    for key in ["allies", "alive_players", "eliminated"] {
        assert!(v.get(key).is_some(), "{key} 必须恒序列化");
    }
}
```
（现有 `local()` 夹具与所有 `Handshake {..}` / `Observation {..}` 字面量需补新字段，共约 20 处；这是本任务的机械改动。）

- [ ] **Step 2: 运行确认失败**
Run: `cargo test -p protocol 2>&1 | grep -E "error\[|FAILED|test result"` → 编译失败 / 新字段不存在。

- [ ] **Step 3: 实现**
- `types.rs`：加 `MAX_SEATS`；`Handshake` 加 `teams`；`Observation` 加三字段（`#[serde(default)]`，不 `skip_serializing`）。
- `session.rs`：`HandshakeError` 加 `TeamsMismatch`；`verify_handshake` 在 `role` 之前比较 `teams`（两边都空视为一致；一空一非空或内容不等 → `TeamsMismatch`）。
- `Cargo.toml` 版本 → `0.11.0`；更新所有字面量夹具。

- [ ] **Step 4: 运行确认通过**
Run: `cargo test -p protocol 2>&1 | grep -E "test result|FAILED"` → 全部 PASS。

- [ ] **Step 5: Commit**
`git add crates/protocol && git commit -m "feat(protocol): MAX_SEATS / teams handshake / observation seat fields"`（未获许可则跳过）。

---

## Task 2: `TeamAssignment` + 引擎构造 + 战斗盟友规则

**Files:**
- Create: `crates/engine/src/teams.rs`、`crates/engine/tests/unit/teams.rs`
- Modify: `crates/engine/src/lib.rs`、`engine.rs`、`combat.rs`、`crates/engine/Cargo.toml`（version 0.24.0 + `[[test]]`）
- Test: `crates/engine/tests/unit/combat.rs`

**Interfaces:**
- Produces:
  - `TeamAssignment::{ffa(seats: usize), new(raw: Vec<PlayerId>) -> Result<Self, TeamError>, from_csv(&str), team_of(PlayerId) -> PlayerId, same_team(a,b) -> bool, allies_of(PlayerId) -> Vec<PlayerId>, as_slice() -> &[PlayerId], len(), is_empty()}`
  - `enum TeamError { Empty, TooManySeats(usize), BadCsv(String) }`
  - `Engine::{new_with_teams(cfg, seed, map, rules, teams), new_with_world_and_teams(cfg, world, map, rules, teams), teams() -> &TeamAssignment}`
  - `InitError::InvalidTeams(TeamError)`
  - `combat::{tick_combat_with_teams(world, rules, teams)}`；旧 `tick_combat` 保留为 FFA 包装。
- Consumes: Task 1 的 `MAX_SEATS`、`PlayerId`。

- [ ] **Step 1: 写失败测试**

`tests/unit/teams.rs`：
```rust
#[test] fn test_ffa_is_seat_identity() {
    let t = TeamAssignment::ffa(5);
    assert_eq!(t.as_slice(), &[0, 1, 2, 3, 4]);
    assert!(!t.same_team(0, 1));
}
#[test] fn test_from_csv_normalizes_and_parses() {
    let t = TeamAssignment::from_csv("0,1,1,1,1").unwrap();
    assert_eq!(t.as_slice(), &[0, 1, 1, 1, 1]);
    assert_eq!(t.allies_of(2), vec![1, 3, 4]);
    assert!(TeamAssignment::from_csv("0,1,").is_err());
    assert!(TeamAssignment::from_csv("").is_err());
}
#[test] fn test_rejects_more_than_max_seats() {
    assert_eq!(TeamAssignment::new(vec![0; 6]).unwrap_err(), TeamError::TooManySeats(6));
}
#[test] fn test_engine_rejects_teams_length_mismatch() {
    // 用 2 席测试地图，传 5 个队伍 → Err(InitError::InvalidTeams(..))
}
```
`tests/unit/combat.rs` 补：
```rust
#[test] fn test_ally_is_not_auto_acquired() { /* 0/1 同队，敌方 2；tick_combat_with_teams 后 0 不锁 1 */ }
#[test] fn test_attack_order_on_ally_is_ignored() { /* Attack{target: ally} 后 attack_target == None */ }
#[test] fn test_enemy_is_still_acquired_in_team_game() { /* 锁 2 */ }
```

- [ ] **Step 2: 运行确认失败**
Run: `cargo test -p engine --test unit_teams --test unit_combat 2>&1 | grep -E "error\[|FAILED"`。

- [ ] **Step 3: 实现**
- `teams.rs`：`new` 校验非空、`≤ MAX_SEATS`、按首次出现重编号；`from_csv` 按 `,` 解析 `u8`；`allies_of` 返回同队其他席位（升序）。
- `Engine` 加 `teams: TeamAssignment` 字段；`new`/`new_with_world` 走 FFA；`_with_teams` 校验空 = FFA、否则长度 = `world.players.len()` 且 ≤5。
- `combat.rs`：`tick_combat_with_teams` 把「同 owner」判断换成 `teams.same_team`（`acquire_targets` 与 `nearest_target_in_range` 两处）；`apply_command` 的 `Attack` 目标若与玩家同队 → 不设目标。
- `lib.rs` 导出 `teams`；`Cargo.toml` 加 `[[test]] name = "unit_teams"`、version 0.24.0。

- [ ] **Step 4: 运行确认通过**
Run: `cargo test -p engine --test unit_teams --test unit_combat 2>&1 | grep -E "test result|FAILED"` → PASS；再跑 `cargo test -p engine --test unit_final_verdict` 确认旧 1v1 行为未变。

- [ ] **Step 5: Commit**（略，同上规则）

---

## Task 3: N 席逐 tick 淘汰与终局（`verdict/update.rs`）

**Files:**
- Create: `crates/engine/src/verdict/update.rs`
- Modify: `crates/engine/src/verdict/{mod,decision_table}.rs`
- Test: `crates/engine/tests/unit/final_verdict.rs`、`crates/engine/tests/unit/rout_judge.rs`

**Interfaces:**
- Produces:
  - `verdict::update(world: &mut WorldState, rules: &Ruleset, resigned: &BTreeSet<PlayerId>, disconnected: &BTreeSet<PlayerId>, soft_timeout_ticks: u64, teams: &TeamAssignment, eliminated: &mut BTreeMap<PlayerId, (u64, PlayerResult)>) -> Option<EndState>`
  - `verdict::destroy_seat(world: &mut WorldState, rules: &Ruleset, seat: PlayerId)`（按 `EntityId` 升序走 `combat::apply_damage(.., i64::MAX)` 的击毁路径，再清该席队列/待放置/主生产）。
  - 旧 `verdict::evaluate(world, rules, resigned, disconnected, timeout) -> Option<EndState>` 保留：内部克隆世界、FFA 队伍、空淘汰集调用 `update`。
- Consumes: Task 2 的 `TeamAssignment`；现有 `rout::has_build_means`、`timeout_score`、`PlayerResult`。

- [ ] **Step 1: 写失败测试**（`final_verdict.rs`，用现有 `world()/ent()` 夹具）

```rust
#[test] fn test_three_teams_eliminate_until_one_remains() {
    // 3 席（teams 0/1/2）：先让 seat1 rout → 对局未终；再让 seat2 rout → seat0 胜，
    // detail: seat1/2 lose(rout)、seat0 win(rout)。
}
#[test] fn test_partial_team_elimination_keeps_team_alive() {
    // teams [0,1,1]：seat1 出局后 seat2 仍有建造手段 → 不终局；seat0 仍活着。
}
#[test] fn test_simultaneous_final_seats_draw() {
    // 最后两席同 tick rout → Draw；两席 draw，更早出局者保持 lose。
}
#[test] fn test_timeout_after_earlier_elimination() {
    // 3 队，seat1 先出局；tick 到上限、seat0/seat2 都活着 → 计分裁决，仍能终局。
}
#[test] fn test_elimination_destroys_seat_entities_when_match_continues() {
    // 3 队，seat1 出局且 seat0/2 仍存活 → 对局继续，seat1 全部实体消失、队列清空；
    // 其他实体 attack_target 不再指向它们。
}
#[test] fn test_terminal_elimination_keeps_entities() {
    // 2 席 1v1：seat1 rout → 终局，seat1 的实体**仍在**（与旧终局世界状态一致）。
}
#[test] fn test_winner_reason_is_last_elimination() {
    // 最后一击是 disconnect → 胜方 reason == Disconnect（1v1 语义保持）。
}
```
另保一条 **1v1 等价**：`test_evaluate_matches_legacy_two_seat_table`（旧夹具：单方 rout/双 rout/timeout 计分）。

- [ ] **Step 2: 运行确认失败**
Run: `cargo test -p engine --test unit_final_verdict 2>&1 | grep -E "error\[|FAILED"`。

- [ ] **Step 3: 实现**
- `verdict/mod.rs`：`pub mod update; pub use update::{destroy_seat, update};`；把 `decision_table::seat_defeat` / `reason_priority` 提为 `pub(crate)` 供 `update.rs` 复用（规则只此一份）。
`update` 的顺序（**唯一评估点**，tick 末调用）：
1. `world.players.len() < 2` → `None`（M0/夹具）。
2. 对未在 `eliminated` 里的席位求 `seat_defeat`；收集本 tick 出局列表（席位升序），写入 `eliminated`（`world.tick, PlayerResult{Lose, reason}`）。
3. 计算存活队伍：
   - **0 队**：本批 verdict 改 `Draw`，返回 `EndState{Draw, detail=全部席位}`；**不销毁实体**；
   - **1 队**：胜队**最小存活席位**为 `outcome`；胜队**存活**席位 `Win` + 本批最低席位 reason；其余席位按 `eliminated` 记 `Lose`；**不销毁实体**；返回；
   - **≥2 队**：对本批出局席位逐席 `destroy_seat`（销毁实体 + 清队列/待放置），返回 `None`。
4. 无出局且 `world.tick >= soft_timeout_ticks` 且存活队 ≥2：按队伍总分（存活席位 `timeout_score` 逐分量 `saturating_add`）比较；唯一最高 → 该队胜（存活席位 `Win`+`Timeout`，其余存活 `Lose`+`Timeout`）；并列最高 → 并列队伍存活席位 `Draw`+`Timeout`，其余 `Lose`+`Timeout`，`Outcome::Draw`；返回。
5. 其余 `None`。
`detail` 必须含 `world.players` 的**每个**席位（升序）。

`evaluate` 用 `world.clone()` + `TeamAssignment::ffa` + 空淘汰集调用 `update`，保持旧签名。

- [ ] **Step 4: 运行确认通过**
Run: `cargo test -p engine --test unit_final_verdict --test unit_rout_judge 2>&1 | grep -E "test result|FAILED"` → PASS；旧用例语义不变（必要时只改测试的调用方式，不改断言值）。

- [ ] **Step 5: Commit**（略）

---

## Task 4: 引擎接线（step ③ / 指令闸门）+ 观察面

**Files:**
- Modify: `crates/engine/src/engine.rs`、`observe.rs`、`verdict/mod.rs`
- Test: `crates/engine/tests/unit/final_verdict.rs`、新建 `crates/engine/tests/integration/multi_seat.rs`（+ `[[test]] name = "integration_multi_seat"`）

**Interfaces:**
- Produces:
  - `Engine.eliminated() -> &BTreeMap<PlayerId, (u64, PlayerResult)>`
  - `observe::build_observation_with_teams(world, rules, viewer, role, vision, teams, eliminated) -> Observation`；旧 `build_observation` 保留为 FFA/空淘汰包装。
  - `Engine::observation` 使用带队伍版本。
- Consumes: Task 3 的 `update`；Task 2 的 `teams`。

- [ ] **Step 1: 写失败测试**
`integration/multi_seat.rs`：
```rust
#[test] fn test_eliminated_seat_commands_ignored() {
    // 5 席 FFA：seat1 出局后提交 Move/Build → 不改变世界（applied_log 记空操作）。
}
#[test] fn test_observation_reports_alive_allies_and_eliminated() {
    // 1v4：seat0 视角 allies==[]、alive_players 含自己；seat2 出局后 alive 少 2、
    // eliminated 含 (2, lose/rout)；spectator 视角 allies 为空。
}
#[test] fn test_seat_elimination_clears_queues_and_pending() {
    // 出局席位的 queues / pending_placement / primary_producer 全部消失。
}
```
`unit/final_verdict.rs` 补 `test_engine_step_eliminates_and_destroys_in_one_tick`（走 `Engine::step` 真链路）。

- [ ] **Step 2: 运行确认失败**
Run: `cargo test -p engine --test integration_multi_seat --test unit_final_verdict 2>&1 | grep -E "error\[|FAILED"`。

- [ ] **Step 3: 实现**
- `Engine` 加 `teams`、`eliminated`；`step()` ③ 改为 `verdict::update(&mut self.world, ..., &self.teams, &mut self.eliminated)`；缓存冻结逻辑不变。
- `apply_command` 增加 `teams` / `eliminated` 参数：**仅当 `world.players.len() > 2` 且该席位已出局**时直接返回（2 席世界不拦截，兼容既有战斗夹具——出局即终局，实际无差异）；`Attack` 同队目标忽略。
- `build_observation_with_teams`：填 `allies`（Player 角色 = `teams.allies_of(viewer)`，Spectator = 空）、`alive_players`（`world.players` 减 `eliminated`，升序）、`eliminated`（按 `(tick, seat)` 升序转 `PlayerResultView`）。
- `Engine::observation` 传 `&self.teams, &self.eliminated`。

- [ ] **Step 4: 运行确认通过**
Run: `cargo test -p engine --test integration_multi_seat --test unit_final_verdict --test integration_endgame_cases 2>&1 | grep -E "test result|FAILED"`。

- [ ] **Step 5: Commit**（略）

---

## Task 5: 地图校验（上限 5 / 连续席位）

**Files:**
- Modify: `crates/engine/src/map.rs`、`crates/engine/src/engine.rs`
- Test: `crates/engine/tests/unit/map.rs`

**Interfaces:**
- Produces: `MapError::SeatGap { expected: PlayerId, got: PlayerId }`；上限用 `protocol::MAX_SEATS`。
- Consumes: Task 1 的 `MAX_SEATS`。

- [ ] **Step 1: 写失败测试**（`unit/map.rs`）
```rust
#[test] fn test_validate_map_accepts_five_seats() { /* owners 0..4 各 1 MCV → Ok */ }
#[test] fn test_validate_map_rejects_six_seats() { /* owners 0..5 → TooManyPlayers{got:6} */ }
#[test] fn test_validate_map_rejects_seat_gap() { /* owners 0,2 → SeatGap{expected:1,got:2} */ }
```
把原 `test_validate_map_rejects_more_than_two_players` 改名为 `..._more_than_five_players`，夹具扩到 6 席；`Engine::new` 的断言同步。

- [ ] **Step 2: 运行确认失败**
Run: `cargo test -p engine --test unit_map 2>&1 | grep -E "error\[|FAILED"`。

- [ ] **Step 3: 实现**
- `validate_map`：先收集 owner 集合（`BTreeSet`），`owners.len() > MAX_SEATS` → `TooManyPlayers`；集合必须恰好是 `0..owners.len()`，否则 `SeatGap { expected, got }`（与初始实体的文件顺序无关）；保持「每席建造手段 ≤1」不动（「恰好 1」由 5 席地图生成器/测试保证）。
- `Engine::new` 的 `players.len() > 2` 改为 `> MAX_SEATS as usize`，错误文案更新。

- [ ] **Step 4: 运行确认通过**
Run: `cargo test -p engine --test unit_map 2>&1 | grep -E "test result|FAILED"`。

- [ ] **Step 5: Commit**（略）

---

## Task 6: mapgen v2（5 席）+ 基准图

**Files:**
- Modify: `crates/engine/src/mapgen.rs`、`crates/engine/tests/unit/mapgen.rs`
- Create: `data/maps/arena_128_5p.toml`（由 ignored 测试写出）
- Modify: `crates/engine/Cargo.toml`（如新增 example/test）

**Interfaces:**
- Produces: `MapGenParams.players: u8`（默认 2）；`MAPGEN_VERSION = 2`；`generate` 对 `players ∈ {2,5}` 有效，其他 → `MapError::Parse`。
- Consumes: Task 5 的校验。

- [ ] **Step 1: 写失败测试**（`unit/mapgen.rs`）
```rust
#[test] fn test_mapgen_version_is_two() { assert_eq!(MAPGEN_VERSION, 2); }
#[test] fn test_mapgen_five_players_has_five_seats_with_mcv() {
    // initial 的 owner 集合 == 0..=4，且每个 owner 恰 1 个 build_method；
    // 每个 MCV footprint 的 15×15 邻域全可走可建；owner 0 的锚点在地图中心 1/3 区域。
}
#[test] fn test_mapgen_five_players_connected() { /* 5 个锚点两两洪泛可达 */ }
#[test] fn test_mapgen_five_players_equal_ore_per_seat() {
    // 每个 spawn 半径 10 格内的 ore 格数/总量相等（允许 ±0）。
}
#[test] fn test_mapgen_rejects_unsupported_player_count() {
    // players = 3 → Err(MapError::Parse(..))
}
#[test] #[ignore] fn test_write_arena_map() {
    // generate(seed=0x5EED_0005, w=128,h=128,players=5) → to_toml →
    // Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/maps/arena_128_5p.toml")
}
```
- [ ] **Step 2: 运行确认失败**
Run: `cargo test -p engine --test unit_mapgen 2>&1 | grep -E "error\[|FAILED"`。

- [ ] **Step 3: 实现**
- `players == 2` 保持现有 `generate_once`（行为不变）；`players == 5` 走新函数：
  - 5 个理想锚点：中心 `(w/2,h/2)`、环 `(w/2,h/4)`、`(3w/4,h/2)`、`(w/2,3h/4)`、`(w/4,h/2)`；
  - 每个锚点向外搜索最近的 5×5 全可走可建净区（复用 v1 的环搜索，但去掉半区限制），MCV 居中放置；
  - 每席一块半径 3 的等量矿区（切向偏移，避开净区；写矿格 `walk=1, build=0`）；
  - 洪泛校验 5 个出生点两两连通；失败换 `salt`（沿用 8 次上限）。
- 地形仍用现有噪声，**不做镜像/旋转复制**；`MAPGEN_VERSION = 2`。

- [ ] **Step 4: 运行确认通过 + 生成基准图**
Run: `cargo test -p engine --test unit_mapgen 2>&1 | grep -E "test result|FAILED"`
Run: `cargo test -p engine --test unit_mapgen test_write_arena_map -- --ignored --nocapture`
Run: `cargo test -p engine --test unit_mapgen 2>&1 | grep -E "test result|FAILED"`（基准图存在后仍全绿）。

- [ ] **Step 5: Commit**（略；提交时把 `data/maps/arena_128_5p.toml` 一起加入）

---

## Task 7: 日志头 / 握手 / 宿主接线

**Files:**
- Modify: `crates/engine/src/log.rs`、`host.rs`、`tcp_host.rs`、`bin/tcp_host.rs`、`bin/headless.rs`
- Test: `crates/engine/tests/integration/headless.rs`、`crates/engine/src/tcp_host.rs` 内联单测、`crates/engine/src/log.rs` 内联单测

**Interfaces:**
- Produces:
  - `LogMeta.teams: Vec<PlayerId>`；`LOG_FORMAT = 3`；`game_meta(seed, cfg, map, rules, teams)`；`replay` 校验 `teams`。
  - `run_headless(cfg, seed, ticks, log_path, bots, map, rules, teams: TeamAssignment)`。
  - `run_tcp_host(cfg, seed, ticks, log_path, listen, seats, realtime, speed, map, rules, teams)`。
  - `tcp_host --teams "0,1,1,1,1"`；`--seats` 缺省 = 地图席位数；`*.handshake.json` 增加 `teams`。
- Consumes: Task 2 的 `TeamAssignment`；Task 1 的 `Handshake.teams`。

- [ ] **Step 1: 写失败测试**
- `log.rs` 内联：`test_replay_rejects_teams_mismatch`（日志头 teams 与传入不一致 → `LogError::VersionMismatch`）。
- `integration/headless.rs`：`test_headless_five_seats_runs_and_meta_has_teams`（5 个 echo 会话 + 5 席地图，跑 N tick，`summary.meta.teams == [0,1,2,3,4]`）。
- `tcp_host.rs` 内联：`test_handshake_carries_teams`（本地/远端 `teams` 不同的握手被拒）。

- [ ] **Step 2: 运行确认失败**
Run: `cargo test -p engine test_replay_rejects_teams_mismatch test_handshake_carries_teams test_headless_five_seats 2>&1 | grep -E "error\[|FAILED"`。

- [ ] **Step 3: 实现**
- `LogMeta` 加 `teams`；`LOG_FORMAT=3`；`game_meta` 增加参数；`m0_meta` 传空；`CommandLog` 读写字段。
- `replay`：构造 `TeamAssignment::new(log.meta.teams.clone())`，空 = FFA；长度不符/非法 → `VersionMismatch`；`Engine::new_with_teams`。
- `run_headless` / `run_tcp_host` 增加 teams 参数；内部 `Engine::new_with_teams`。**同步更新所有调用点**：`bin/headless.rs`、`tests/integration/headless.rs`、`tests/integration/endgame_cases.rs:860`、`tcp_host.rs`。
- `tcp_host`：解析 `--teams`；`--seats` 缺省取 `map.initial` owner 数（地图无初始实体时仍用 2，M0 兼容）；**地图有初始实体时**要求 `seats == owner_count`（M0 空图不要求）；`--teams` 缺省 = FFA(owner_count)（M0 为空）；本地握手与 meta json 带 `teams`；打印每个席位的示例命令。
- `bin/headless.rs` 增加 `--teams`（缺省 FFA）。

- [ ] **Step 4: 运行确认通过**
Run: `cargo test -p engine --test integration_headless 2>&1 | grep -E "test result|FAILED"`
Run: `cargo test -p engine --test unit_deterministic 2>&1 | grep -E "test result|FAILED"`（回放哈希不回归）。

- [ ] **Step 5: Commit**（略）

---

## Task 8: bot_sdk 远端握手 + 官方 AI 盟友过滤 + Python meta

**Files:**
- Modify: `crates/bot_sdk/src/connection.rs`、`bots/official/src/{lib,main}.rs`、`bots/examples/python_miner/main.py`、`bots/official/tests/third_party_api.rs`

**Interfaces:**
- Produces:
  - `Connection::remote_handshake(&self) -> Option<&Handshake>`（TCP = `Some`，内存 = `None`）。
  - 官方 Bot 新增 `--teams "0,1,1,1,1"`；目标过滤排除 `obs.allies`。
  - Python `HS_FIELDS` 增加 `"teams"`，逐元素 `strict_int`。
- Consumes: Task 1 的 `Handshake.teams`；Task 4 的 `Observation.allies`。

- [ ] **Step 1: 写失败测试**
- `bots/official/src/lib.rs` 单测：`test_official_bot_skips_allies`（观察含 `allies=[2]`、敌对实体在 1/3；选中的目标 owner 不在 allies）。
- `third_party_api.rs` 握手夹具补 `teams`；`test_connection_memory_remote_handshake_is_none`。

- [ ] **Step 2: 运行确认失败**
Run: `cargo test -p official --test third_party_api 2>&1 | grep -E "error\[|FAILED"`。

- [ ] **Step 3: 实现**
- `Connection` 存 `remote: Option<Handshake>`；`connect` 填入；`connect_memory` 为 `None`；提供只读访问器。
- 官方 Bot：`Handshake { teams: ... }`（`--teams` 解析，缺省 FFA）；`on_observation` 的敌人过滤改为 `e.owner != self.player && !obs.allies.contains(&e.owner)`；已出局（`!obs.alive_players.contains(&self.player)`）时不再发指令。
- Python：`HS_FIELDS` 加 `teams`；`decode_handshake` 校验每项是整数、长度 ≤ 5；`verify_handshake` 的比对字段元组也加 `teams`；`load_meta` 自动带上；selftest 夹具补 `teams`。

- [ ] **Step 4: 运行确认通过**
Run: `cargo test -p official 2>&1 | grep -E "test result|FAILED"`
Run: `python3 bots/examples/python_miner/main.py --selftest` → OK。

- [ ] **Step 5: Commit**（略）

---

## Task 9: 启动器与菜单（模式 / 4 Bot / 地图过滤）

**Files:**
- Modify: `crates/client/src/menu.rs`、`main.rs`
- Test: `crates/client/src/menu.rs` 内联单测

**Interfaces:**
- Produces（纯函数，单测友好）:
  - `enum GameMode { Duel, Ffa5, OneVFour }`
  - `GameMode::{seats() -> u8, teams() -> TeamAssignment, human_slot() -> PlayerId, bot_slots() -> Vec<PlayerId>, label(zh) -> &'static str}`
  - `fn map_seat_count(path: &Path) -> Option<u8>`（`MapData::from_toml` 后 owner 去重计数）
  - `Launch.mode: GameMode`
  - `Cfg.teams: TeamAssignment`
- Consumes: Task 2 的 `TeamAssignment`；Task 6 的 5 席图。

- [ ] **Step 1: 写失败测试**（`menu.rs` 内联）
```rust
#[test] fn test_mode_presets() {
    assert_eq!(GameMode::Duel.teams().as_slice(), &[0,1]);
    assert_eq!(GameMode::Ffa5.teams().as_slice(), &[0,1,2,3,4]);
    assert_eq!(GameMode::OneVFour.teams().as_slice(), &[0,1,1,1,1]);
    assert_eq!(GameMode::Duel.human_slot(), 1);
    assert_eq!(GameMode::OneVFour.human_slot(), 0);
    assert_eq!(GameMode::OneVFour.bot_slots(), vec![1,2,3,4]);
}
#[test] fn test_map_seat_count_reads_initial_owners() {
    // 用 Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/maps/duel_64.toml") = 2，
    // arena_128_5p.toml = 5（测试 CWD 是 crates/client，不能写相对 data/）。
}
#[test] fn test_map_filter_by_mode() { /* 1v1 只列 2P；5 席模式只列 5P */ }
```

- [ ] **Step 2: 运行确认失败**
Run: `cargo test -p client test_mode_presets test_map_seat_count 2>&1 | grep -E "error\[|FAILED"`。

- [ ] **Step 3: 实现**
- 新增 `GameMode` 与纯函数；`Launch` 加 `mode`。
- `prepare_game`：按模式取 seats/teams/human_slot/bot_slots；`tcp_host --seats/--teams`；人类握手带 `teams`；按 `bot_slots` 循环拉起官方 Bot（1v1 仍支持 Python 示例；5 席模式仅官方）；观众席位 = `seats`。
- 菜单：加入「模式」行（1v1 / 自由混战(5) / 1v4），地图按席位数过滤并标注 `2P/5P`，随机图按模式生成（1v1 走 v1 默认 64×64；5 席走 v2、`w=h=128`、`players=5`），难度作用于全部 AI；1v1 才显示对手类型。
- `Cfg` 加 `teams`；`--teams` CLI（手动 `--connect` 时用）。

- [ ] **Step 4: 运行确认通过**
Run: `cargo test -p client 2>&1 | grep -E "test result|FAILED"`。

- [ ] **Step 5: Commit**（略）

---

## Task 10: 客户端 UI（失败退出 / 旁观 5 席 / 横幅）

**Files:**
- Modify: `crates/client/src/{ui,render,input,main}.rs`
- Test: `crates/client/src/ui.rs` 内联单测

**Interfaces:**
- Produces: `fn own_elimination(obs: &Observation, slot: PlayerId) -> Option<PlayerResultView>`；`UiState.defeated: Option<PlayerResultView>`。
- Consumes: Task 1 的 `Observation.*`；Task 4 的观察语义。

- [ ] **Step 1: 写失败测试**
```rust
#[test] fn test_own_elimination_detection() {
    // alive 含自己 → None；alive 不含自己且 eliminated 有自己 → Some(lose/rout)；
    // 1v4 旁观（alive 全场）→ None。
}
```

- [ ] **Step 2: 运行确认失败**
Run: `cargo test -p client test_own_elimination_detection 2>&1 | grep -E "error\[|FAILED"`。

- [ ] **Step 3: 实现**
- `own_elimination` 纯函数；主循环每帧检查，命中则设置 `ui.defeated`、禁用输入（`input` 产出指令前返回空）、显示横幅（`verdict == Draw` → `DRAW`，`Lose` → `DEFEAT`）+ 自己的 reason；不进入死后观战。
- 旁观侧栏：`spectator_economy` 逐行绘制（最多 5 席，阵营色 + 资金 + 电力），不再只取 `first()`。
- 终局横幅：5 行；标题用握手的 `teams` 映射（`TEAM n WINS` 或席位号）。
- 「敌军来袭」：沿用 `THREAT_RADIUS=8`/8 秒限流，按席位去重（4 AI 不刷屏）。

- [ ] **Step 4: 运行确认通过**
Run: `cargo test -p client 2>&1 | grep -E "test result|FAILED"`
Run: `cargo run -p client -- --quick --demo --shot-dir out/shots`（按 §0.0.3 只看缩略图；确认无 panic）。

- [ ] **Step 5: Commit**（略）

---

## Task 11: 脚本与文档

**Files:**
- Modify: `scripts/run_multi_matches.py`、`scripts/README.md`、`README.md`、`docs/测试规约.md`、`docs/AGENT_HANDOFF.md`

**Interfaces:**
- Consumes: Task 7 的 `--seats/--teams`；Task 8 的 Bot `--teams`。

- [ ] **Step 1: 脚本改造**
`run_multi_matches.py`：新增 `--players 2|5`、`--mode ffa|1v4`；按模式生成 `--teams`（`0,1,1,1,1` 或 `0,1,2,3,4`）；`--players 5` 拉起 5 个官方 Bot（`--players 2 --opponent python` 仍走 Python 示例）；`--mode 1v4` 时 5 个 Bot 全是官方（席位 0 是“人”位，用官方 Bot 代打做端到端）。`spectate.py` 不改。

- [ ] **Step 2: 冒烟**
Run: `python3 scripts/run_multi_matches.py --players 2 --seeds 1 --jobs 1 --speed 20` → 正常终局。
Run: `python3 scripts/run_multi_matches.py --players 5 --mode ffa --seeds 1 --jobs 1 --speed 20` → 正常终局（若超时未终局，说明 Task 3 超时路径有问题）。
Run: `python3 scripts/run_multi_matches.py --players 5 --mode 1v4 --seeds 1 --jobs 1 --speed 20` → 有终局。

- [ ] **Step 3: 文档**
- `docs/测试规约.md`：登记本计划新增的测试名与断言口径（N 席淘汰、盟友、地图、回放、观察、客户端纯函数）。
- `README.md`：模式/命令/席位说明；启动器截图不必更新。
- `docs/AGENT_HANDOFF.md`：新增「多席位（2–5）/1v4」一节：状态、版本、已知取舍、性能结果。

- [ ] **Step 4: 运行确认**
Run: `cargo test --workspace 2>&1 | grep -E "^test result|FAILED|error\["`（一条命令拿全部结果，按 §0.0.2）。

- [ ] **Step 5: Commit**（略）

---

## Task 12: 性能闸门 + 端到端验收

**Files:**
- Modify: `crates/engine/src/host.rs`（`RunSummary` 加 `step_p95_ms: Option<f64>`；`run_headless` 填 `None`）、`crates/engine/src/tcp_host.rs`（`--stats` 采样与打印）、`scripts/run_multi_matches.py`（可选：记录 stats）

**Interfaces:**
- Produces: `tcp_host --stats` 打印 `step_ms p50/p95/max`；`RunSummary.step_p95_ms`。
- Consumes: Task 7 的 5 席宿主。

- [ ] **Step 1: 实现统计**
`run_tcp_host` 对每 tick 的**主体**（`engine.step()` + 逐席位 `push_frames` + `log.append_tick`）计 `Instant` 耗时（仅 `--stats` 时收集），结束时打印 p50/p95/max；`--fast` 不影响统计。新增 `--stats` 旗标（缺省关）。

- [ ] **Step 2: 跑闸门**
Run: `python3 scripts/run_multi_matches.py --players 5 --mode ffa --seeds 1 2 3 --jobs 3 --speed 20 --stats`（或直接 `tcp_host --stats` + 5 bots）。
判定：**p95 < 25 ms** 且对局能以 `end_state` 收束。记录实际单位数与 p95；写入 `docs/AGENT_HANDOFF.md`。
不达标：停下汇报，另开「路径缓存」任务（本计划不包含；路径缓存是确定性敏感区，需独立设计）。

- [ ] **Step 3: 端到端验收**
- 5 Bot FFA：合法终局（胜或平），不是 `--ticks` 截断。
- 5 Bot 1v4：真人位工具 Bot 被淘汰 → 同 tick `Winner(1..4)`。
- 1v1 回归：`scripts/run_multi_matches.py --players 2` 与旧结果同量级；`cargo test --workspace` 全绿。
- 真人手动：启动器选 1v4 → 部署/采矿/造兵/交战；失败即显示 DEFEAT 并退出；旁观能看到 5 席经济。

- [ ] **Step 4: 收尾**
把结果（p95、模式、已知限制）写进 `docs/AGENT_HANDOFF.md` 与 `README.md`；按需更新 `docs/测试规约.md`。

- [ ] **Step 5: Commit**（略）

---

## 自检记录（写完计划后自查）

- **Spec 覆盖**：席位数/队伍、逐席位淘汰、超时、观察字段、地图校验/生成、启动器、客户端失败、AI 盟友、回放、性能闸门均有对应任务。
- **接口一致**：`TeamAssignment` 在 Task 2 定义，Task 3/4/7/8/9 只按该签名引用；`Observation` 字段在 Task 1 定义，Task 4 填充、Task 10 消费。
- **机械改动**：`Handshake`/`Observation` 字面量（约 20 处）在 Task 1 一并更新；`Engine::new` 调用点通过新增 `_with_teams` 保持不破坏旧测试。
- **不做的**：真人联网、中途结盟、>5 席、3/4 席内容、AI 协同、路径缓存（除非性能闸门不达标）。


---

## 修订 2（2026-12-14，执行中发现的问题）

**AI 打不起来**：根因不是目标选择，而是 5 席基地净区只有 5×5——AI 的精炼厂/车厂
进入 `pending_placement` 后放不下，建造序卡死（实测资金 ~7.8k、只有 1 电厂、0 兵）。
修复：
1. 5 席 mapgen 净区 **15×15**，矿田外偏 **18 格**；重新生成 `arena_128_5p.toml`。
2. 官方 AI 每席按 slot 轮转一个**主对手顺序**（非每 tick 随机），只打当前主对手，
   出局后切下一个；5 席推线阈值降到 **2**。
3. 验收：seed 7 1v4 100× 在 **6502 tick** 终局；FFA 100× 在 **9313 tick** 终局。

**性能闸门**：原实现每 tick 每单位重算 A*（250 单位 p95 247ms）。修复：
- `move_/integrator.rs` 新增 `MoveCache` 与 `step_movement_with_cache`：每条 leg 只算一次
  A*；目标变化、下一路点被新建建筑挡住、路径耗尽才重算；
- **每 tick 最多 8 条重算**（固定预算 + EntityId 升序），把换目标时的 250 条重算摊开；
- **仅 ≥3 席启用**（1v1 仍走逐 tick A*，行为/测试不变；缓存是派生状态，不入哈希）；
- 压测改为真实节奏（每 250 tick 换目标）：**p50 0.10ms / p95 1.04ms / max 23.47ms**，闸门通过；
- 真实 5 Bot 1v4 p95 0.26ms / FFA p95 0.26ms。

新增测试：`unit_movement::test_cached_movement_matches_uncached_on_open_map`、
`bots/official` 的 `test_primary_order_rotates_by_slot`。
