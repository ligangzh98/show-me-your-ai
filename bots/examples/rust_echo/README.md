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

观察帧由**宿主侧**每 tick 推入席位队列（`Engine::push_observation`），
内存连接 `recv_obs` 出队；指令入本地 FIFO，宿主侧 `flush_to` 提交进引擎。

```rust
use bot_sdk::{connect_memory, EchoBot};
use engine::{m0_map, m0_rules, Engine, EngineConfig, Session};

let mut engine = Engine::new(EngineConfig::default(), 0xDEAD_BEEF, m0_map(), m0_rules())?;
let seat = Session::bot_player(0);
let mut conn = connect_memory(&mut engine, seat.clone())?;
let mut bot = EchoBot::new(0);

// 宿主生产者：开局首帧 + 每 tick step() 后推帧（满则丢新帧、模拟不阻塞）。
let obs = engine.observation(seat.slot, seat.role.clone());
engine.push_observation(&seat.obs_queue, obs);

// 消费侧：出队观察 → 出指令 → 宿主提交 → 步进。
let obs = conn.recv_obs()?.expect("宿主已推帧");
conn.send(bot.reply(&obs))?; // 无害 Stop
conn.flush_to(&mut engine)?; // 宿主侧 Engine::submit（会话校验同 TCP 路径）
engine.step();
```

## 用法 B：真实 TCP（手动冒烟）

```sh
# 宿主（另一个终端；--seats 1 缺省空图示例）
cargo run -p engine --bin tcp_host -- --listen 127.0.0.1:9999 --seats 1 \
  --seed 7 --ticks 200 --log /tmp/echo.ndjson --fast

# Bot
cargo run -p bot_sdk --bin echo_bot -- --addr 127.0.0.1:9999 --slot 0
```

连接后先交换握手（`Handshake` 逐字段校验，不符拒连），随后每收到一行观察
JSON 就回一行指令 JSON，对端关闭即正常退出。

> **宿主状态**：`tcp_host` 已实现（`crates/engine/src/tcp_host.rs`）。缺省空图
> （`m0_map`/`m0_rules`）下 echo_bot 的握手哈希与实际地图哈希不一致会拒连；
> 真实对局请用 `--map data/maps/duel_64.toml` 并让 Bot 从同一数据表生成握手。
> 确定性链路（收观察→发指令→进日志→回放逐 tick 哈希一致）的自动化验收在
> `crates/engine/tests/integration/headless.rs`（M0 验收闸）。

[`Observation`]: https://docs.rs/protocol  # protocol::types::Observation（本仓 crates/protocol）
[`PlayerCommand`]: # protocol::types::PlayerCommand（本仓 crates/protocol）
