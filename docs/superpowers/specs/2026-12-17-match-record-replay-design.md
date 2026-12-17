# 对局录制、单文件对局包与回放设计

日期：2026-12-17。状态：已批准（2026-12-17）。
相关：`docs/AGENT_HANDOFF.md`、`crates/engine/src/log.rs`、`crates/engine/src/tcp_host.rs`、
`crates/client/src/{menu,launcher,main}.rs`。

## 意图与目标

1. 开局前可选择是否录制完整对局（菜单开关，默认开）。
2. 对局结束（胜利/平局/认输/断线/超时，或达到 tick 上限）时正常收尾并停止录制。
3. 保留逐 tick 权威指令日志；回放与 `engine::replay` 同一口径，可暂停、倍速、单 tick
   步进、拖动进度条，纯旁观上帝视角。
4. 录制时旁车保存地图快照；对局正常结束时把日志与旁车打包成**一个对局文件**
   （`*.match.json`）。该文件可直接导入/回放，不依赖 `data/maps/gen_*.toml` 是否还在。
5. 不改变模拟规则、指令协议、世界哈希。

## 非目标

- 不做跨引擎版本兼容回放：`engine_version` / `ruleset_hash` / `map_hash` / 换算口径任一不符
  仍按既有设计拒绝，并给出明确原因。
- 不内嵌规则表快照（规则表变化后旧录像按版本门禁拒绝）。
- 不做视频导出、云分享、联网回放。
- 不改 `.ndjson` 日志格式（`LOG_FORMAT` 保持 3），不改 `.handshake.json` 的既有字段与大小。
- 不引入新的 crate 依赖（不引 zip/rfd 等）。

## 方案选择

### A. 旁车文件（采纳）

- 录制开启时，除 `*.ndjson` 外再写一个旁车 `*.replay.json`（地图 TOML 快照 + 来源路径）。
- 正常结束时把 `*.ndjson` + `*.replay.json` 打成单个 `*.match.json`（JSON 容器，不压缩）。
- 沿用 `.ndjson` / `LogMeta` 的严格版本门禁与 crc 校验；旧录像（无旁车）可按 `map_hash`
  在 `data/maps/` 找地图兜底。

**重要修正**：地图快照**不放进 `.handshake.json`**。Python 示例 Bot 与 LLM Bot 会把
`--meta` 读到的整个 JSON 原样当作 TCP 握手发出，宿主握手单行上限
`MAX_LINE_BYTES = 64 KiB`；地图 TOML 为 37–148 KiB，塞进握手元数据会导致握手超长被拒。
`.handshake.json` 保持现有握手字段不变；录制旁车用独立文件 `*.replay.json`。

### B. 地图内嵌进 `.ndjson` 头部（不采纳）

需扩 `LogMeta`/`parse_header` 并升 `LOG_FORMAT` 与引擎版本，旧录像被拒载，测试夹具大改；
头部单行 40–150 KiB 不利 `jq`/脚本处理。单个 `.match.json` 由方案 A 的打包阶段满足。

### 回放运行方式

- **客户端内嵌引擎回放（采纳）**：客户端已链接 `engine`；引擎新增回放播放器 API，
  客户端只负责驱动播放、接收旁观 `Observation` 喂给现有 `Game`/渲染，不写模拟逻辑。
- tcp_host 回放服务器模式（不采纳：多进程 + 新协议通道，收益低）。
- 离屏渲染成视频（不采纳：不能交互、文件大）。

## 录制开关与生命周期

### 菜单

- 现有「日志」行改为：`录制对局  [开 / 关]  out/matches/<时间>-seed<随机>`；
  默认**开**，不持久化（每次启动默认开）。`Launch` 增加 `record: bool`；
  `default_launch()`（`--quick`）`record = true`。
- 新增「回放对局」按钮（见下文回放界面）。

### 宿主命令行与库 API

`tcp_host` 二进制：

- `--log <out.ndjson>` 改为**可选**：缺省 = 不录制（不创建/追加 `.ndjson`，也不写
  `.replay.json`、不打包）。
- 新增 `--meta <out.handshake.json>`：握手元数据路径。缺省时若给了 `--log` 则沿用
  `log.with_extension("handshake.json")`（兼容现有脚本）；既无 `--log` 又无 `--meta`
  则不写元数据文件。
- 新增 `--bundle`：录制结束且 `run_tcp_host` 正常返回后，自动生成 `*.match.json`。
  客户端启动器在录制开启时总是传 `--log` + `--meta` + `--bundle`；录制关闭时只传
  `--meta`（Python/本地 AI Bot 仍需要握手元数据）。批量脚本默认不传 `--bundle`，
  避免 `out/analysis/` 体积翻倍；需要时手动加。
- 新增 `--stop-on-seat-leave <slot>`（客户端启动器始终传真人席位号，`--human-slot`
  同值；脚本不传则行为不变）：主循环跳出条件追加「该席位已被淘汰
  （`engine.eliminated().contains_key(&slot)`）或已记录离场（`kicked`）」。
  - 用于多席位（5 席 FFA / 1v4）：真人 `Resign`/断线只淘汰自己，引擎不产出
    `end_state`，其余 AI 仍会打很久；该开关让宿主立即停止推进、flush、走正常收尾并
    打包（日志无 `end_state`，回放标注「未终局 / 席位已出局」），客户端不必等 AI 打完。
  - 单人 1v1 正常终局时 `end_state` 先触发，行为不变；真人被 AI 淘汰时也按此停止
    （与「真人出局不做死后观战」既有口径一致）。
- 启动器始终为每次开局规划 `<stem>.handshake.json` 与（录制时）
  `<stem>.replay.json` / `<stem>.ndjson` / `<stem>.match.json`，路径沿用
  `out/matches/<unix>-seed<seed>`。

引擎库 `tcp_host`：

- 旧 `run_tcp_host` / `run_tcp_host_with_human_slots` 签名与行为保留（等价录制开启）。
- 新增可选日志入口（内部核心 `log_path: Option<&Path>`，由新公开函数暴露给 bin）：
  `None` 时不创建 `CommandLog`、不 `append_tick`，其余帧推送/收尾/摘要不变。
- 录制路径每 tick `append_tick` 后立即 `flush`（20 次/秒，开销可忽略），保证强杀/断电时
  已完成 tick 都是完整行；未完成的残行仍按既有加载器规则拒绝。`--fast`/无头/测试路径
  的 20 tick 批量 flush 不变。

### 停止与收尾

- **正常终局**：`engine.end_state().is_some()` → 跳出循环 → `log.flush()` → 最终帧 →
  排空连接 → 返回；bin 在返回后（`--bundle` 且录制开启）读取日志与旁车生成
  `*.match.json`。打包失败只打印警告，不改变宿主退出码（两份原始文件仍可回放）。
- **达到 `--ticks` 上限**：同上正常收尾并打包；回放时无 `end_state`，标注「未终局」。
- **对手 Bot 退出/断线**：宿主既有 EOF/写失败 → `kick_seat` → `disconnect` → 终局 →
  正常收尾打包，无需额外处理。
- **人类模式点「退出游戏」**（设置面板二次确认，任何席位模式下都走同一套收尾）：
  - 对局尚未终局且自己尚未出局：通过既有指令通道发送一条 `Resign`（带下一个
    `seq`/当前 tick）；若已终局/已出局则无需再发。
  - 之后**无条件等待宿主子进程退出**（即使客户端已经看到 `EndState` 横幅也要等）：
    宿主可能仍在排空连接，且 `*.match.json` 是在 `run_tcp_host` 返回后由宿主 bin
    写出的；客户端先 kill 会丢掉对局包。等待期间显示/记录「正在保存对局…」，
    上限 5 秒（覆盖 3 秒排空截止 + 打包时间），超时才 fallback `ChildGuard::kill_now()`。
  - 人类席位 `Resign` → 1v1 正常 `end_state`；5 席 FFA / 1v4 由
    `--stop-on-seat-leave` 触发停止（无 `end_state`），两种都会 flush + 打包后退出。
  - 宿主退出后再清理剩余 Bot 子进程并退出客户端。
- **本地 AI 代打模式点「退出游戏」**（客户端只旁观）：终止替身 Bot（真人席位的
  LLM Bot 子进程，守卫里最后压入的子进程）→ 宿主检测到该席位 EOF →
  `disconnect`（1v1 产生终局；多席位由 `--stop-on-seat-leave` 停止）→ flush + 打包 +
  退出；同样**始终等待宿主退出**（上限 5 秒）后再清理退出，超时 fallback 强杀。
  不杀官方 AI 对手进程，避免出现多方同 tick 断线平局。
- **强制关闭/崩溃**：已 flush 的完整 tick 仍是合法前缀，可由旁车/地图扫描加载回放，
  但不会有 `*.match.json`，终局横幅位置标注「录制中断」。不承诺自动补打包。

## 旁车与对局包格式

### 旁车 `<stem>.replay.json`（录制开启时，宿主启动时写）

```json
{
  "format": "show-me-your-ai/replay-meta",
  "format_version": 1,
  "created_unix": 1797500000,
  "map_path": "data/maps/gen_1797500000-seed123.toml",
  "map_toml": "<地图 TOML 原文>"
}
```

- 由 `tcp_host` bin 在写 `.handshake.json` 的同一位置、同一时刻写入；`map_toml`
  保存 `--map` 文件的原文（`--map` 缺省的 M0 空图可存 `MapData::to_toml("m0")`）。
- 反序列化 `deny_unknown_fields`；`format` / `format_version` 不符拒绝。
- 加载时 `MapData::from_toml(map_toml)` 并校验 `hash() == 日志头 map_hash`。
- 不进入 `.handshake.json`，不影响任何 Bot 握手。

### 对局文件 `<stem>.match.json`（正常结束时自动生成）

```json
{
  "format": "show-me-your-ai/match-file",
  "format_version": 1,
  "created_unix": 1797500000,
  "log_blake3": "<blake3(NDJSON 文本字节) 的 hex>",
  "meta": { ... 与旁车相同的 replay-meta 对象 ... },
  "log": "<完整 NDJSON 日志原文>"
}
```

- 引擎统一提供打包/读取函数（放在 engine 新模块，如 `replay.rs`），宿主 bin 与客户端共用。
- 读取校验：严格字段（`format`、`format_version`）、`log_blake3` 与 `log` 字节一致、
  `meta` 合法且地图哈希匹配日志头；随后走与旁车相同的日志严格校验与回放校验。
- 不压缩、零新依赖；一局约 2–3 MB。后续如需压缩只升 `format_version`，不影响日志格式。

## 回放加载

引擎新增统一加载入口（例如 `ReplayMatch::open(path)`）：

1. 识别文件：
   - `*.match.json`：按对局包解析并取出 `log` 文本与旁车；
   - `*.ndjson`：读日志文本；优先读同 stem 的 `*.replay.json` 旁车；没有旁车则回退：
     扫描 `data/maps/*.toml`，解析 `MapData::from_toml` 后比较 `hash() == 日志头 map_hash`
     （跳过解析失败文件）；找不到则报「缺地图」并给出 `map_hash`。
2. 规则表仍取当前 `data/factions/first.toml`（与 `load_data` 同一数据根解析）。
3. 从日志头构造期望 `LogMeta` 并严格校验：`engine_version == ENGINE_VERSION`、
   `ruleset_hash == 当前 rules.hash()`、`map_hash == 地图.hash()`、`tick_hz == rules.tick_hz`、
   `coord_scale`、`unit_table_version`、`log_format == LOG_FORMAT`、`teams` 与地图席位数
   一致。不符按 `LogError` 语义拒绝（附用户可读原因，如引擎/规则/地图不匹配）。
4. `CommandLog` 新增从内存文本解析的入口（`parse(text, expect)`；`open` 复用之），
   继续执行完整 crc/行序/截断校验。
5. 用既有 `replay()` 语义做一次完整预校验（逐 tick 账本一致，确认不是坏日志），
   通过后才允许播放；预校验失败展示错误。

几何/数据兼容：当前 0.40.0 的日志在规则表/地图未变时可加载；正式实现不改模拟行为，
`golden_hash` 不变，因此**不升** engine（保持 0.40.0）/ protocol / `LOG_FORMAT` / 哈希域版本。

## 回放播放器 API（engine）

新增 `ReplayPlayer`（engine 新模块）：

- 状态：只读日志 tick 数组、当前 `Engine`、当前位置 `pos`（0..=total_ticks，0 = 初始世界，
  `pos = k` 表示已应用前 k 条 tick 记录）、已挂载 `Session` 集合。
- `step_forward()`：取第 `pos` 条记录 → 对每个 `applied` 指令按首次出现挂载
  `Session::bot_player` 并 `submit` → 对 `disconnected` 调 `mark_disconnected` →
  `engine.step()` → 校验 `last_tick_record` 的 `tick/applied/disconnected` 与日志一致
  （不一致按 `ChecksumMismatch` 报错中止）→ `pos += 1`。
- `seek(target)`：向前逐 tick 快进（同样做账本校验）；向后则用相同 seed/map/rules/teams
  重建 `Engine` 从 0 快进到目标。`step`/`seek` 内部不产出中间观察帧。
- `observation()`：`engine.observation(REPLAY_VIEWER_SLOT=8, Role::Spectator)`（上帝视角，
  全图）；首帧用 `observation_full_ore` 初始化矿量缓存。
- `end_state()` / `interrupted()`：`pos == total_ticks && end_state.is_none()` 表示中断/
  未终局。
- 客户端每帧只根据回放时钟决定是否推进、取得当前 `Observation` 写入现有 `net.obs`
  入口；`ObsCache` 在 seek 后重置差分与音效抑制，避免拖动进度条触发大量 EVA/枪声。

## 客户端回放界面

- `client --replay <路径>`：直接打开任意 `.match.json` 或 `.ndjson`（外部文件导入入口），
  不启动任何子进程。
- 菜单新增「回放对局」按钮 → 打开回放选择模态：
  - 列出 `out/matches/` 下最近的 `*.match.json`，以及无同名 `.match.json` 的 `*.ndjson`
    （按文件名倒序、可滚动），显示类型（对局文件 / 原始日志）与文件大小；
  - 「导入对局文件…」按钮打开单行路径输入（支持 `⌘/Ctrl+V` 粘贴），输入/粘贴任意路径后
    回车直接加载；加载失败（缺失/损坏/版本或规则或地图不符/截断/校验失败）回到主菜单
    既有错误行显示原因，可再次点「回放对局」重选；
  - 把对局文件放进 `out/matches/` 后也会自动出现在列表。
- 回放画面复用现有旁观渲染、HUD、小地图、终局横幅（`spectator=true`、不显示 AI 面板、
  禁指令/F10 无效、选中与相机操作照常）：
  - 底部回放控制条：`tick X / N` 与时间（按 `tick_hz`）、播放/暂停、倍速
    （0.5× / 1× / 2× / 3×，沿用 `ui::SPEED_STEPS` 档位或等价按钮）、`-1` / `+1` tick
    单步、可点击/拖动的进度条、「退出回放」按钮；
  - 键盘：`Space` 播放/暂停、`,` / `.` 单 tick 后退/前进、`[` / `]` 调倍速；
  - 播放到末尾停在最终帧并显示终局横幅；无终局时显示「未终局 / 录制中断 / 席位已出局」
    提示（可按回放引擎的 `eliminated` 状态区分是否有人已出局）；
  - 加载对局时显示「加载对局中…」（预校验在后台线程，避免卡住渲染）。
- 全部新增文案走 `l10n`（中英成对，锁表测试覆盖）；菜单布局纯函数测试同步更新。

## 测试计划

- engine：
  - 旁车 / 对局包序列化往返；格式/版本/`log_blake3`/损坏日志拒绝；地图快照哈希不匹配拒绝；
  - `CommandLog::parse` 与 `open` 同口径（截断/crc/版本）；旧日志无旁车时按 map 扫描；
    engine_version/ruleset_hash 不符拒绝；
  - `ReplayPlayer`：逐步/向前 seek/向后 seek 与原 `replay()` 的终局一致；账本不符报错；
    观测帧为旁观全图；中断日志 `interrupted=true`；
  - `tcp_host` 无日志运行（不创建 ndjson/旁车）；录制路径每 tick flush；正常结束后生成
    `.match.json` 且可被加载回放；打包失败不改变退出码（可用临时目录注入）；
    `--stop-on-seat-leave` 在多席位下于指定席位被淘汰/离场后停止、无 `end_state`
    仍 flush + 打包且可加载；脚本未传该开关时多席位行为不变。
- client：
  - `Launch.record` 默认/切换；菜单布局不重叠；回放列表扫描（优先对局包、隐藏有包的
    ndjson）；控制条/速度/时间换算纯函数；回放输入不入指令队列；l10n 完整性。
- 现有 `cargo test --workspace`、golden_hash 全绿；Python 两个 `--selftest` 不受
  `.handshake.json` 影响。
- 冒烟：脚本跑一局产生 `ndjson + replay.json + handshake.json + match.json`，删掉原地图
  副本后直接用 `client --replay <match.json>` 加载（可加无窗口/截图冒烟或单测覆盖加载）。

## 留给实现者的决定

- 新 engine 模块的具体文件划分/类型命名（只要职责与上述契约一致）。
- 回放控制条的具体像素布局与配色（沿用现有 HUD 风格）。
- 预校验耗时若在超大对局上明显，可按 `ReplayPlayer` 边播边校验或加进度条，但加载失败
  前不得静默继续。
