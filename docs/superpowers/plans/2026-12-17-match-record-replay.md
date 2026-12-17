# 对局录制、对局包与回放实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 开局可选录制、正常/退出时收尾打包成单个 `*.match.json`，并可在客户端加载对局文件逐 tick 回放。

**Architecture:** 引擎保留权威 NDJSON 日志与 `CommandLog` 严格门禁；新增旁车 `*.replay.json`（地图快照）与 `*.match.json`（日志 + 旁车 + blake3）读写，以及 `ReplayPlayer`（按日志驱动 `Engine` 并产出旁观 `Observation`）。`tcp_host` 变为 `--log` 可选、每 tick flush、支持 `--bundle` 与 `--stop-on-seat-leave`。客户端新增菜单录制开关、回放选择/路径导入、内嵌回放控制条与优雅退出等待。

**Tech Stack:** Rust 2021，现有 `serde` / `serde_json` / `toml` / `blake3`；macroquad 客户端。

**Spec:** `docs/superpowers/specs/2026-12-17-match-record-replay-design.md`

## Global Constraints

- 不改模拟规则、协议、世界哈希、`LOG_FORMAT`（保持 3）、`MAPGEN_VERSION`（4）；engine 保持 **0.40.0**、protocol **0.14.0**；`golden_hash` 必须不变。
- 不引入新 crate 依赖；打包格式用 JSON，不压缩。
- `.handshake.json` 字段与体积保持现状，绝不放地图快照（Bot 会整份回发，超出 64 KiB 握手单行上限）。
- 客户端零模拟逻辑：回放推进只在 `engine::ReplayPlayer`，客户端只驱动时钟与喂 `Observation`。
- 所有用户可见文案走 `l10n`，中英成对。
- 不自动 git commit / 开 PR（项目规则）。
- 验证一次拿全结果：`cargo test --workspace 2>&1 | grep -E "^test result|FAILED|error\["`。

## Review Focus

- 旧/新 Bot 用 `.handshake.json` 握手时必须仍 ≤64 KiB 且字段不变（Task 3/4 测试 + Task 8 Python selftest）。
- 篡改/损坏对局包（format/version/blake3/map 哈希/截断日志）必须报可读错误而不是 panic 或假回放（Task 1）。
- 无旁车旧日志、地图缺失或规则/引擎版本不符必须明确拒绝（Task 1）。
- 回放 seek 到 0、超过总 tick、末尾单步、从头回放不得 panic 或账本错位（Task 2/6）。
- 终局横幅出现后点退出、或 5 席 FFA 中途退出，都必须等宿主退出并尽量产出对局包；等待超时不得永久挂死（Task 3/5）。
- 录制关闭时仍写握手元数据、不产生 `.ndjson`/`.replay.json`/`.match.json`（Task 3/4）。

---

### Task 1: 引擎日志解析入口与回放文件格式/加载器

**Files:**
- Modify: `crates/engine/src/log.rs`
- Create: `crates/engine/src/replay.rs`
- Modify: `crates/engine/src/lib.rs`
- Test: `crates/engine/src/replay.rs` 内 `#[cfg(test)] mod tests`

**Interfaces:**
- `log.rs` 新增：
  - `pub fn read_log_meta(content: &[u8]) -> Result<LogMeta, LogError>`：解析首行头部字段（不做与期望值比较，不做截断/逐行校验）。
  - `pub fn CommandLog::parse_bytes(content: &[u8], expect: &LogMeta) -> Result<CommandLog, LogError>`：与现有 `open` 同口径（头部严格比对 + 尾部残行/行序/crc 全量校验）；`open` 读文件后委托它。
  - `pub fn CommandLog::tick_records(&self) -> &[TickRecord]`。
- `replay.rs` 新增（`lib.rs` 里 `pub mod replay;` 并 re-export 公开项）：
  - 常量 `REPLAY_META_FORMAT = "show-me-your-ai/replay-meta"`、`MATCH_FILE_FORMAT = "show-me-your-ai/match-file"`、版本均 `1`。
  - `#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)] #[serde(deny_unknown_fields)] pub struct ReplayMeta { format: String, format_version: u32, created_unix: u64, map_path: String, map_toml: String }`，`ReplayMeta::new(map_path: String, map_toml: String, created_unix: u64) -> Self`，`ReplayMeta::validate(&self, expected_map_hash: &str) -> Result<MapData, ReplayError>`（校验 format/version、解析 `map_toml`、比对哈希）。
  - `MatchFile { format, format_version, created_unix, log_blake3, meta: ReplayMeta, log: String }`（同样严格 serde）。
  - `pub enum ReplayError { Io(io::Error), Json(String), Format(String), Map(String), MapMissing(String), MapHashMismatch, Version { field: &'static str, log: String, current: String }, Log(LogError) }`，实现 `Display`（中文含字段名/原因）、`Error`、`From<io::Error>`、`From<LogError>`、`From<serde_json::Error>`。
  - `pub fn write_replay_meta(path: &Path, meta: &ReplayMeta) -> Result<(), ReplayError>`。
  - `pub fn read_replay_meta(path: &Path) -> Result<ReplayMeta, ReplayError>`。
  - `pub fn pack_match_file(log_path: &Path, meta_path: &Path, out_path: &Path) -> Result<MatchFile, ReplayError>`：读日志文本+旁车，`log_blake3 = blake3::hash(log.as_bytes()).to_hex().to_string()`，写紧凑 JSON；`meta` 保持旁车内容，`created_unix` 取旁车。
  - `pub fn unpack_match_file(path: &Path) -> Result<MatchFile, ReplayError>`：严格解析并核对 format/version/`log_blake3`。
  - `pub struct ReplayMatch { pub log: CommandLog, pub map: MapData, pub rules: Ruleset, pub teams: TeamAssignment, pub map_source: String }`。
  - `pub fn open_replay(path: &Path, rules: &Ruleset, maps_dir: &Path) -> Result<ReplayMatch, ReplayError>`：
    - 文件名以 `.match.json` 结尾 → 解包取 `log`+旁车；否则按 `.ndjson` 读取日志文本，尝试同 stem `.replay.json` 旁车。
    - `read_log_meta` 取头部；有旁车则 `meta.validate(&header.map_hash)`，无旁车则扫描 `maps_dir/*.toml`，找 `MapData::from_toml` 后 `hash()==header.map_hash` 的第一份，找不到 `MapMissing(map_hash)`。
    - 严格校验 `engine_version == ENGINE_VERSION`、`ruleset_hash == rules.hash()`、`tick_hz == rules.tick_hz`、`coord_scale == COORD_SCALE as u32`、`unit_table_version == UNIT_TABLE_VERSION`、`log_format == LOG_FORMAT`（不符 `Version`）；`teams` 为空按 `TeamAssignment::ffa(seats)`，否则解析且长度=席位数，`teams.len() != seats` 同样拒绝。
    - `CommandLog::parse_bytes` + `replay(&log, &EngineConfig { tick_hz: rules.tick_hz, ..Default::default() }, &map, rules)` 完整预校验，通过才返回。

- [ ] **Step 1: 写失败测试（`replay.rs` 的 `mod tests`）**

测试与断言：
- `command_log_parse_bytes_matches_open_and_rejects_truncated`：用 `CommandLog::create_with_memory` 写 3 tick 日志到临时文件；`parse_bytes` 与 `open` 结果相同；删掉末尾换行/截断一行 → `Err(LogError::Truncated)`。
- `replay_meta_and_bundle_roundtrip_and_tamper_rejected`：`ReplayMeta::new` + `write/read` 往返；`pack_match_file` 生成 `*.match.json`，`unpack_match_file` 字段相等；把 bundle JSON 的 `log` 改一个字符 → `Err`（Checksum/Format，非 panic）；改 `format_version: 2` → `Err`。
- `open_replay_accepts_pair_bundle_and_legacy_log`：用 `load_data(<repo>/data/maps/duel_64.toml)` 构造短日志（见 Step 3 helper），分别用 (a) `.ndjson`+`.replay.json`、(b) `.match.json`、并把 `maps_dir` 指向空临时目录仍能打开；(c) 旧 `.ndjson` 无旁车、`maps_dir` 指向真实 `data/maps` 能按 `map_hash` 找到地图。
- `open_replay_rejects_version_mismatch_missing_map_and_bad_meta`：头部 `engine_version` 改成别的值 → `Version{field:"engine_version",..}`；传 `m0_rules()` → `ruleset_hash` 不符；旧日志无旁车+空 `maps_dir` → `MapMissing`；旁车 `map_toml` 换成别的图 → `MapHashMismatch`；旁车 JSON 多未知字段 → `Json/Format` 错误。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p engine --lib replay::tests`
Expected: 编译失败（`replay` 模块/函数未定义）。

- [ ] **Step 3: 实现 log/replay API**

实现上述接口；日志测试 helper 用真实地图开 `Engine::new_with_teams(cfg, seed, map.clone(), rules.clone(), teams)`，挂载 Bot 会话后逐 tick `step()`，把 `last_tick_record()` 追加到 `CommandLog::create_with_memory` 写出的日志（可像现有 `m2` 回归那样先 `submit(Resign)` 产生终局，再 `replay()` 验证）。`read_log_meta` 复用现有 `parse_header` 的字段解析逻辑（抽 `parse_header_fields`），保持严格整数/缺字段语义。`open_replay` 中先 `read_log_meta` 再做所有门禁，错误信息包含实际与期望值。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p engine --lib replay::tests`
Expected: 所有新增测试 PASS。

---

### Task 2: 引擎 `ReplayPlayer` 播放/单步/seek

**Files:**
- Modify: `crates/engine/src/replay.rs`
- Modify: `crates/engine/src/lib.rs`（re-export `ReplayPlayer`、`REPLAY_VIEWER_SLOT`）

**Interfaces:**
- `pub const REPLAY_VIEWER_SLOT: PlayerId = 8;`
- `pub struct ReplayPlayer`：
  - `pub fn new(m: ReplayMatch) -> Result<ReplayPlayer, ReplayError>`：用 `EngineConfig { tick_hz: rules.tick_hz, keep_applied_log: false, ..Default::default() }` 从 tick 0 初始世界起跑；持有 `map/rules/teams/seed/cfg/ticks: Vec<TickRecord>/Engine/pos/mounted`。
  - `pub fn total_ticks(&self) -> u64`、`pub fn pos(&self) -> u64`、`pub fn tick_hz(&self) -> u32`、`pub fn end_state(&self) -> Option<&EndState>`、`pub fn interrupted(&self) -> bool`（`pos == total_ticks && end_state().is_none()`）、`pub fn eliminated(&self) -> &BTreeMap<PlayerId, (u64, PlayerResult)>`。
  - `pub fn step_forward(&mut self) -> Result<bool, ReplayError>`：到末尾返回 `Ok(false)`；否则按既有 `replay()` 同口径挂载 `Session::bot_player`、`submit` applied 指令、`mark_disconnected`、`engine.step()`、比对 `last_tick_record` 的 `tick/applied/disconnected`，不符 → `Err(LogError::ChecksumMismatch)` 包装；`pos += 1`；`Ok(true)`。
  - `pub fn seek(&mut self, target: u64) -> Result<(), ReplayError>`：clamp 到 `0..=total_ticks`；向后（`target < pos`）重建 `Engine` 并清 `mounted`、`pos=0`；再逐 tick `step_forward` 到目标。
  - `pub fn observation(&self) -> Observation` / `pub fn observation_full_ore(&self) -> Observation`：`viewer = REPLAY_VIEWER_SLOT`、`role = Role::Spectator`。

- [ ] **Step 1: 写失败测试**

- `replay_player_step_seek_and_end_state_match_replay`：构造带 `Resign` 终局的短日志（Task 1 helper）经 `open_replay` 打开，`ReplayPlayer::new`；断言初始 `pos()==0`、`end_state().is_none()`；循环 `step_forward` 直到 `false` 后 `pos()==total_ticks()`、`interrupted()==false`、`end_state() == Some(replay(...).end_state)`；`seek(0)` 后 `pos()==0` 且 `end_state` 消失；`seek(total+99)` clamp 末尾并重新得到相同终局；末尾再 `step_forward()` 返回 `Ok(false)`。
- `replay_player_observes_as_spectator_and_detects_interrupted`：打开未终局日志，末尾 `interrupted()==true`；当前观察 `entities` 含双方席位实体（旁观全图）；`eliminated()` 初值空。
- `replay_player_detects_ledger_mismatch`：`ReplayPlayer::new` 后直接篡改 `player.ticks[0].applied` 加一条假指令，`step_forward()` 返回 `Err`（`ReplayError::Log(LogError::ChecksumMismatch)`），不 panic。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p engine --lib replay::tests`
Expected: 编译失败（`ReplayPlayer` 未定义）。

- [ ] **Step 3: 实现 `ReplayPlayer`**

参考 `log.rs::replay` 的挂载/提交/账本比对顺序（不要复制状态哈希计算）：`step_forward` 只做账本严格比对 + `step()`；`seek` 复用重建逻辑；观测构造走 `Engine::observation(_full_ore)`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p engine --lib replay::tests`
Expected: PASS。

---

### Task 3: 宿主可选录制、每 tick flush、停止条件、旁车/打包、bin CLI

**Files:**
- Modify: `crates/engine/src/tcp_host.rs`
- Modify: `crates/engine/src/lib.rs`
- Modify: `crates/engine/src/bin/tcp_host.rs`

**Interfaces:**
- `tcp_host.rs`：
  - `#[derive(Clone, Copy, Debug, Default)] pub struct HostOptions<'a> { pub log_path: Option<&'a Path>, pub stop_on_seat_leave: Option<PlayerId> }`。
  - 新增 `pub fn run_tcp_host_with_options(cfg: EngineConfig, seed: u64, ticks: u64, listen: &str, seats: u8, realtime: bool, speed: f32, map: MapData, rules: Ruleset, teams: TeamAssignment, human_slots: &[PlayerId], opts: HostOptions<'_>) -> Result<RunSummary, HostError>`。
  - `run_tcp_host` / `run_tcp_host_with_human_slots` 签名不变，内部等价于 `HostOptions { log_path: Some(log_path), stop_on_seat_leave: None }`。
  - 内部 `run_tcp_host_on` 增加 `log_path: Option<&Path>` 与 `stop_on_seat_leave: Option<PlayerId>` 参数：日志为 `Option<CommandLog>`；每 tick `append_tick` 后 `flush`（`HostError::Io`）；收尾再 flush；`fn should_stop(engine: &Engine, stop_on_seat_leave: Option<PlayerId>) -> bool` 返回 `end_state().is_some() || stop_on_seat_leave.is_some_and(|s| engine.eliminated().contains_key(&s))`；循环末尾用它替换原 `end_state().is_some()` 判断；终局帧仍只在 `end_state().is_some()` 时强制推送。
- `bin/tcp_host.rs`：
  - `Args` 增加 `meta: Option<PathBuf>`、`bundle: bool`、`stop_on_seat_leave: Option<u8>`；`--log` 保持可选；解析 `--meta <path>`、`--bundle`（无值，`i += 1`）、`--stop-on-seat-leave <u8>`。`seed/ticks` 仍必填；`log` 可缺省。
  - 路径 helper：`fn handshake_meta_path(log: Option<&Path>, meta: Option<&Path>) -> Option<PathBuf>`（meta 优先，否则 `log.with_extension("handshake.json")`）；`fn replay_meta_path_for(log: &Path) -> PathBuf`（`with_extension("replay.json")`）；`fn bundle_path_for(log: &Path) -> PathBuf`（`with_extension("match.json")`）。
  - 握手元数据 JSON 字段**完全不变**；仅当 `meta_path` 存在时写入（内容同旧行为）。
  - 当 `--log` 存在时：写旁车 `ReplayMeta::new(map_path_arg_or_"m0", map_toml, now_unix())`（`--map` 给定时读原文件文本，缺省用 `map_data.to_toml("m0")`）到 `replay_meta_path_for(log)`；调用 `run_tcp_host_with_options(..., HostOptions { log_path: Some(&log), stop_on_seat_leave })`；成功后若 `--bundle` 再 `pack_match_file(&log, &replay_meta_path_for(&log), &bundle_path_for(&log))`，失败 `eprintln!` 警告但不改退出码，成功打印 `[host] 对局包: <path>`。
  - 未录制时日志行打印「未录制」；`--listen`/`--map`/`--teams`/`--human-slot` 等原参数不变。
- `lib.rs` 导出 `HostOptions`、`run_tcp_host_with_options`。

- [ ] **Step 1: 写失败测试**

`tcp_host.rs` `mod tests`：
- `should_stop_on_seat_leave_without_end_state`：用 `load_data(<repo>/data/maps/arena_128_3p.toml)` 构造 `Engine::new_with_teams(cfg, 7, map, rules, TeamAssignment::ffa(3))`；挂载 seat0 Bot 会话，`submit` 一条 `CommandKind::Resign` 后 `step()`；断言 `end_state().is_none()`、`eliminated().contains_key(&0)`、`should_stop(&engine, Some(0))==true`、`should_stop(&engine, None)==false`。
- `host_runs_without_log_and_writes_flush_complete_log_when_enabled`：用现有 real-TCP helper（`TcpListener::bind("127.0.0.1:0")` + `client_handshake`）跑 `run_tcp_host_on`（`m0_map`、1 seat、ticks=2、realtime=false）：`log_path=None` 时返回 `ticks==2` 且临时 ndjson 路径不存在；`log_path=Some(&p)` 时文件存在、`CommandLog::open(&p, &summary.meta)` 成功且 `tick_records().len()==2`。
- 更新 `spawn_host_on_listener` / 现有调用点适配新参数（旧行为保持）。

`bin/tcp_host.rs` `mod tests`：
- `test_cli_parses_optional_log_meta_bundle_and_stop_flag`：无 `--log` 也能解析；带 `--meta m.json --bundle --stop-on-seat-leave 1` 各字段正确；`--stop-on-seat-leave` 非整数报错。
- `test_meta_and_bundle_path_helpers`：`handshake_meta_path(None, Some(p))==Some(p)`；`handshake_meta_path(Some("/a/x.ndjson"), None)==Some("/a/x.handshake.json")`；`replay_meta_path_for`→`x.replay.json`；`bundle_path_for`→`x.match.json`。
- `test_handshake_meta_fields_unchanged_without_map_snapshot`：用 `meta_json` 构造/字段断言 handshake JSON 键集仍是旧字段且不含 `map_toml`（可抽 `handshake_meta_json(...)` 纯函数）。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p engine --lib tcp_host::tests && cargo test -p engine --bin tcp_host`
Expected: 编译失败（新参数/函数未定义）。

- [ ] **Step 3: 实现宿主与 bin 改动**

保持现有握手/帧推送/收尾流程不变；注意 `HostOptions::default()` 的 `log_path=None` 为无日志（旧公开封装显式传 `Some`）。Bin 中写元数据/旁车发生在 `run_tcp_host_with_options` 之前；打包发生在 `Ok(summary)` 返回之后。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p engine --lib tcp_host::tests && cargo test -p engine --bin tcp_host`
Expected: PASS。

---

### Task 4: 客户端菜单录制开关与启动器参数

**Files:**
- Modify: `crates/client/src/menu.rs`
- Modify: `crates/client/src/launcher.rs`
- Modify: `crates/client/src/l10n.rs`

**Interfaces:**
- `menu::Launch` 增加 `pub record: bool`；`default_launch()` 置 `true`；`menu::run` 本地状态 `let mut record = true;`。
- 现有日志行改为：标签 `menu_record`（「录制对局」/「RECORD」），可点击按钮 `menu_record_on` / `menu_record_off`（开/关，开=高亮），右侧继续显示日志占位路径；点击切换 `record`。返回的 `Launch.record = record`。
- `launcher::prepare_game_impl`：
  - `let meta_path = launch.log_path.with_extension("handshake.json");`（Python/LLM Bot 的 `--meta` 都用它，替换原先重复的 `with_extension` 计算）。
  - host 参数始终包含 `--meta <meta_arg>` 与 `--stop-on-seat-leave <mode.human_slot()>`。
  - 仅 `launch.record == true` 时追加 `--log <log_arg>` 与 `--bundle`；关闭时不得因日志路径非 UTF-8 报错，也不要求日志参数。
  - 提取纯函数 `fn record_args(record: bool, log_arg: &str) -> Vec<String>`，开启返回 `["--log", log_arg, "--bundle"]`，关闭返回空。

- [ ] **Step 1: 写失败测试**

- `menu.rs`：`test_default_launch_records_by_default` → `assert!(default_launch().record)`；现有 `test_menu_layout_has_no_log_status_overlap` 仍通过。
- `launcher.rs`：`test_record_args_toggle_log_and_bundle`：开启含 `--log`/`--bundle`，关闭为空；更新现有 `Launch { ... }` 夹具加 `record: true`。
- `l10n.rs`：新增 key 加入 `STRINGS`，既有 `test_all_keys_have_both_languages` 覆盖；至少新增 `menu_record`、`menu_record_on`、`menu_record_off`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p client menu::tests::test_default_launch_records_by_default`
Expected: 编译失败（`Launch` 无 `record` 字段）。

- [ ] **Step 3: 实现菜单开关与启动器参数**

菜单绘制复用现有 `button(...)`；保持布局行数/高度不变。启动器按上述条件拼 host 命令行；`create_dir_all` 对 handshake 所在目录始终执行。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p client menu::tests launcher::tests l10n::tests`
Expected: PASS。

---

### Task 5: 客户端退出收尾（等待宿主、Resign、FFA/LLM 处理）

**Files:**
- Modify: `crates/client/src/launcher.rs`
- Modify: `crates/client/src/input.rs`
- Modify: `crates/client/src/main.rs`

**Interfaces:**
- `input.rs`：`pub fn resign_cmd(&mut self) -> Option<PlayerCommand>`：`spectator` 返回 `None`，否则 `Some(self.cmd(CommandKind::Resign))`（递增 `seq`、带当前 tick）。
- `launcher.rs`：`pub fn wait_host_exit(guard: &mut ChildGuard, timeout: Duration) -> bool`：无子进程直接 `true`；轮询 `guard.children_mut()[0].try_wait()`（10ms 间隔）至 `timeout`；退出返回 `true`，超时 `false`；不 kill 其他子进程。
- `main.rs` `Game::process_input` 的 `res.quit` 分支替换为 `self.quit_gracefully(); std::process::exit(0);`。`fn quit_gracefully(&mut self)`：
  1. 若 `cfg.llm.is_some()` 且 `guard.children` 长度 ≥2：对最后一个子进程（LLM 替身 Bot）`kill()` + `wait()`，让宿主检测其席位断开/由 `--stop-on-seat-leave` 停止。
  2. 否则若 `net.end` 为空且 `ui` 不是旁观/未被淘汰：`if let Some(cmd) = self.ui.resign_cmd() { let _ = self.net.cmd_tx.send(cmd); }`（已看到终局横幅时不再发，但仍走第 3 步）。
  3. **无条件** `launcher::wait_host_exit(&mut self.net.guard, Duration::from_secs(5))`（即使已看到 `EndState` 也等，宿主可能仍在排空/打包）；`trace` 记录等待结果；然后 `self.net.guard.kill_now()` 清理剩余子进程。
  4. 回放模式（无子进程 guard）`wait_host_exit` 立即返回 `true`。

- [ ] **Step 1: 写失败测试**

- `input.rs`：`test_resign_cmd_spectator_none_and_player_increments_seq`：`UiState::new(1, false, cam).resign_cmd()` 返回 `Resign` 且 `seq` 递增；`spectator=true` 返回 `None`。
- `launcher.rs`：`test_wait_host_exit_no_children_is_true`；`#[cfg(unix)] test_wait_host_exit_returns_when_child_exits`：spawn `/bin/sh -c "sleep 0.05"` 加入 `ChildGuard`，`wait_host_exit(guard, 2s)` 为 `true`；另一个 `sleep 5` 用 80ms 上限返回 `false` 然后 `kill_now` 回收（避免测试泄漏）。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p client input::tests::test_resign_cmd_spectator_none_and_player_increments_seq`
Expected: 编译失败（`resign_cmd` 未定义）。

- [ ] **Step 3: 实现退出流程**

注意 LLM 模式下 `guard.children` 顺序是 `[host, 官方AI..., LLM替身]`；只杀最后一个。宿主已退出时 `wait_host_exit` 立即返回。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p client input::tests launcher::tests`
Expected: PASS。

---

### Task 6: 客户端回放控制器 `ReplayUi`（时钟/布局/纯函数）

**Files:**
- Create: `crates/client/src/replay.rs`
- Modify: `crates/client/src/main.rs`（仅加 `mod replay;`）

**Interfaces:**
- 常量 `pub const REPLAY_SPEEDS: [u64; 5] = [500, 1000, 2000, 4000, 8000];`（0.5×/1×/2×/4×/8×）。
- 纯函数：
  - `pub fn ticks_to_advance(acc: &mut f64, dt_secs: f64, speed_permille: u64, tick_hz: u32, remaining: u64, playing: bool) -> u64`：未播放返回 0；按 `dt * speed * tick_hz / 1000` 累加，整数部分为 tick 数并 clamp 到 `remaining`，扣减 `acc`；速度/频率下限保护避免除零。
  - `pub fn tick_at_timeline_x(x: f32, timeline: (f32, f32, f32, f32), total_ticks: u64) -> u64`：按 x 在进度条内比例映射 `0..=total_ticks`，越界 clamp。
  - `pub fn format_tick_time(tick: u64, tick_hz: u32) -> String`：`mm:ss`（分钟可 >59），20Hz 下 tick 20 → `00:01`。
  - `pub struct ControlLayout { pub bar: (f32,f32,f32,f32), pub play: (f32,f32,f32,f32), pub slower: ..., pub faster: ..., pub step_back: ..., pub step_fwd: ..., pub exit: ..., pub timeline: (f32,f32,f32,f32) }`；`pub fn controls_layout(screen: (f32, f32)) -> ControlLayout`（底部居中，避开左侧 236px 侧栏，所有按钮在 bar 内且互不重叠）；`pub enum ReplayControl { PlayPause, Slower, Faster, StepBack, StepFwd, Exit, Timeline }`；`pub fn hit_control(layout: &ControlLayout, mouse: (f32, f32)) -> Option<ReplayControl>`（timeline 命中需返回 `Timeline`；按钮优先）。
- `pub struct ReplayUi`：
  - `pub fn new(m: ReplayMatch) -> Result<ReplayUi, ReplayError>`：构造 `ReplayPlayer`，`playing=true`、`speed_idx=2`（1×）、`acc=0.0`、`initialized=false`。
  - `pub fn total_ticks(&self) -> u64`、`pos(&self)->u64`、`tick_hz(&self)->u32`、`is_playing(&self)->bool`、`speed_permille(&self)->u64`、`started(&self)->bool`、`end_state(&self)->Option<&EndState>`、`end_note_key(&self)->Option<&'static str>`（到末尾且无终局时：若 `eliminated()` 非空返回 `Some("replay_seat_eliminated")`，否则 `Some("replay_interrupted")`）。
  - `pub fn toggle_play(&mut self)`、`pub fn set_playing(&mut self, on: bool)`、`pub fn cycle_speed(&mut self, delta: isize)`（步进 `ReplayUi` 速度数组并夹紧）。
  - `pub enum ReplayStep { Unchanged, Frame { obs: Observation, seeked: bool } }`。
  - `pub fn advance(&mut self, dt_secs: f64) -> Result<ReplayStep, ReplayError>`：首次调用必返回 `Frame { obs: player.observation_full_ore(), seeked: true }`（让首帧立即可见）；之后仅播放中按 `ticks_to_advance` 前进，`n>0` 时 `player.seek(pos+n)` 并返回 `Frame { obs: player.observation(), seeked: false }`；到末尾自动暂停。
  - `pub fn step(&mut self, delta: i64) -> Result<ReplayStep, ReplayError>`：暂停，目标 `pos+delta` clamp，`player.seek` 后返回 `Frame { obs: observation_full_ore(), seeked: true }`。
  - `pub fn seek(&mut self, target: u64) -> Result<ReplayStep, ReplayError>`：暂停，`player.seek(target)`，`acc=0`，返回 `Frame { obs: observation_full_ore(), seeked: true }`。
  - `pub fn refresh_frame(&self) -> Observation`：`observation_full_ore()`（seek 后可重取）。
  - `pub fn draw_controls(ui: &ReplayUi, layout: &ControlLayout, lang: Lang, font: Option<&Font>)`：绘制底部回放条（tick/时间、播放暂停、单步、倍速、进度条滑块、退出按钮、末尾未终局提示文案），使用现有 `ui` 配色风格。

- [ ] **Step 1: 写失败测试（`replay.rs` `mod tests`）**

- `clock_ticks_to_advance_and_timeline`：`playing=false` → 0；1×、20Hz、dt=0.1 → 2 ticks；累加余数跨帧精确（0.03+0.03+0.04 → 2）；速度 8000+高帧率不越界且不超过 `remaining`；`tick_at_timeline_x` 中点/越界/总 tick 0 不 panic；`format_tick_time(20,20)=="00:01"`、`(0,20)=="00:00"`。
- `controls_layout_buttons_inside_bar_without_overlap`：遍历两侧屏幕尺寸（1280×720、1920×1080）断言各矩形在 bar 内、不重叠、`hit_control` 命中各按钮与 timeline/外部 `None`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p client replay::tests`
Expected: 编译失败（模块未存在）。

- [ ] **Step 3: 实现 `ReplayUi` 与测试**

使用 `engine::replay::{ReplayMatch, ReplayPlayer, ReplayStep?}`（引擎只导出 `ReplayPlayer`/`ReplayMatch`）；所有推进调用引擎 API，不在客户端模拟。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p client replay::tests`
Expected: PASS。

---

### Task 7: 回放选择模态、`--replay` 入口、Game 集成与控制条

**Files:**
- Create: `crates/client/src/replay_picker.rs`
- Modify: `crates/client/src/menu.rs`
- Modify: `crates/client/src/main.rs`
- Modify: `crates/client/src/l10n.rs`

**Interfaces:**
- `replay_picker.rs`：
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum ReplayKind { Bundle, Log }`；`pub struct ReplayEntry { pub path: PathBuf, pub kind: ReplayKind, pub name: String, pub size: u64 }`。
  - `pub fn scan_replay_entries(dir: &Path) -> Vec<ReplayEntry>`：只收 `*.match.json`（Bundle）与**没有同名 `.match.json`** 的 `*.ndjson`（Log）；按 `name` 降序；忽略目录/其他文件；不可读目录返回空 Vec。
  - `pub struct ReplayPicker { pub open: bool, pub entries: Vec<ReplayEntry>, pub scroll: usize, pub path_input: String, pub error: Option<String> }`；`pub fn new() -> Self`；`pub fn open_refresh(&mut self, dir: &Path)`。
  - `pub enum PickerAction { None, Close, Open(PathBuf) }`；`pub fn frame(picker: &mut ReplayPicker, font: Option<&Font>, lang: Lang) -> PickerAction`：模态绘制最近列表（最多可见 8 行，滚轮/PageUp/PageDown 滚动）+ 底部单行路径输入（`get_char_pressed`/Backspace/`⌘Ctrl+V` 粘贴/`⌘Ctrl+A/U` 清空）+「导入并回放」按钮 + 关闭按钮；`Enter` 提交路径（trim 后非空）、`Esc` 关闭；点击条目返回 `Open(entry.path)`；提交按钮/Enter 返回 `Open(PathBuf::from(path_input.trim()))`；不直接做文件解析，交给加载流程。
  - 辅助 `pub fn sanitize_path_input(s: &str) -> String`（去换行/控制字符、trim、长度上限 1024）便于单测。
- `menu.rs`：
  - `pub enum MenuAction { Play(Launch), Replay(PathBuf) }`；`pub async fn run(font, lang, error) -> Option<MenuAction>`（原返回 `Option<Launch>` 的调用方同步改）。
  - `MenuLayout` 新增 `replay_r` 按钮矩形；底行三按钮：开始 `start_r`、回放 `replay_r`、退出 `quit_r`，互不重叠且在面板内；点击/打开 `ReplayPicker`（菜单循环里与 AI 模态互斥，优先处理打开的 picker；`PickerAction::Open(p)` → `return Some(MenuAction::Replay(p))`；Close 关闭）。
- `main.rs`：
  - `mod replay; mod replay_picker;`；`Cfg` 增加 `pub replay: Option<PathBuf>`（`parse_args` 支持 `--replay <file>`：设 `replay=Some`、`spectator=true`、`menu=false`；usage 更新）；`#[derive(Clone)]` 可按需加在 `Cfg` 上。
  - `fn replay_net() -> Net`：空 guard、空通道、`closed=false` 的哑网络面（无子进程）。
  - `fn load_replay_offline(path: &Path) -> Result<ReplayMatch, String>`：读 `data/factions/first.toml` → `Ruleset::from_toml`；调用 `engine::replay::open_replay(path, &rules, Path::new("data/maps"))`；错误转 `l10n::fmt("replay_load_failed", &[&e.to_string()])`。
  - `async fn run_replay_load_screen(path: PathBuf, font, lang) -> Result<engine::replay::ReplayMatch, String>`：后台线程跑 `load_replay_offline`，界面显示 `replay_loading`，完成后返回。
  - `async fn run_replay_path(path: PathBuf, base_cfg: &Cfg, font, lang) -> Result<(), String>`：加载 `ReplayMatch` → 克隆 `map/rules/teams` 给 Game，`ReplayUi::new(loaded)` → 用 `replay_net()` 和调整后的 `cfg`（`spectator=true`、`slot=SPECTATOR_SLOT`、`teams=loaded.teams`、`llm=None`、`economy_seat=None`、`replay=Some(path)`）调用 `run(cfg, map, rules, net, font, lang, Some(ui)).await`。
  - `app()` 分支：`--replay` 直接 `run_replay_path`；菜单循环改为匹配 `MenuAction`：`Play(launch)` 走原启动流程，`Replay(path)` 走 `run_replay_path`，失败把错误写入 `err` 回到菜单（复用现有错误行）；`--quick` 用 `MenuAction::Play(menu::default_launch())`。
  - `run` / `Game::new` 增加参数 `replay: Option<replay::ReplayUi>`；普通调用传 `None`；Game 保存 `replay` 字段。
  - Game 集成：
    - `Game::step` 开头（取 `net.obs` 前）处理回放输入并推进：`if let Some(rp) = self.replay.as_mut() { replay_step_controls(rp, ...); match rp.advance(get_frame_time() as f64) { Ok(ReplayStep::Frame{obs, seeked}) => { if seeked { self.cache = obs_cache::ObsCache::new(&self.map); self.audio = AudioState::new(); self.disp.clear(); } *self.net.obs.lock().unwrap() = Some(obs); } Err(e) => trace(...), _=>{} } }`。seek 帧跳过后跳过本帧音效差分（可加 `skip_audio_once` 标志或重置 audio 后不调用 handle_audio_events）。
    - 回放输入：`Space` 播放/暂停；`Comma`/`Period` 单步 -1/+1 tick；`LeftBracket`/`RightBracket` 倍速 -/+；控制条按钮/进度条点击/拖动：按下 timeline → 计算目标 tick 并 `rp.seek`；拖动中实时预览目标，松开应用；`Exit` 按钮直接 `std::process::exit(0)`。控制条矩形内的指针事件在 `process_input` 开头丢弃，不传给世界/HUD（相机拖动/框选照常， spectator 已禁指令）。
    - `Game::draw` 末尾（`draw_settings_panel` 后、`defeated` 前）在 `self.replay.is_some() && !self.ui.settings_open` 时调用 `replay::draw_controls(...)`：显示 `tick pos / total`、`format_tick_time`、播放/暂停、`-1/+1`、倍速、进度条滑块、退出按钮；到末尾显示 `end_note_key()` 对应文案（`replay_interrupted` / `replay_seat_eliminated`）；终局横幅继续由现有 `net.end`/`obs.end_state` 驱动。
    - 普通旁观/玩家行为不变（`replay=None`）。
- `l10n.rs` 新增键（中英成对进 `STRINGS`，key 固定为）：`menu_replay`、`replay_title`、`replay_loading`、`replay_load_failed`、`replay_empty`、`replay_import`、`replay_import_hint`、`replay_path_placeholder`、`replay_play`、`replay_pause`、`replay_step_back`、`replay_step_fwd`、`replay_exit`、`replay_interrupted`、`replay_seat_eliminated`、`replay_pos`（`tick {0} / {1}`）、`replay_kind_bundle`、`replay_kind_log`、`replay_close`。倍速按钮显示由数字 + `×` 拼出，不需要额外 key；`replay_pos` 用 `l10n::fmt_lang`，其余用 `l10n::ui`。

- [ ] **Step 1: 写失败测试**

- `replay_picker.rs`：`scan_replay_entries_prefers_bundle_and_hides_duplicate_ndjson`（临时目录造 `a.match.json`、`a.ndjson`、`b.ndjson`、`b.handshake.json`、`b.replay.json`、`c.match.json` → 仅 `c.match.json`、`a.match.json`、`b.ndjson`，按名降序、含大小/kind）；`sanitize_path_input_strips_controls_and_trims`。
- `menu.rs`：`test_menu_layout_buttons_fit_without_overlap`（start/replay/quit 在面板内互不重叠，状态行不压按钮）。
- `main.rs` 测试：`test_replay_cli_arg_sets_spectator_and_disables_menu`（`parse_args` 解析 `--replay x.match.json` 后 `replay.is_some()`、`spectator`、`!menu`）。
- `l10n.rs` key 表测试自动覆盖新增键。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p client replay_picker::tests::scan_replay_entries_prefers_bundle_and_hides_duplicate_ndjson`
Expected: 编译失败（模块/菜单返回类型未改）。

- [ ] **Step 3: 实现 picker、菜单返回类型、加载流程、Game 回放集成**

复用 menu 现有 `button/panel/hit` 风格与 ai 模态的输入/粘贴逻辑；加载线程用 `std::sync::mpsc` 脱离后台；回放不出音频/指令泄漏到世界。注意 `run_launch_screen`/`run` 调用点同步新签名。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p client`
Expected: 全部 PASS（含既有 menu/launcher/l10n/input 测试）。

---

### Task 8: 文档、端到端验证与交接

**Files:**
- Modify: `README.md`（回放章节改为真实录制/对局包/回放入口；模块地图/命令参数同步）
- Modify: `docs/AGENT_HANDOFF.md`（新增本特性一节：开关、文件格式、版本未变、限制与验证）
- Modify: `crates/client/src/main.rs` usage 文本

- [ ] **Step 1: 更新 README/HANDOFF/usage**

README 4.5 回放：不再是「仅测试驱动」；说明菜单录制开关、`*.replay.json`、`*.match.json`、`client --replay <file>`、回放控制；HANDOFF 记录旁车不放 handshake 的 64KiB 原因、`--stop-on-seat-leave` 语义、不升版本的原因。

- [ ] **Step 2: 全量验证（一条命令拿结果）**

Run: `cargo test --workspace 2>&1 | grep -E "^test result|FAILED|error\["`
Expected: 全部 `ok`、0 failed、无 error；`golden_hash` 通过（模拟未变）。

Run: `cargo build --release --workspace`
Expected: 成功。

Run: `python3 bots/examples/python_miner/main.py --selftest; python3 bots/llm_commander/main.py --selftest`
Expected: 全部 OK（握手元数据未被污染）。

- [ ] **Step 3: 端到端冒烟**

按脚本/客户端路径验证：
1. 用真实客户端或构造命令跑一局录制（录制开）：`out/matches/` 出现 `<stem>.handshake.json`（不含 `map_toml`、≤64KiB）、`<stem>.replay.json`、`<stem>.ndjson`、`<stem>.match.json`。
2. 删除/移动原随机地图文件（或把 `.match.json` 拷到别处）后，`target/release/client --replay <stem>.match.json` 能加载并播放（可截图/日志确认首帧与终局）。
3. 篡改 `*.match.json` 一个字符再加载 → 客户端显示加载失败错误而非崩溃。
4. 录制关闭开局 → 只出现握手元数据，无 `.ndjson`/`.replay.json`/`.match.json`。
5. 5 席 FFA 中途退出（或 Resign）→ 宿主停止、日志 flush、生成 `.match.json`，回放显示未终局/出局提示。

- [ ] **Step 4: 汇报改动**

按项目规则不自动 commit：汇总修改文件、测试结果与手动检查结果给用户。
