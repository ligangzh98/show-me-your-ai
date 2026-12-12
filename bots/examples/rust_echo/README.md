# rust_echo —— 进程外 Bot 示例（echo）

最小示例 Bot：收到观察后回一条无害 `Stop` 指令——只走通
**「收观察 → 发指令 → 进日志」** 链路，不实现 AI。实现见
`crates/bot_sdk/src/echo.rs`（`EchoBot`），线格式/连接层见
`crates/bot_sdk/src/connection.rs`。

## 写一个 Bot 要知道的三件事

1. **线格式是 NDJSON**：每行一个 JSON 对象（UTF-8），世界量整数、禁浮点、
   `|v| ≤ 2^53`。成帧（行切分、逐行 parse、错误 → `BotError::Framing`）由
   `bot_sdk` 连接层负责，Bot 只管「收 [`Observation`] → 发 [`PlayerCommand`]」。
2. **`seq` 严格递增**：每席位从发送侧单调递增（示例从 1 起）；`seq ≤` 引擎
   水位的重传幂等丢弃（记空操作）。
3. **指令每 tick 生效（N = 1）**：`send` 只是入队，引擎下一 `step()` 按
   `(player_id, seq)` 规范序生效——与网络到达序无关。

## 用法 A：内存直连（集成测试主路径，不起真实 TCP）

```rust
use bot_sdk::{connect_memory, EchoBot};
use engine::{Engine, EngineConfig, MapState, Ruleset, Session};

let mut engine = Engine::new(
    EngineConfig::default(), 0xDEAD_BEEF, MapState { cells: vec![] }, Ruleset::default(),
)?;
let mut conn = connect_memory(&mut engine, Session::bot_player(0))?;
let mut bot = EchoBot::new(0);
// 每 tick：收观察 → 出指令 → 宿主侧提交 → 步进
let obs = conn.recv_obs()?;          // 占位帧（Task 18 填实真观察源）
conn.send(bot.reply(&obs))?;         // 无害 Stop
conn.flush_to(&mut engine)?;         // 宿主侧 Engine::submit（会话校验同 TCP 路径）
engine.step();
```

## 用法 B：真实 TCP（手动冒烟）

```sh
cargo run -p bot_sdk --bin echo_bot -- --addr 127.0.0.1:9999 --slot 0
```

连接后先交换握手（`Handshake` 逐字段校验，不符拒连），随后每收到一行观察
JSON 就回一行指令 JSON，对端关闭即正常退出。

> **M0 状态**：宿主侧 TCP 监听属 Task 22（`--bots`/`--map` 旗标 Task 13/22 再加），
> 当前无头宿主（`crates/engine/src/bin/headless.rs`）只接 `--seed --ticks --log`
> 并跑 0 个 Bot；本命令需与宿主 TCP 侧配套后方可手动冒烟。确定性链路
> （收观察→发指令→进日志→回放逐 tick 哈希一致）的验收在
> `crates/engine/tests/integration/headless.rs`（M0 验收闸）。

[`Observation`]: https://docs.rs/protocol  # protocol::types::Observation（本仓 crates/protocol）
[`PlayerCommand`]: # protocol::types::PlayerCommand（本仓 crates/protocol）
