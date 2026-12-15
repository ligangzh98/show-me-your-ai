# P2 TCP 宿主与网络健壮性

> 读本文件前先读 [README.md](README.md) §4、§5。
> 本阶段文件所有权：`crates/engine/src/tcp_host.rs`、`crates/engine/src/session.rs`、`crates/engine/src/bin/tcp_host.rs`、`crates/bot_sdk/src/connection.rs`。
> 除 H5、H7（改变"哪些指令生效"）随 V1 批次一起发布外，其余 Task 不改世界演进、不升引擎版本。

**冷启动只需读**：`crates/engine/src/tcp_host.rs:79-130`（常量与辅助）、`:228-510`（`run_tcp_host` 主体）、
`:527-860`（握手、发送/读线程）、`crates/engine/src/session.rs:30-200`。

**测试方式**：`tcp_host.rs` 底部已有 `#[cfg(test)] mod tests`，含内存读写桩（`test_silent_connection_is_not_disconnected` 里的自定义 `Read`/`BufRead`）。
新逻辑一律抽成纯函数或可注入 `Read`/`Write` 的函数，在这里写单测；**不要**在测试里起真实对局等时间。
需要真实 socket 的用例用 `TcpListener::bind("127.0.0.1:0")`，总时长控制在 2 秒内。

---

## Task H1：读端断开事件不再因通道满而丢失（审查 B6）

**问题**：`send_event`（`tcp_host.rs:170-183`）遇到 `TrySendError::Full` 返回 `Ok(())`，事件被丢弃。
读线程（`spawn_reader`，约 836-860 行）发完 `Closed` 就 `return`。通道恰好满时，断开的席位永远不会被
`mark_disconnected`，对局只能拖到软超时。写失败已有 `write_failed` 集合兜底，读端没有。

**设计**：仿照 `write_failed`，新增 `closed: Arc<Mutex<BTreeSet<PlayerId>>>`：
- 读线程在**发 `Closed` 事件之前**先 `closed.lock().insert(slot)`；
- 主循环每 tick 在处理 `write_failed` 兜底的位置，同样消费 `closed` 集合（调用 `kick_seat`，打印"离场（兜底）"）；
- `kick_seat` 本身幂等，重复处理无副作用。

**Files**：Modify `crates/engine/src/tcp_host.rs`（`run_tcp_host`、`start_seat`、`spawn_reader` 签名加参数）。

**测试**：
```rust
#[test]
fn test_closed_seat_recorded_even_when_event_channel_full() {
    // 1. sync_channel(1)，先塞满一条 Cmd。
    // 2. 用 test_eof_is_disconnected 里的 EOF 读桩驱动 spawn_reader（或把读循环抽成
    //    fn reader_loop<R: BufRead>(r, slot, tx, closed, dropped) 便于直接调用）。
    // 3. 断言 closed 集合包含 slot。
}
```
建议把 `spawn_reader` 的循环体抽成 `fn reader_loop(...)`，`spawn_reader` 只负责 `thread::spawn`，便于测试。

**建议 commit**：`fix(host): 读端断开事件写入兜底集合，通道满时不再丢失`

---

## Task H2：每席位独立事件通道，单个 Bot 刷屏不影响他人（审查 B7）

**问题**：所有席位共用一条 `sync_channel(EVENT_CHANNEL_CAP = 4096)`（`tcp_host.rs:251`），读线程 `try_send` 满即丢。
一个 Bot 在 50 ms 内发 4096 行就能挤掉其他席位的指令（不进日志、对方不知道）；主循环 `while let Ok(evt) = evt_rx.try_recv()`
（约 376 行）没有处理上限，刷屏够快时 tick 推进不了。

**设计**：
1. 每个席位一条 `sync_channel::<PlayerCommand>(SEAT_CMD_CHANNEL_CAP)`，`SEAT_CMD_CHANNEL_CAP = 4096`。
2. 读线程对自己的通道用**阻塞** `send`：刷屏的 Bot 只会把自己的 TCP 接收缓冲塞满、被自己的背压拖慢，不影响别人。
   主循环结束时 drop 所有接收端，阻塞的 `send` 返回 `Err`，读线程退出。
3. `Closed` / `WriteFailed` 不再走事件通道，只走 H1 的 `closed` 集合与现有 `write_failed` 集合。`SeatEvent` 枚举可删除。
4. 主循环每 tick 按席位号升序，从每个席位通道最多取 `PER_SEAT_DRAIN_PER_TICK = 2048`（等于 `intake` 的硬护栏）条，
   剩余留到下一 tick。席位处理顺序不影响结果（引擎按 `player → seq` 规范序应用），升序只是为了日志可读。
5. `dropped_events` 计数与告警改为"某席位读端被背压阻塞超过 1 秒"时打印一次（可选；不做也行，阻塞本身不丢数据）。

**Files**：Modify `crates/engine/src/tcp_host.rs`（`Seat` 结构加 `cmd_rx`、`run_tcp_host` 主循环、`start_seat`、`spawn_reader`）。

**测试**：
- `test_flooding_seat_does_not_starve_others`：把"每 tick 从多个接收端取指令"的逻辑抽成
  `fn drain_seat_commands(rxs: &[(PlayerId, Receiver<PlayerCommand>)], cap: usize) -> Vec<(PlayerId, PlayerCommand)>`；
  席位 0 塞 10 000 条、席位 1 塞 3 条，调用一次 → 席位 1 的 3 条全部在结果里，席位 0 恰好 `cap` 条。
- 现有 `test_eof_is_disconnected`、`test_write_failure_kicks_and_stops_frames` 改造后保持通过。

**建议 commit**：`fix(host): 每席位独立指令通道，限制每 tick 处理量`

---

## Task H3：握手使用总截止时间；旁观线程可被及时停止（审查 B8 前半）

**问题**：
- `prepare_connection`（约 527-575 行）设置 `set_read_timeout(HANDSHAKE_READ_TIMEOUT = 5s)`，这是**单次 read** 的超时。
  `read_line_limited`（约 677 行）按块循环读：对端每 4 秒发 1 字节、最多 64 KiB，握手能拖几十小时。
- 开局前 accept 循环在主线程**同步**握手，`deadline` 只在两次 accept 之间检查，所以一个慢连接能让开局前阶段越过 `ACCEPT_TIMEOUT`。
- 对局开始后的旁观 accept 线程同样同步握手；收尾时 `spec_handle.join()`（约 481 行）会因此永不返回，宿主进程退不出去。

**设计**：
1. `read_line_limited` 增加 `deadline: Instant` 参数。每次 `fill_buf` 前：
   ```rust
   let left = deadline.saturating_duration_since(Instant::now());
   if left.is_zero() { return Err(io::Error::new(io::ErrorKind::TimedOut, "握手总时长超限")); }
   stream.set_read_timeout(Some(left.min(HANDSHAKE_READ_TIMEOUT)))?;
   ```
   因为 `read_line_limited` 是泛型 `R: BufRead`，设置超时的动作放在调用方：把"每读一块前回调一次"抽成闭包参数
   `before_read: &mut dyn FnMut(Duration) -> io::Result<()>`，测试里传空闭包。
   新常量 `HANDSHAKE_TOTAL_TIMEOUT = Duration::from_secs(10)`。
2. 开局前 accept：每个新连接单独起一个握手线程，结果经 `mpsc::channel::<Result<Prepared, (String, TcpStream)>>` 回到主线程；
   主线程循环 `accept`（非阻塞）+ `try_recv` 握手结果 + 检查 `deadline`。超过 `ACCEPT_TIMEOUT` 时直接返回错误，不等握手线程（它们自己会在 10 秒内超时退出）。
3. 旁观 accept 线程：握手同样走总截止时间；循环里检查 `shutdown` 标志。收尾时不再无条件 `join`：
   ```rust
   shutdown.store(true, Ordering::SeqCst);
   join_with_timeout(spec_handle, Duration::from_secs(1)); // 超时就放弃（线程是 detach 语义，进程退出时回收）
   ```
   `join_with_timeout` 用 `JoinHandle::is_finished()`（Rust 1.61+）轮询实现，每 20 ms 检查一次，最多 1 秒。

**Files**：Modify `crates/engine/src/tcp_host.rs`。

**测试**：
- `test_read_line_limited_respects_total_deadline`：读桩每次 `fill_buf` 返回 1 字节、无换行；`deadline = now + 50ms`，
  且 `before_read` 闭包里 `thread::sleep(10ms)` 模拟慢速；断言约 50–100 ms 内返回 `TimedOut`。
- `test_slow_handshake_does_not_block_accept_deadline`：真实 socket。`ACCEPT_TIMEOUT` 在测试里需要可注入（把常量改为 `run_tcp_host` 的配置项或测试专用函数参数），
  设为 300 ms；一个客户端连上后每 100 ms 发 1 字节；断言 `run_tcp_host` 在 1 秒内返回"等待参赛席位连接超时"。
  如果把超时做成参数改动太大，至少保留第一个单测，并手动验证第二个场景（记录在 commit message 里）。

**建议 commit**：`fix(host): 握手总时长上限，开局前握手并行化，旁观线程限时回收`

---

## Task H4：收尾排空有总截止时间（审查 B8 后半）

**问题**：收尾先 join 发送线程，再关闭正常席位 socket（约 483-505 行）。`WRITE_TIMEOUT = 2s` 是单次 write 超时，
对端每 1.9 秒读一点，一帧 100 KB 的观察就能拖很久，宿主退不出去。

**设计**：
```rust
const DRAIN_DEADLINE: Duration = Duration::from_secs(3);
let drain_until = Instant::now() + DRAIN_DEADLINE;
// 1. 照旧先 shutdown 已踢/写失败席位。
// 2. 轮询所有 writer.is_finished()，直到全部结束或到达 drain_until。
// 3. 到期仍未结束：对所有席位 stream.shutdown(Shutdown::Both)，再 join（此时 write 会立即报错返回）。
// 4. 读线程同理：shutdown 后 join。
```

**测试**：`test_shutdown_finishes_within_deadline_with_slow_reader`：真实 socket，客户端握手后从不读；
宿主跑 `--ticks 40 --fast` 等价配置（直接调用 `run_tcp_host`，`realtime=false`）；断言整体返回时间 < 6 秒。
（大观察帧会塞满对端接收缓冲，从而触发慢写；若本机缓冲太大触发不了，可在测试里把客户端接收缓冲设小：`socket2` 不在依赖里就跳过此设置，接受测试只验证"不挂死"。）

**建议 commit**：`fix(host): 收尾排空设 3 秒总期限，超时强制关闭连接`

---

## Task H5：只有真人席位可以改游戏速度（审查 D3，随 V1 发布）

**问题**：`tcp_host.rs:385-395`，任何参赛席位提交 `SetSpeed` 都会改全局 pacing。Bot 能把真人对局调到 0.25× 或 5×。

**设计**：
1. `Session` 增加 `pub is_human: bool`（`human_player()` 置 true，`bot_player()`/`spectator()` 置 false），并纳入 `PartialEq`。
   若当前握手协议无法区分真人与 Bot，查 `prepare_connection` 如何选择 `human_player` 还是 `bot_player`，沿用同一判断。
2. 主循环：`speed_req` 只有在 `seat.session.is_human` 时才生效；Bot 的 `SetSpeed` 仍照常 `submit`（进日志、占 seq），但不改 pacing，首次打印一条 `[host] 席位 N（Bot）的 SetSpeed 被忽略`。
3. 无真人席位的对局（双 Bot、批量压测）速度只由命令行 `--speed` 决定。

**连带**：确认 `bots/llm_commander`、`bots/official` 没有发送 `SetSpeed`（`Select-String -Path bots -Recurse -Pattern 'SetSpeed|set_speed'`）；客户端旁观模式（本地 AI 代打）下的调速 UI：
客户端是旁观席位，旁观发指令会被 `WrongRole` 踢掉——确认客户端在旁观时不发 `SetSpeed`，若发了需在 P4 里隐藏调速按钮或改为宿主命令行控制（记录为后续项，不在本 Task 内扩展协议）。

**测试**：把"是否应用调速"抽成 `fn speed_change(session: &Session, cmd: &PlayerCommand, submitted: &Result<(), SubmitError>) -> Option<f64>`；
单测 human → Some，bot → None，提交失败 → None，clamp 250–5000 保持。

**建议 commit**：`fix(host): 仅真人席位的 SetSpeed 生效`

---

## Task H6：观察队列满时淘汰最旧帧（审查 D4）

**问题**：`session.rs:181-188 push_observation` 队列满（`OBS_QUEUE_CAP = 4`）时丢**新**帧。帧是全量快照，
慢 Bot 拿到的永远是最旧的 4 帧，最新状态反而被丢，延迟越积越多。

**设计**：
```rust
pub fn push_observation(&self, q: &ObsQueue, obs: Observation) -> bool {
    let mut buf = q.buf.lock().expect("ObsQueue 锁中毒（持有者 panic），按 bug 处理");
    let dropped = buf.len() >= OBS_QUEUE_CAP;
    if dropped { buf.pop_front(); }
    buf.push_back(obs);
    !dropped // 返回值语义改为"未发生淘汰"
}
```
与 `push_final` 统一（`push_final` 已是淘汰最旧）。可以把两者合并为一个内部函数。
更新函数文档："满则淘汰最旧帧；帧为全量快照，最新帧对消费者价值最高。将来启用增量帧时，淘汰后下一帧必须强制全量。"

**Files**：`crates/engine/src/session.rs:177-200` 及其单测（约 220-235 行）。
检查调用方是否依赖返回值做统计（`Select-String -Pattern 'push_observation'`），按新语义调整文案。

**测试**：改写现有队列测试：连续推 6 帧（tick 0..5），队列长度 4，出队顺序是 tick 2,3,4,5。

**建议 commit**：`fix(session): 观察队列满时淘汰最旧帧`

---

## Task H7：TCP 宿主的迟到宽限（审查 D2，需 Q3 拍板，随 V1 发布）

**问题**：`tcp_host.rs:349` 每 tick 先 `engine.inject_now(t * tick_len_ms)` 再读事件。`intake.rs:166` 的迟到判定是
`now_ms > (t+1)*len + grace`，而 `now = t*len` 永远不满足，所以 TooLate 从不触发，`HUMAN_PLAYER_GRACE_MS = 10` / `BOT_PLAYER_GRACE_MS = 0`
的公平性设计在 TCP 路径上不生效。指令落哪个 tick 完全由"主循环读通道的那一刻"决定。

**方案 A（推荐，与已批准设计一致）：真人宽限窗口**
- realtime 模式下，主循环到达 `next_at`（本 tick 的截止时刻）后：
  1. 照常读取所有席位的已到指令（截止前到达，全部算本 tick）；
  2. 如果存在真人席位，再开一个 `HUMAN_PLAYER_GRACE_MS` 的宽限窗口：窗口内**只**读取真人席位的通道并提交到本 tick；Bot 席位的通道窗口内不读（留到下一 tick）；
  3. 然后 `step()`。
- `inject_now` 保持逻辑时间（`t * tick_len_ms`），不注入墙钟；迟到语义由"宿主何时读通道"实现，`intake` 的 TooLate 分支对 TCP 宿主仍不会触发，在 `intake.rs` 模块文档里写明"TCP 宿主用读取窗口实现宽限，TooLate 判定服务于无头/内存宿主"。
- `--fast`（`realtime=false`）不开宽限窗口。
- 依赖 H2（每席位独立通道，才能"只读真人通道"）。

**方案 B：删除 TCP 路径的宽限语义**
- 不改代码逻辑，只改文档：`intake.rs`、`session.rs` 模块文档与设计文档"输入"一节写明"TCP 宿主按主循环读取时刻归 tick，无宽限"。
- 代价：与已批准设计"人类本机小宽限"不一致，需要用户同意改设计。

**测试（方案 A）**：把"本 tick 从哪些通道、读到何时"抽成纯函数
`fn grace_window_seats(seats: &[Session]) -> Vec<PlayerId>`（返回真人席位）并单测；
窗口本身的时序不写自动化测试（墙钟相关），在 commit message 记录手动验证：真人 + 新手 AI 对局 1 分钟，日志里真人指令正常生效。

**建议 commit**：`feat(host): realtime 模式为真人席位提供 10ms 读取宽限窗口`

---

## Task H8：`--ticks` 预分配防溢出（审查 B33）

**问题**：`tcp_host.rs:339-340` `Vec::with_capacity(ticks as usize)`。`--ticks 1000000000` 或 `u64::MAX`（当"不限"用）会 capacity overflow panic 或一次性分配几十 GB。

**设计**：
```rust
let reserve = ticks.min(cfg.soft_timeout_ticks.saturating_add(1)).min(1 << 20) as usize;
let mut hashes = Vec::with_capacity(reserve);
let mut step_ms: Vec<f64> = Vec::with_capacity(reserve);
```
`soft_timeout_ticks` 的确切字段名以 `EngineConfig` 为准。另外在 `crates/engine/src/bin/tcp_host.rs` 的参数解析里对 `--ticks 0` 报错。

**测试**：抽出 `fn reserve_len(ticks: u64, soft_timeout: u64) -> usize` 并单测 `u64::MAX` 不 panic、结果 ≤ 1<<20。

**建议 commit**：`fix(host): --ticks 极大值不再导致预分配崩溃`

---

## Task H9：bot_sdk 握手读超时 + TCP_NODELAY（审查 B10 一部分、O16 一部分）

**问题**：
- `crates/bot_sdk/src/connection.rs:102-112` 的 `connect` 握手 `read_line` 没有超时。对端接受连接但不回话时，调用方（客户端 IO 线程、官方 Bot）永久阻塞。
- 整个仓库没有 `set_nodelay(true)`，20 倍速下（每 tick 2.5 ms）Nagle + 延迟 ACK 会让指令晚到几个 tick。
- `send()` 用 `writeln!` + `flush`，在未缓冲的 `TcpStream` 上可能分成多次系统调用。

**设计**：
1. `connect`：`TcpStream::connect_timeout(addr, 3s)`；握手前 `set_read_timeout(Some(3s))`，握手成功后 `set_read_timeout(None)`；`set_nodelay(true)`。
2. `send()`：先 `serde_json::to_vec` 拼好整行（含 `\n`），一次 `write_all`。
3. 新增 `send_batch(&mut self, cmds: &[PlayerCommand])`：多条拼进同一个缓冲后一次写出（官方 Bot 一帧多条指令时使用，见 P5 A16）。
4. 宿主侧：`prepare_connection` 里对每个连接 `set_nodelay(true)`。

**测试**：`bot_sdk` 现有测试（`crates/bot_sdk/tests` 或模块内）补一个：本地 listener accept 后不回话，`connect` 在 3.5 秒内返回错误。
为不拖慢测试，把超时做成 `connect_with_timeout(addr, hs, timeout)`，测试传 200 ms，`connect` 调它并传 3 秒。

**建议 commit**：`fix(bot_sdk): 连接与握手超时，开启 TCP_NODELAY，整行一次写出`

---

## 附录 P2-T：单测清单与验收标准（逐 Task）

> 位置：除特别说明外，单测都写在 `crates/engine/src/tcp_host.rs` 底部已有的 `#[cfg(test)] mod tests`（已有夹具：`valid_handshake(slot)`、`spectator_handshake(slot)`、
> `test_silent_connection_is_not_disconnected` 里的自定义慢读桩、`test_eof_is_disconnected` 的 EOF 读桩）。运行：`cargo test -p engine --lib tcp_host`。
> 真实 socket 用例：`TcpListener::bind("127.0.0.1:0")`，每个用例总时长 ≤ 2 秒，超过就说明设计没把超时做成可注入参数。
> **禁止**在测试里 `thread::sleep` 等待对局推进；需要等待时用带超时的 `recv_timeout`。

### H1 Closed 兜底集合

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_closed_seat_recorded_even_when_event_channel_full` | `sync_channel(1)` 先塞满；用 EOF 读桩调用抽出的 `reader_loop(reader, slot=3, tx, &closed, &dropped)` | 函数返回；`closed` 含 3；`dropped` 计数 ≥ 1 |
| `test_closed_set_consumed_once_per_tick` | 把"主循环消费兜底集合"抽成 `fn take_new_closed(closed, &kicked) -> Vec<PlayerId>` | 第一次返回 [3]；把 3 加入 kicked 后第二次返回空 |

**B 回归**：`test_eof_is_disconnected`、`test_write_failure_kicks_and_stops_frames` 原样通过。
**C 手动**：两个 official Bot 对局中用任务管理器杀掉一个 → 宿主 1 秒内打印离场并判负（日志 `[host] 席位 N 离场`）。

### H2 每席位独立通道

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_flooding_seat_does_not_starve_others` | 席位 0 通道塞 10 000 条、席位 1 塞 3 条；调用 `drain_seat_commands(&rxs, cap=2048)` | 结果含席位 1 的 3 条；席位 0 恰 2048 条；剩余 7952 条仍在席位 0 通道 |
| `test_drain_seat_commands_order_is_slot_then_arrival` | 席位 1 先到 2 条、席位 0 后到 2 条 | 结果顺序：席位 0 的两条（到达序）→ 席位 1 的两条 |
| `test_reader_blocks_instead_of_dropping` | 席位通道容量 2，读桩提供 5 行；另一线程 200 ms 后开始收 | 最终收到全部 5 条，`dropped == 0` |
| `test_reader_exits_when_receiver_dropped` | 读线程阻塞在 `send`；drop 接收端 | 读线程在 100 ms 内结束（`JoinHandle::is_finished`） |

**A 自动验收**：上述 + 原有 tcp_host 测试全绿。
**C 指标**：写一个临时洪泛 Bot（Python 10 行：握手后死循环发合法 Move），与 official 对局 `--fast` 3000 tick：另一席的指令全部出现在日志 `applied` 里（用 `run_multi_matches.py` 的日志解析统计），宿主 p95 step 不超过无洪泛时的 2 倍。结果写进 commit message，洪泛脚本不入库。

### H3 握手总截止时间

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_read_line_limited_respects_total_deadline` | 读桩每次 `fill_buf` 给 1 字节、无换行；`deadline = now+50ms`；`before_read` 闭包 sleep 10 ms | 在 [50 ms, 150 ms] 内返回 `ErrorKind::TimedOut` |
| `test_read_line_limited_ok_before_deadline` | 正常一行 | 返回该行，与旧行为相同 |
| `test_slow_handshake_does_not_block_accept_deadline` | 真实 socket；`accept_timeout = 300ms`（需可注入）；客户端连上后每 100 ms 发 1 字节 | `run_tcp_host`（或抽出的 `accept_players`）在 1 秒内返回"等待参赛席位连接超时" |
| `test_good_client_accepted_while_slow_client_hangs` | 同上，再加一个正常客户端 | 正常客户端握手成功（不被慢连接阻塞） |
| `test_join_with_timeout_gives_up` | 线程 sleep 5 秒 | `join_with_timeout(h, 100ms)` 在 ≤ 200 ms 返回 false |

**B 回归**：`test_read_line_limited_reads_lines_and_eof`、`..._rejects_overlong_line`、`..._rejects_non_utf8` 改为传入 `deadline = now + 10s` 与空闭包后原样通过。

### H4 收尾总截止

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_shutdown_finishes_within_deadline_with_slow_reader` | 真实 socket；参赛客户端握手后从不读；`run_tcp_host(realtime=false, ticks=200)`；`DRAIN_DEADLINE` 可注入为 300 ms | 整体返回时间 < 2 秒（含握手）；返回 `Ok(RunSummary)` |
| `test_drain_deadline_helper` | 把"轮询 writer 结束直到截止"抽成 `fn wait_writers(handles, deadline) -> usize /*未结束数*/` | 两个立刻结束 + 一个永不结束 → 返回 1，耗时 ≈ deadline |

### H5 SetSpeed 权限

| 测试名 | 输入 | `speed_change()` 期望 |
|---|---|---|
| `test_speed_change_human_applies` | human 会话 + `SetSpeed{2000}` + Ok | `Some(2.0)` |
| `test_speed_change_bot_ignored` | bot 会话 + 同上 | `None` |
| `test_speed_change_failed_submit_ignored` | human + `Err(DuplicateSeq)` | `None` |
| `test_speed_change_clamped` | human + `SetSpeed{100}` / `{9000}` | `Some(0.25)` / `Some(5.0)` |
| `test_session_is_human_flags` | `Session::human_player/bot_player/spectator` | `is_human` 分别为 true/false/false；`PartialEq` 区分 is_human |

**B 回归**：`integration_tick_loop::test_set_speed_is_world_noop`（`tick_loop.rs:36`）原样通过（世界无效果不变）。
**C 手动**：真人 vs AI，侧栏调速仍生效；双 Bot 局日志里若出现 Bot 的 SetSpeed，宿主打印忽略提示一次。

### H6 观察队列淘汰最旧

改写 `session.rs` 现有测试（约 `:220-235`）：

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_obs_queue_drops_oldest_when_full` | 依次推 tick 0..=5 | `len() == 4`；依次出队 tick 2,3,4,5；前 4 次 push 返回 true，后 2 次返回 false |
| `test_push_final_still_evicts_oldest` | 原测试 | 原样通过 |

**B 回归**：`Select-String -Path crates -Recurse -Pattern 'push_observation'` 的调用方若用返回值统计"丢帧"，统计口径改为"淘汰次数"，相关断言同步。

### H7 真人宽限窗口（方案 A）

| 测试名 | 断言 |
|---|---|
| `test_grace_window_seats_only_humans` | `grace_window_seats([human 0, bot 1, spectator 8])` == [0] |
| `test_grace_window_disabled_when_not_realtime` | 抽出的 `grace_ms_for(realtime=false, ..)` == 0 |
| `test_bot_command_in_grace_window_deferred` | 用 H2 的 `drain_seat_commands` 变体 `drain_seats(&rxs, only: &[0], cap)`：只取席位 0，席位 1 的指令留在通道 |

**B 回归**：`integration_tick_loop::test_grace_window_command_attributed_to_current_tick`（`tick_loop.rs:233`）原样通过（它测的是 `intake` 的 TooLate 路径，不受影响）。
**C 手动**：真人 vs 新手 AI 1 分钟，日志里真人指令全部生效、无 TooLate；`--speed 5` 下 step 节奏无明显变慢（宽限窗口只有 10 ms）。
若选方案 B：只验收文档修改，`cargo test` 不变。

### H8 `--ticks` 预分配

| 测试名 | 断言 |
|---|---|
| `test_reserve_len_caps_huge_ticks` | `reserve_len(u64::MAX, 24_000) <= 1 << 20` 且不 panic |
| `test_reserve_len_normal` | `reserve_len(6000, 24_000) == 6000` |
| `test_cli_rejects_zero_ticks` | `bin/tcp_host.rs` 的参数解析函数（若未抽出，先抽 `fn parse_args(args) -> Result<Args, String>`）对 `--ticks 0` 返回 Err |

### H9 bot_sdk 超时与 NODELAY

位置：`crates/bot_sdk` 的测试（模块内 `#[cfg(test)]` 或 `crates/bot_sdk/tests/`）。

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_connect_times_out_on_silent_server` | 本地 listener accept 后不回话；`connect_with_timeout(addr, hs, 200ms)` | ≤ 500 ms 返回 Err，错误种类为超时 |
| `test_connect_clears_read_timeout_after_handshake` | 正常握手 | 返回的连接 `read_timeout() == None` |
| `test_connect_sets_nodelay` | 正常握手 | `nodelay() == true` |
| `test_send_writes_single_line` | 对端读一行 | 收到完整 JSON 行；`send_batch(&[a,b,c])` 对端依次读到 3 行 |

**B 回归**：`bots/official/tests/third_party_api.rs` 与 `engine` 里用 `bot_sdk::connect_memory` 的测试原样通过。

### P2 批次验收

| 层 | 命令 / 动作 | 通过标准 |
|---|---|---|
| A | `cargo test --workspace`（同 P1 的过滤命令） | 全绿；tcp_host 模块测试总耗时 < 10 秒 |
| A | `cargo test -p engine --lib tcp_host -- --test-threads=1` 连跑 3 次 | 3 次全绿（排查与时间相关的偶发失败） |
| B | `tcp_host --fast` 同 seed 两次 | 哈希一致（P2 不改世界演进） |
| B | `run_multi_matches.py --seeds 1 2 3 4 --jobs 4 --speed 20` | 全部正常终局；与 P2 前同 seed 的终局 tick 差异仅来自时序（`--speed 20` 下允许不同） |
| C | 手动：杀 Bot 进程、慢速 telnet 连宿主不发数据、关客户端窗口 | 宿主分别在 1 秒内判负 / 10 秒内拒绝该连接且正常开局 / 3 秒内退出 |

## P2 完成检查

- [ ] H1–H9 完成，`cargo test --workspace` 全绿。
- [ ] 手动冒烟：`target/release/tcp_host ... --fast` 跑 6000 tick，两次同 seed 哈希一致（`scripts/README.md` 有命令）。
- [ ] 手动冒烟：真人 vs 新手 AI 开一局，调速按钮仍可用（H5），Bot 掉线后宿主立即判负（H1）。
- [ ] HANDOFF 记录：观察队列语义变更（H6）、SetSpeed 权限（H5）、宽限实现方式（H7）。
