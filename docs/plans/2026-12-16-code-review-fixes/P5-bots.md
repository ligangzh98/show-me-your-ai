# P5 官方 AI、LLM Bot 与 Python 示例

> 读本文件前先读 [README.md](README.md) §5。AI 只走公开协议，**能改数据表就别改代码**（HANDOFF §0.0.0）。
> 文件所有权：`bots/official/src/{lib,main}.rs`、`bots/llm_commander/*.py`、`bots/examples/python_miner/main.py`、`crates/bot_sdk/src/**`（与 P2 H9、P4 C3 协调：H9 先做）。
> 本阶段不改引擎规则。A3 依赖 P1 的 E5（待放置占用建筑槽）。

**冷启动只需读**：`bots/official/src/lib.rs:29-330`（常量、等级、`OfficialBot` 结构、`on_observation`）、`:354-610`（建造与训练）、`:640-830`（推进、锚点、`next_cell`）、
`:940-980`（测试夹具 `ev()`、`obs_at()`）；`bots/llm_commander/commander.py:380-420, 630-660, 930-970, 1140-1220`；`hybrid.py:230-340, 560-720, 770-840`；`protocol.py:80-110, 220-230`。

**测试方式**：
- 官方 AI：`lib.rs` 底部 `#[cfg(test)] mod tests` 用 `ev()` / `obs_at()` 合成观察，直接调 `on_observation` 断言输出指令。
- Python：接入现有 `--selftest`（`python bots/llm_commander/main.py --selftest`、`python bots/examples/python_miner/main.py --selftest`），只用标准库，不联网。
- 行为评估：`python scripts/run_multi_matches.py --seeds 1..20 --jobs 4 --speed 20`（需 P3 L1–L3 完成）。**不要用 `--fast` 评估 AI。**

**顺序**：A1 → A2 → A3（三者连在一起，建议同一 PR）→ A4 → A5 → A7 → A6（需 Q5）；Python 侧 A8–A16 可与 Rust 侧并行。

---

## Task A1：资金判断扣除已承诺支出（审查 B18）

**问题**：`lib.rs:505-508`（Build）与 `:568-602`（Train）直接用 `obs.economy.funds`。欠款入队 + 渐进扣款规则下，
已入队条目会继续扣钱，同一笔钱会被建筑和出兵重复计算；建筑因断钱停滞后触发 A2、A3 的连锁问题。HANDOFF 最后的 §16 说"官方 AI 仍自己攒钱下单，不受影响"，并不完全成立。

**设计**：
```rust
/// 可自由支配资金 = 余额 − 各队列条目尚未支付的部分。
/// 队列条目 total = cost × 1000（‰ 进度单位），progress 为已推进量；
/// 已付 ≈ cost × progress / total，未付 = cost − 已付。
fn free_funds(obs: &Observation, cost_of: impl Fn(ItemId) -> i64) -> i64 {
    let committed: i64 = obs.production.iter().map(|q| {
        let cost = cost_of(q.item);
        let total = q.total.max(1) as i64;
        let paid = cost.saturating_mul(q.progress as i64) / total;
        (cost - paid).max(0)
    }).sum();
    obs.economy.funds - committed
}
```
`QueueItemView` 的确切字段名（`progress`、`total`）以 `crates/protocol/src/types.rs` 为准；`production` 若只给每类别队首条目，就只扣队首，在注释里写明。
`cost_of` 在 A7 之前用现有常量（`MINER_COST` 等 + 建造序里的 cost），A7 之后改为 `BotRules`。
Build（`:508`）、矿车（`:588`）、出兵（`:602`）三处门槛全部改用 `free_funds`。

**测试**：
- `free_funds_subtracts_unpaid_queue`：余额 3000，队列里有一台未开工的车厂（2000）→ 1000。
- `does_not_train_with_money_committed_to_building`：余额 2200、车厂刚入队（未付）、有兵营 → 本帧不发 `Train`（因 free = 200 < 200 + reserve）。

**建议 commit**：`fix(official): 资金门槛扣除队列中未支付部分`

---

## Task A2：只在条目进入待放置后才放置；放置游标按阶段重置；候选预过滤（审查 B20）

**问题**：
- `lib.rs:544-549`：`obs.tick >= st.ready_est` 时即使条目还没出现在 `pending_placement`，也会发 `Place`。
- `next_cell`（`:812` 起，约 884-885）每次调用 `cell_cursor += 1`，游标全局共享、从不重置。
- `ready_est` 按满速、钱够估算（`:527-531`，还硬编码了引擎的 `PRODUCTION_RATE_PERMILLE = 4000`），断钱或低电停滞时这些尝试全部被拒，同时把游标推走。
后果：后续建筑从第几个候选格开始，取决于之前失败了几次；两个座位时序一不同，布局就不再互为镜像（§19 摆位对称化之后残留的座位偏差来源之一），还白白消耗 40 次放置预算。

**设计**：
1. 删除 `ready_est`、`EST_MARGIN` 与估算分支；`(Some(_), true)` 分支的放置条件只剩 `pending_now && obs.tick >= st.next_action`。
2. `BuildStage` 增加 `cursor: usize`，每个阶段从 0 开始；`next_cell` 改为 `fn candidate_cells(&self, anchor, item) -> Vec<GridPos>`（纯函数，返回按现有偏好排好序的候选列表），阶段内用 `st.cursor` 取下一个。
3. 发 `Place` 前预过滤候选：跳过与观察中现有实体矩形重叠的格、越界格、地图 build 层不可建的格（`OfficialBot` 已持有地图，见 `with_level_and_map`）、超出建造半径的格（`rects_within_radius` 与 `BUILD_RADIUS` 若在 `protocol` 或可依赖的 crate 里就复用；否则 A7 之后从 `BotRules` 取）。`hybrid.py::find_place_cell` 已经这么做，可参考。
4. 被拒（下一帧仍在 pending）→ `cursor += 1`，下一次换下一个候选。

**测试**：
- `place_only_after_pending_placement`：建造序第一项已确认（`production` 有该条目但 `pending_placement` 为空），推进 200 tick 的观察，断言没有任何 `Place`。
- `place_cursor_resets_per_stage`：两个阶段各自第一次 `Place` 的格子与"无失败历史"时一致。
- `mirror_layout_independent_of_failures`：同一基地布局，A 实例先经历 5 次被拒放置，B 实例没有；两者为第二栋建筑选出的格子相同。
- 同步修改依赖 `ready_est` 的现有测试夹具（`all_levels_*`、`rookie_*` 等）：在需要放置的那一帧给 `obs.pending_placement` 填上条目。

**建议 commit**：`fix(official): 只放置已完成建筑，候选游标按阶段重置并预过滤`

---

## Task A3：放置失败兜底不再重复下单（审查 B11 AI 侧，依赖 E5）

**问题**：`lib.rs:540-543`，`place_attempts >= PLACE_MAX` 时整个阶段 `BuildStage::fresh()`，随后 `(None, _)` 分支只要钱够就重新发 `Build`。
旧引擎的建筑单槽不看 `pending_placement`，所以第二栋也会被接受、钱照扣。重复的精炼厂/车厂没有对应阶段去放置，这条 pending 永远留着；
`building_busy` 把"有待放置"算作忙碌，之后的低电补电厂（约 `:369`）和动态扩建（`next_expansion`）永久失效。

**设计**（E5 落地后引擎会拒绝第二次 Build，但 AI 侧仍要正确处理）：
1. 放置次数用尽时：若该条目仍在 `pending_placement`，**不**重置为 `fresh()`，只把 `cursor` 归零并把候选半径扩大一圈（`candidate_cells` 支持 `ring_extra` 参数），`place_attempts` 清零重来；最多扩 3 圈。
2. 扩到上限仍失败：发 `CancelProduction { category: Building }`（E5 之后可退全款），阶段重置。
3. 不在 pending 中（例如被引擎拒绝了 Build）才走原来的 `fresh()`。

**测试**：
- `exhausted_placement_does_not_rebuild`：pending 中有精炼厂，连续 40 次放置失败（每帧观察 pending 不变）→ 之后 100 帧内没有新的 `Build{REFINERY}`。
- `exhausted_placement_eventually_cancels`：持续失败到扩圈上限 → 输出一次 `CancelProduction{Building}`。

**建议 commit**：`fix(official): 放置失败扩圈重试，最终取消退款，不再重复下单`

---

## Task A4：出兵在首选不可行时改选另一种（审查 B19）

**问题**：`lib.rs:597-601`，`army % 2` 只决定这一轮选哪种；选中的那种 `ok == false` 时不会改选另一种。
车厂被毁且队容为奇数 → 永远不再出兵；兵营被毁且队容为偶数同理；两种建筑都在但一个队列忙时，另一个空等，产能减半。

**设计**：
```rust
let inf = (INFANTRY, INFANTRY_COST, counts.get(BARRACKS) > 0 && !infantry_busy);
let veh = (VEHICLE, VEHICLE_COST, counts.get(WAR_FACTORY) > 0 && !vehicle_busy);
let (first, second) = if army % 2 == 0 { (inf, veh) } else { (veh, inf) };
for (item, cost, ok) in [first, second] {
    if ok && free >= cost + reserve {
        out.push(self.cmd(obs.tick, CommandKind::Train { item }));
        self.next_train = obs.tick + TRAIN_EVERY;
        return;
    }
}
```
注意现有设计意图："一次只造一个"（`:569-570` 注释）。上面的写法每次仍只下一单，但两个队列可以各有一单在造——如果要保持"全局一次一个"，加条件 `!(infantry_busy || vehicle_busy)`。
**推荐**允许两个队列并行（产能翻倍、更接近真人），用 20 seed 对比胜率与资金曲线确认没有把资金排空；若排空则退回全局一次一个。

**测试**：
- `trains_infantry_when_factory_destroyed_and_army_odd`：有兵营、无车厂、队容 3 → 发 `Train{INFANTRY}`。
- `trains_vehicle_when_barracks_busy`：两种建筑都在、步兵队列忙、队容 2 → 发 `Train{VEHICLE}`。
- 现有 `rookie_builds_miners_and_trains_both_infantry_and_vehicles` 保持通过（必要时按新规则更新断言并写明原因）。

**建议 commit**：`fix(official): 首选兵种不可造时改造另一种`

---

## Task A5：多席位推线阈值按敌人数缩放，保留难度差（审查 D13）

**问题**：`lib.rs:652-656`，只要 `alive_players.len() > 2`，所有难度的推线阈值一律变成 2，而且人数把盟友也算进去。1v4 或 FFA 里大师和新手都攒 2 个兵就推线，难度梯度只剩矿车数量。

**设计**：
```rust
let enemies = obs.alive_players.iter().filter(|p| is_enemy(obs, self.player, **p)).count();
let push_min = if enemies >= 2 { self.level.push_min().saturating_sub(1).max(2) } else { self.level.push_min() };
```
（字段名以 `Observation` 为准；`is_enemy` 已存在于 `:900`。）

**测试**：`push_threshold_keeps_level_gap_in_ffa`：5 席 FFA 观察下，新手阈值 < 大师阈值；1v1 下与原值相同。

**建议 commit**：`fix(official): 多席位推线阈值按敌人数缩放，保留难度差`

---

## Task A6：推进逻辑——集结、按质心选目标、基地回防（审查 D14，需 Q5 批准）

**问题**（`lib.rs:640-736`）：
- 每多一个兵（`push_army_len` 变化）就把整支部队重新 `Attack` 一次；新兵从基地单个出发横穿地图，逐个添油。`SetRally` 是空操作，没有集结点。
- 目标选"离上次目标位置最近"的实体（`anchor = last_enemy`），会自我强化；弱版 250 tick 刷新时容易一直锁定往返的敌方矿车，绕圈追击。
- 基地挨打时部队仍执行原 Attack，不回防。

**设计**：
1. **集结点**：`rally = 建造厂中心向地图中心方向偏移 6 格`（取最近的可走格）。新出的作战单位先 `Move` 到 rally。
2. **整队出发**：rally 附近（≤ 4 格）的己方作战单位数 ≥ `push_min` 时，对这批单位发 `Attack`；之后出的新兵单独补发给"已出征部队的目标"，不再给整支部队重发。
3. **目标选择**：以出征部队的质心为锚点选最近敌方实体；敌方矿车只有在质心 8 格内才作为目标；目标仍存活且距离未明显变化时不重发（保留现有"不抖动"规则）。
4. **回防**：建造厂 10 格内出现敌方武装单位时，所有未处于交战中的作战单位改为攻击其中最近者；威胁解除（10 格内无敌）后回到 rally。
5. 新手档（`tick_push_rookie`）只采用 1、4（保持它"添油"的弱特征，但不至于完全不回防）。是否给新手加回防由 Q5 一并确认。

**验证**：先写单测锁住新规则，再用 `run_multi_matches.py` 20 seed、换座位，对比修改前后：
- 弱 vs 弱镜像：终局 tick 分布、胜率不应出现明显座位偏移；
- 大师 vs 弱：大师胜率不低于修改前；
- 记录在 HANDOFF。若大师 vs 弱胜率下降，回退第 3 点的矿车规则再测。

**测试**：
- `new_units_rally_before_push`：出征前新兵的指令是 `Move` 到 rally。
- `push_launches_when_rally_has_enough`：rally 附近 `push_min` 个单位 → 一次 `Attack`，`units` 恰为这批单位。
- `reinforcement_does_not_reissue_whole_army`：出征后新增 1 兵 → 只给该兵发指令。
- `defends_base_when_enemy_near_conyard`：建造厂 6 格处出现敌坦克 → 空闲作战单位收到攻击该坦克的指令。

**建议 commit**：`feat(official): 集结后整队推进，按部队质心选目标，基地遇袭回防`

---

## Task A7：官方 AI 从规则表取数值（审查 D11 AI 侧）

**问题**：`lib.rs:29-41`（条目 id）、`:92-120`（建造序含 cost）、`:168-181`（占地、造价）、`:418-421, 463, 472`（耗电 30/60）、`:530`（生产速率）全部写死；
`main.rs:64` 已调用 `load_data` 拿到 `rules`，只是没传给大脑。改 `first.toml` 数值，官方 AI 会静默失配（门槛、估算都错）。

**设计**：
1. `bots/official/src/rules.rs`（新建）：
   ```rust
   /// 官方 AI 需要的规则子集（纯数据，不依赖 engine，便于测试构造）。
   #[derive(Clone, Debug)]
   pub struct BotRules {
       pub items: BTreeMap<ItemId, BotItem>,
       pub build_radius: i32,
   }
   #[derive(Clone, Debug)]
   pub struct BotItem { pub cost: i64, pub footprint: (i32, i32), pub power: i64, pub is_unit: bool, pub category: ProductionCategory }
   impl BotRules {
       /// 与 first.toml 一致的默认值（测试与旧调用方用）。
       pub fn first_faction_default() -> Self;
       pub fn cost(&self, id: ItemId) -> i64;
       pub fn footprint(&self, id: ItemId) -> (i32, i32);
   }
   ```
2. `main.rs`：由 `engine::Ruleset` 转换成 `BotRules`（`official` 的 bin 已依赖 engine 加载数据；lib 不依赖 engine）。
3. `OfficialBot::with_level_and_map(..)` 增加 `rules: BotRules` 参数（旧构造函数用 `first_faction_default()`），所有常量引用改为查 `self.rules`。
   条目 id 常量（`MCV`、`CONYARD`…）暂时保留：它们是"角色"而不是数值，若要彻底数据驱动，需要规则表给条目打角色标签（`role = "refinery"`），记为后续项。
4. 加一条一致性测试防漂移：`bots/official` 的测试读 `data/factions/first.toml`（`include_str!`），用 engine 的 `Ruleset::from_toml` 转换（engine 已是 dev-dependency 则直接用；不是就加 dev-dependency），断言与 `first_faction_default()` 完全相等。

**测试**：`bot_rules_default_matches_first_toml`（上面第 4 点）；现有全部测试通过。

**建议 commit**：`refactor(official): 数值从规则表注入，加默认值与数据表一致性测试`

---

## Task A8：LLM Bot 握手后不丢开局帧（审查 B12）

**问题**：`commander.py:1200-1213 handshake()` 用 `sock.makefile("r").readline()` 读握手回执。makefile 带缓冲，一次 `recv` 会把握手之后的观察帧也读进缓冲；
之后 `Link._read_loop`（约 `:1159-1180`）直接对 socket `recv`，缓冲内容丢失；若缓冲截在半行，`Link` 拿到的第一"行"是残帧，解码失败被静默丢弃。
`python_miner/main.py:446-469` 把 `f` 返回出去后续一直从 `f` 读，所以没有这个问题——两份 Python 实现在这里已经分叉。

**设计**：`handshake()` 不用 makefile，改为与 `Link` 共用同一个行缓冲：
```python
def read_line(sock, buf: bytearray, limit=64 * 1024) -> bytes:
    """从 sock 读到第一个换行；buf 里多读的部分留给后续使用。"""
    while True:
        i = buf.find(b"\n")
        if i >= 0:
            line = bytes(buf[:i]); del buf[: i + 1]; return line
        if len(buf) > limit:
            raise ValueError("行过长")
        chunk = sock.recv(65536)
        if not chunk:
            raise ConnectionError("握手期间连接关闭")
        buf.extend(chunk)
```
`handshake(sock) -> (reply, leftover: bytearray)`；`Link.__init__(sock, initial_buf=leftover)`。
这个函数放进 `bots/llm_commander/protocol.py`，供 `commander.py`、`hybrid.py` 共用。

**测试**（接入 `--selftest`）：用 `socket.socketpair()`，对端一次性写入"握手回执\n观察帧1\n观察帧2\n"，断言 `handshake` 返回回执、`Link` 依次收到帧 1、帧 2。

**建议 commit**：`fix(llm_commander): 握手与读循环共用行缓冲，不再吞掉开局帧`

---

## Task A9：LLM Bot 读线程异常兜底，发送不因短超时截断（审查 B13）

**问题**：`commander.py:1185-1197`：
- `self.on_obs(obs)` 没有包 try。指挥模式下这里是 `Executor.tick`（`hybrid.py:834`），里面大量字典/下标访问，一次异常读线程就结束，而循环后的 `self.closed = True` 不执行。
  主循环 `while not link.closed` 一直看到同一 tick，不再请求模型；socket 无人读，宿主写满 2 秒后踢掉席位判负，进程本身不退出。
- 解码失败一律 `continue`：协议字段变了导致每帧都失败时，Bot 永远沉默且没有日志。
- `settimeout(0.05)` 对 `sendall`（约 `:1154`）同样生效，背压时可能只写出半行就被当成断开。

**设计**：
```python
def _read_loop(self):
    bad = 0
    try:
        while True:
            line = ...
            try:
                obs = decode_observation(line)
            except Exception as e:
                bad += 1
                if bad == 1 or bad % 100 == 0:
                    log(f"[link] 观察解码失败 {bad} 次：{e!r}")
                if bad >= 200:
                    log("[link] 连续解码失败，退出"); return
                continue
            bad = 0
            try:
                self.on_obs(obs)
            except Exception:
                log("[link] on_obs 异常：\n" + traceback.format_exc())
    finally:
        self.closed = True
```
发送：读用 `select`/短超时，写单独用阻塞调用——最简单做法是 `sock.settimeout(None)`，读循环改为 `select.select([sock], [], [], 0.05)` 判断可读后再 `recv`。
`safe_print`/`log` 不能在读线程里阻塞（见 A15）。

**测试**（`--selftest`）：注入一个第 3 帧会抛异常的 `on_obs`，断言第 4、5 帧仍被处理；注入 200 行非法 JSON，断言 `closed` 变为 True。

**建议 commit**：`fix(llm_commander): 读线程异常不再变僵尸，发送改阻塞写`

---

## Task A10：全权模式派发看待放置，训练数量设上限（审查 B21）

**问题**：
- `commander.py:935-962 PlanQueue.dispatch` 只看建筑队列是否 busy，忽略 `pending_placement`。全权模式要等模型下一轮才放置（5–30 秒），期间计划队列接连派发，多栋已付款建筑堆在待放置里（E5 之后引擎会拒绝，但 Bot 会每帧重试、刷屏错误）。
- `train` 分支（约 `:542`）无数量上限，模型每轮都发 train 时会堆到引擎的 100 条上限，把资金拖到停滞。

**设计**：
1. `dispatch` 条件改为 `not busy and not obs.pending_placement`。
2. `validate_commands` 对 `train`：同类别"在队 + 本轮新增" > `MAX_TRAIN_QUEUED = 5` 时，超出部分丢弃，并把"兵营队列已有 N 个，最多 5 个"作为错误回喂给模型（沿用现有 schema 错误回喂通道）。
3. `hybrid.py` 的 `Executor._economy`（同一问题的指挥模式版本）同样加 pending 判断与上限。

**测试**（`--selftest`）：构造 `pending_placement=[电厂]` 的观察，`dispatch` 不派发；队列已有 4 个步兵、模型要 3 个 → 只保留 1 个并产生一条回喂错误。

**建议 commit**：`fix(llm_commander): 派发避开待放置，训练队列上限 5`

---

## Task A11：LLM 输出的 JSON 提取改为逐对象尝试（审查 B22）

**问题**：`commander.py:391-411 _extract_json_obj` 截取"第一个 `{` 到最后一个 `}`"，代码块取第一个 ``` 到最后一个 ```。
思考型模型的内容会回退到 `reasoning_content`（约 `:1052-1055`），文本里常有花括号示例或多个 JSON，截出来几乎必定 `json.loads` 失败，整轮作废。

**设计**：
```python
def _extract_json_obj(text: str, want_keys=("commands",)) -> dict | None:
    dec = json.JSONDecoder()
    found = None
    i = text.find("{")
    while i >= 0:
        try:
            obj, end = dec.raw_decode(text, i)
            if isinstance(obj, dict) and any(k in obj for k in want_keys):
                found = obj          # 取最后一个合法候选
            i = text.find("{", end)
        except json.JSONDecodeError:
            i = text.find("{", i + 1)
    return found
```
全权模式 `want_keys=("commands",)`；指挥模式传意图字段（`build_order`、`train`、`stance` 等，以 `hybrid.py` 的 schema 为准）。
最坏复杂度 O(n²)，模型输出 ≤ 几十 KB，可接受；若担心，限制尝试次数 ≤ 200。

**测试**（`--selftest`）：
- 文本 = "思考：示例 {a:1} …\n```json\n{\"commands\":[...]}\n```" → 返回 commands 对象。
- 两个合法对象都含 `commands` → 返回后一个。
- 只有非法花括号 → None。

**建议 commit**：`fix(llm_commander): JSON 提取逐对象解析，兼容思考型模型输出`

---

## Task A12：给模型的建造时间改为真实耗时（审查 D16）

**问题**：`commander.py:638-650` 与 `hybrid.py:776-790` 把规则表里的 `build_time` 当"建造 tick"告诉模型。`first.toml` 注释写明非部署条目统一填 1、不参与模拟，实际耗时是 `cost × 1000 / PRODUCTION_RATE_PERMILLE(4000)` tick（即 `cost/4`）。模型读到"所有建筑 1 tick 造完"，时间规划全错。

**设计**：
- 条目表展示 `建造耗时≈{ceil(cost/4)} tick（{ceil(cost/4)/20:.1f} 秒，满电）`；建造厂（部署产物）保留 `build_time`。
- 常量 `PRODUCTION_RATE_PERMILLE = 4000` 在 Python 侧定义一处（`protocol.py`），注释"与 crates/engine/src/economy/production.rs 同步"；P6 R1 若把它移入规则表，则改为从握手/规则表读取。

**测试**：`--selftest` 断言电厂（600）显示 150 tick / 7.5 秒。

**建议 commit**：`fix(llm_commander): 条目表显示真实建造耗时`

---

## Task A13：hybrid 执行器区分盟友（审查 B31）

**问题**：`protocol.py:91-101 decode_observation` 丢掉了 `allies`、`alive_players`、`eliminated`；`hybrid.py:573, 662, 702` 一律用 `owner != you` 判敌；
`protocol.py:224` 的握手字段不校验 `teams`（Rust 的 `verify_handshake` 会比对）。当前只支持 1v1 所以不触发；放开组队后会攻击盟友。

**设计**：解码保留 `allies`（列表）、`alive_players`、`eliminated`；新增 `def is_enemy(obs, owner)`：`owner != obs.you and owner not in obs.allies`，三处判敌改用它；`HS_FIELDS` 补 `teams`。

**测试**（`--selftest`）：观察里 `allies=[2]`，席位 2 的坦克不会被选为目标。

**建议 commit**：`fix(llm_commander): 执行器排除盟友，握手校验 teams`

---

## Task A14：python_miner 握手后取消 socket 超时（审查 B30）

**问题**：`bots/examples/python_miner/main.py:465-469` `create_connection(timeout=30)` 的超时留在 socket 上，后面 `for line in f` 读观察时同样生效；
宿主等齐席位的上限是 `ACCEPT_TIMEOUT = 60s`（`tcp_host.rs:82`）。另一席在 30–60 秒之间才连上时，miner 抛 `TimeoutError` 退出，被判断线负。

**设计**：握手成功后 `sock.settimeout(None)`。同时 `sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)`（A16）。

**测试**：`--selftest` 断言握手函数返回后 `sock.gettimeout() is None`（用 socketpair 模拟）。

**建议 commit**：`fix(python_miner): 握手后取消读超时`

---

## Task A15：Python 读线程与 hybrid 热路径优化（审查 O14、O15）

**问题**：
- `commander.py:1159-1197`：每帧完整解码；`buf.split(b"\n", 1)` 每次复制剩余数据，积压多帧时 O(n²)；帧里带完整 `ore` 列表，8× 速度下 160 帧/秒，Python 跟不上；
  宿主观察队列容量 4（H6 之后丢旧帧），Bot 长期处理过时帧；读线程里 `safe_print` 阻塞超过 2 秒时宿主写超时踢人。
- `hybrid.py:236-262 _item_name_by_id` 每次线性扫规则表，却在逐实体循环里调用；`:265-333 find_place_cell` 每次扫全图、建约 2800 个候选并排序。

**设计**：
1. 读循环：每次 `recv` 后用 `bytearray.rfind(b"\n")` 找到最后一个完整行，只解码最后一帧（中间帧丢弃，计数）；剩余半行留在缓冲。`on_obs` 拿到的永远是最新状态。
2. 打印：读线程只 `queue.put_nowait(text)`（满则丢弃），单独的日志线程负责写 stdout。
3. hybrid：启动时（拿到规则表后）预建 `id → (name, footprint)` 字典；`find_place_cell` 的 Chebyshev 环偏移表按半径生成一次缓存；实体矩形转成 `set[(x, y)]` 占用集合后判定。

**测试**（`--selftest`）：
- 一次性喂入 10 帧，`on_obs` 只被调用 1 次且拿到第 10 帧。
- `find_place_cell` 在同一输入下结果与优化前一致（保留旧实现为 `_find_place_cell_ref` 做对拍，测试后可删除）。

**建议 commit**：`perf(llm_commander): 只处理最新观察帧，日志异步，执行器热路径预计算`

---

## Task A16：TCP_NODELAY 与同帧指令批量写出（审查 O16 Bot 侧）

**问题**：整个仓库没有 `set_nodelay(true)`；`bot_sdk::send`、`commander.py:1154`、`python_miner:470` 都是一条指令一次写。20× 速度下（每 tick 2.5 ms）Nagle + 延迟 ACK 会让反应慢几个到几十个 tick。

**设计**：
- Rust：依赖 P2 H9（`bot_sdk` 已加 `set_nodelay` 与 `send_batch`）；`bots/official/src/main.rs` 的主循环改为每帧 `conn.send_batch(&cmds)`。
- Python：连接后 `setsockopt(TCP_NODELAY, 1)`；同一帧的指令 `b"".join(lines)` 后一次 `sendall`（`commander.py`、`hybrid.py`、`python_miner`）。

**测试**：`--selftest` 用 socketpair 断言一次 `send_commands([a, b, c])` 只调用一次 `sendall`（mock socket 计数）。

**建议 commit**：`perf(bots): 开启 TCP_NODELAY，同帧指令合并写出`

---

## 附录 P5-T：单测清单与验收标准（逐 Task）

> **官方 AI**：测试写在 `bots/official/src/lib.rs` 的 `mod tests`（`:941` 起），夹具 `ev(id, owner, kind, x, y) -> EntityView`、`obs_at(tick, entities, funds) -> Observation`
> （默认 `you=0`、`alive_players=[0,1]`、`production/pending_placement` 为空、电力 200/150）。条目常量 `CONYARD/POWER_PLANT/REFINERY/BARRACKS/WAR_FACTORY/MINER/INFANTRY/VEHICLE` 直接用。
> 需要队列时手工构造 `QueueItemView { item, category, progress, total }`（`total = cost × 1000`）。运行：`cargo test -p official`。
> 推荐新增一个测试辅助：`fn run_frames(bot: &mut OfficialBot, frames: impl Iterator<Item = Observation>) -> Vec<PlayerCommand>`，把多帧输出收集起来再断言。
> **Python**：`bots/llm_commander/main.py::selftest()` 现在是一串 assert。新增用例写成独立函数 `_st_xxx()`，在 `selftest()` 末尾逐个调用，失败时 assert 消息写清用例名。
> `python_miner` 同理（`main.py --selftest`）。网络用 `socket.socketpair()`，不监听端口、不联网。
> **行为评估**（C 层）统一用 `python scripts/run_multi_matches.py`，20 seed × 换座位；记录模板见本附录末尾。

### A1 可支配资金

| 测试 | 构造 | 断言 |
|---|---|---|
| `free_funds_subtracts_unpaid_queue` | `obs_at(0, [], 3000)`，`production = [QueueItemView{item: WAR_FACTORY, category: Building, progress: 0, total: 2_000_000}]` | `free_funds == 1000` |
| `free_funds_counts_partial_progress` | 同上 `progress = 1_000_000` | `free_funds == 2000`（已付一半） |
| `free_funds_never_exceeds_funds` | 队列为空 | `== funds` |
| `does_not_train_with_money_committed_to_building` | 资金 2200、车厂刚入队、有兵营、队容 0 | 本帧输出不含 `Train` |
| `trains_when_free_funds_suffice` | 资金 5000、同上 | 输出含 `Train{INFANTRY}` |

### A2 只放置已完成建筑 / 游标按阶段

| 测试 | 构造 | 断言 |
|---|---|---|
| `place_only_after_pending_placement` | 第一阶段已确认（`production` 含电厂、`pending_placement` 空），连续喂 200 帧 | 200 帧输出中 `Place` 数 == 0 |
| `place_immediately_when_pending_appears` | 第 n 帧 `pending_placement = [POWER_PLANT]` | 该帧（或受 `PLACE_EVERY` 节流的下一允许帧）输出 `Place{POWER_PLANT, at}` |
| `place_cursor_resets_per_stage` | 两个 bot 实例：A 在第一阶段经历 5 次被拒（pending 不消失），B 没有 | 两者第二阶段第一次 `Place` 的 `at` 相同 |
| `candidate_cells_skip_occupied_and_out_of_radius` | `candidate_cells(anchor, BARRACKS)`，在候选首格放一个已有实体 | 返回列表不含与该实体重叠的格；不含越界格；全部满足建造半径 |
| `candidate_cells_mirror_symmetric` | 点对称地图上两席位各自的 anchor | 对应序号的候选格互为镜像（用地图中心对称公式断言） |

**B 回归**：删除 `ready_est` 后，依赖"到估算时间就放置"的现有测试（`all_levels_build_enough_power`、`low_power_rebuilds_power_plant`、`rookie_build_order_has_two_power_plants`、`rich_bot_expands_production_or_power` 等）需在放置帧给 `obs.pending_placement` 填条目。每改一个，在测试里加注释 `// A2：放置需 pending_placement`。断言的**建造序结果**不得改变。

### A3 放置失败兜底

| 测试 | 构造 | 断言 |
|---|---|---|
| `exhausted_placement_does_not_rebuild` | pending 持续为 [REFINERY]，喂 `PLACE_MAX × PLACE_EVERY + 200` 帧 | 输出中 `Build{REFINERY}` 次数 == 0 |
| `exhausted_placement_expands_ring` | 同上 | 第 41 次 `Place` 的 `at` 不在第一轮候选集合内（扩圈生效） |
| `exhausted_placement_eventually_cancels` | 持续失败到 3 次扩圈用尽 | 恰输出 1 次 `CancelProduction{category: Building}` |
| `rejected_build_still_retries` | 发 `Build` 后 `production` 与 pending 都不出现（被引擎拒） | `PROBE_EVERY` 后重新发 `Build`（原行为保留） |

### A4 出兵回退

| 测试 | 构造 | 断言 |
|---|---|---|
| `trains_infantry_when_factory_destroyed_and_army_odd` | 有兵营、无车厂、队容 3（3 个己方步兵 ev）、资金足 | 输出 `Train{INFANTRY}` |
| `trains_vehicle_when_barracks_busy` | 两种建筑都在、`production` 含步兵队列、队容 2 | 输出 `Train{VEHICLE}` |
| `no_train_when_both_impossible` | 两种建筑都无 | 无 `Train` |

**B 回归**：`rookie_builds_miners_and_trains_both_infantry_and_vehicles`（`:1393`）原样通过；若因"允许并行两队列"失败，按 A4 正文决定口径后再改断言并注明。

### A5 多席推线阈值

| 测试 | 构造 | 断言 |
|---|---|---|
| `push_threshold_keeps_level_gap_in_ffa` | `alive_players=[0,1,2,3,4]`、无盟友 | 新手阈值 < 中 < 大师（或 ≤ 且至少一处 <） |
| `push_threshold_1v1_unchanged` | `alive_players=[0,1]` | 各档阈值与改动前常量相同 |
| `push_threshold_ignores_allies` | `alive_players=[0,1,2]`、`allies=[1]` | 敌人数 = 1，按 1v1 口径 |

### A6 集结/质心/回防（Q5 批准后）

| 测试 | 断言 |
|---|---|
| `new_units_rally_before_push` | 出征前新作战单位收到 `Move{to: rally}`，rally = 建造厂中心向地图中心偏 6 格（断言具体坐标） |
| `push_launches_when_rally_has_enough` | rally 4 格内 `push_min` 个单位 → 一条 `Attack`，`units` 恰为这些 id（升序） |
| `reinforcement_does_not_reissue_whole_army` | 出征后新增 1 兵 → 本帧只有 1 条指令且 `units == [新兵]` |
| `target_chosen_from_army_centroid` | 敌方两个建筑分别离质心 10 格与离基地 10 格 → 选离质心近的 |
| `enemy_miner_ignored_unless_close` | 敌矿车离质心 12 格、敌建筑 15 格 → 选建筑；矿车 6 格 → 选矿车 |
| `defends_base_when_enemy_near_conyard` | 建造厂 6 格处敌坦克 | 所有非交战作战单位收到 `Attack{target: 坦克}` |
| `returns_to_rally_after_threat_cleared` | 威胁消失后下一帧 | 回防单位收到 `Move{to: rally}` |

**C 验收（必须）**：见本附录末尾"行为评估"，A6 必须满足：大师 vs 弱胜率 ≥ 改动前；弱 vs 弱镜像座位胜差 ≤ 改动前；超时局数不增加。任一不满足 → 回退对应子项再测。

### A7 BotRules

| 测试 | 断言 |
|---|---|
| `bot_rules_default_matches_first_toml` | `include_str!("../../../data/factions/first.toml")` 经 engine `Ruleset::from_toml` 转换的 `BotRules` == `BotRules::first_faction_default()`（逐条目比较 cost/footprint/power/category） |
| `bot_uses_injected_costs` | 用 cost 改为 2 倍的 `BotRules` 构造 bot，资金 = 原电厂价 × 1.5 → 不发 `Build{POWER_PLANT}` |

**B 回归**：所有现有 official 测试用默认构造函数，原样通过。

### A8 握手不吞帧（Python）

| 自测函数 | 构造 | 断言 |
|---|---|---|
| `_st_handshake_keeps_leftover` | `a, b = socket.socketpair()`；`b.sendall(b'{"hs":1}\n{"tick":1}\n{"tick":2}\n')`；`reply, left = protocol.handshake_read(a)` | `reply` 为握手行；`Link(a, initial_buf=left)` 依次交付 tick 1、tick 2 |
| `_st_read_line_split_across_recv` | 对端分 3 次发 `b'{"ti'`、`b'ck":1}'`、`b'\n'` | 读到完整一行 |
| `_st_read_line_too_long` | 发 70 KB 无换行 | 抛 `ValueError` |

### A9 读线程兜底

| 自测函数 | 构造 | 断言 |
|---|---|---|
| `_st_on_obs_exception_does_not_kill_reader` | `on_obs` 在第 3 帧抛 `KeyError`；喂 5 帧 | 第 4、5 帧被处理；日志含 traceback 一次 |
| `_st_decode_failures_close_link` | 喂 200 行非法 JSON | `link.closed is True` |
| `_st_closed_set_on_eof` | 对端关闭 | `link.closed is True`（`finally` 生效） |
| `_st_send_is_blocking` | 检查 `sock.gettimeout() is None` | 成立 |

### A10 全权派发/训练上限

| 自测函数 | 构造 | 断言 |
|---|---|---|
| `_st_dispatch_waits_for_pending` | 观察 `pending_placement=[3]`、计划队列有兵营 | `dispatch` 返回空 |
| `_st_dispatch_when_clear` | pending 空、建筑队列空、计划有兵营 | 返回 `Build{6}` |
| `_st_train_capped_with_feedback` | 队列已有 4 个步兵，模型要 3 个 | 只保留 1 条；错误回喂文本含 "最多 5" |
| `_st_hybrid_economy_respects_pending` | `hybrid.Executor` 同样场景 | 不派发新建筑 |

### A11 JSON 提取

| 自测函数 | 输入 | 期望 |
|---|---|---|
| `_st_extract_after_thinking_braces` | `"思考 {a:1} 例子\n```json\n{\"commands\":[]}\n```"` | `{"commands": []}` |
| `_st_extract_last_valid` | 两个含 `commands` 的对象 | 后一个 |
| `_st_extract_none` | 只有非法花括号 | `None` |
| `_st_extract_hybrid_keys` | `want_keys=("build_order",)` 的意图对象 | 返回该对象 |
| `_st_extract_bounded` | 10 000 个 `{` 的病态文本 | 1 秒内返回 |

### A12 建造时间

| 自测函数 | 断言 |
|---|---|
| `_st_item_table_shows_real_build_time` | 条目表文本中电厂行含 `150 tick` 与 `7.5 秒`；建造厂行显示其 `build_time` |

### A13 盟友

| 自测函数 | 断言 |
|---|---|
| `_st_decode_keeps_allies` | 观察 JSON 含 `allies:[2]` → `obs["allies"] == [2]` |
| `_st_executor_skips_allies` | 席位 2 的坦克在 3 格内、席位 1 的步兵在 8 格内 → 目标是步兵 |
| `_st_handshake_checks_teams` | 握手 `teams` 不一致 → 抛错/拒绝 |

### A14 python_miner 超时

| 自测函数 | 断言 |
|---|---|
| `_st_timeout_cleared_after_handshake` | 用 socketpair 模拟握手后 `sock.gettimeout() is None` |
| `_st_nodelay_set` | 对 TCP socket（本地 `socket.create_server(("127.0.0.1",0))` 一次性使用）`getsockopt(TCP_NODELAY) == 1` |

### A15 Python 热路径

| 自测函数 | 断言 |
|---|---|
| `_st_reader_processes_latest_frame_only` | 一次 `recv` 塞入 10 帧 → `on_obs` 调用 1 次且 tick == 10；丢弃计数 == 9 |
| `_st_find_place_cell_matches_reference` | 50 组随机（固定 seed）输入下新旧 `find_place_cell` 结果相同 |
| `_st_log_nonblocking` | 日志队列满时 `log()` 立即返回（mock stdout 阻塞） |

**C 指标**：`run_llm_match.py --mock --speed 8` 跑 3000 tick，Bot 侧"处理帧 tick 与宿主 tick 的差"p95 ≤ 4（改动前记录一次对比）。

### A16 NODELAY + 批量写

| 测试 | 断言 |
|---|---|
| Rust `bots/official` 主循环 | 抽出 `fn flush_commands(conn, cmds)`，用 mock 写端计数：3 条指令 → 1 次写调用 |
| Python `_st_send_commands_single_sendall` | mock socket 记录 `sendall` 调用次数：3 条 → 1 次，内容为 3 行 |

### 行为评估（P5 完成时必须做，A6/R3 也用同一模板）

```powershell
# 基线：P5 开始前在 main 上跑一次，结果复制到 out/analysis/baseline_p5/
python scripts/run_multi_matches.py --seeds (1..20) --jobs 4 --speed 20 --level0 weak   --level1 weak
python scripts/run_multi_matches.py --seeds (1..20) --jobs 4 --speed 20 --level0 master --level1 weak
python scripts/run_multi_matches.py --seeds (1..20) --jobs 4 --speed 20 --level0 rookie --level1 weak
# 每组再交换 --level0/--level1 跑一遍（换座位）
```

记录表（写进 HANDOFF）：

| 组合 | 基线胜(seat0:seat1) | 改后胜 | 基线平均终局 tick | 改后 | 超时局 基线/改后 | pending 残留局 基线/改后 |
|---|---|---|---|---|---|---|
| 弱 vs 弱 | | | | | | |
| 大师 vs 弱（大师在 seat0 / seat1） | | | | | | |
| 新手 vs 弱 | | | | | | |

**通过标准**：
1. 所有局正常终局或软超时终局，无脚本错误。
2. "pending 残留局"（终局时某席位 `pending_placement` 非空且持续 > 600 tick）改后为 0。
3. 大师 vs 弱：大师胜率 ≥ 基线；新手 vs 弱：弱胜率 ≥ 80%（难度梯度保留）。
4. 弱 vs 弱换座位合计：两席胜场差 ≤ 基线差（座位偏差不恶化）。

## P5 完成检查

- [ ] `cargo test -p official`、两个 Python `--selftest` 全绿。
- [ ] `run_multi_matches.py` 20 seed 换座位：弱 vs 弱、大师 vs 弱、新手 vs 弱 三组，记录胜率、终局 tick、超时局数，与 P5 之前的基线一起写进 HANDOFF。
- [ ] 无对局出现"pending 永久残留"（日志末尾各席位 `pending_placement` 为空或只有最后一帧刚完成的条目）。
