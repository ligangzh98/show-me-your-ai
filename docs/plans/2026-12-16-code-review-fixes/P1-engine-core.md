# P1 引擎核心修复（版本批次 V1）

> 读本文件前先读 [README.md](README.md) 的 §4 版本批次、§5 全局约定。
> 本阶段所有 Task 共用一次版本升级：engine 0.30.0 → 0.31.0，哈希域 v14 → v15，在 **E10** 统一落地。
> E1–E9、E11 实现时**先不要改版本号和 DOMAIN**，只改逻辑和测试；E10 最后一起升，并重录受影响的哈希断言。

**冷启动只需读**：`crates/engine/src/engine.rs:330-690`（submit / step / apply_command）、
`crates/engine/src/state.rs`（Entity / WorldState / DeployState）、`crates/engine/src/hash.rs`、
以及每个 Task 列出的文件。行号以 2026-12-16 工作区为准，动手前先 `Select-String` 核对。

---

## Task E1：单位指令选择集去重，`Entity.order` 只存摘要（审查 B1）

**问题**：`engine.rs:604` 取 `units.clone()`，`engine.rs:662` 对每个 id 执行 `e.order = Some(k.clone())`，
克隆的 `CommandKind` 带着完整 `units` 列表。`hash.rs:300` 再把它写进哈希。
一条 64 KiB 的 `Move{units:[自己的 id × 2 万]}` 会产生约 3 GB 分配；即使不重复，
N 个单位各存一份长度 N 的列表，每 tick 哈希多写 O(N²) 字节（250 单位 ≈ 500 KB/条指令）。

**设计**：
1. 选择集在应用前做"保序去重 + 归属过滤"，结果长度 ≤ 该席位实体数。
2. `Entity.order` 改为新类型 `OrderSummary`，不再存 `units`：

```rust
// crates/engine/src/state.rs
/// 单位当前指令的摘要（权威字段、入哈希）。只记"做什么"，不记"同批还有谁"。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderSummary {
    Move { to: GridPos },
    Attack { target: EntityId },
    Stop,
    Mine { target: Option<GridPos> },
}

impl OrderSummary {
    /// 只对单位类指令返回 Some；其余指令不会写进 order。
    pub fn from_command(k: &CommandKind) -> Option<Self> {
        match k {
            CommandKind::Move { to, .. } => Some(Self::Move { to: to.clone() }),
            CommandKind::Attack { target, .. } => Some(Self::Attack { target: *target }),
            CommandKind::Stop { .. } => Some(Self::Stop),
            CommandKind::Mine { target, .. } => Some(Self::Mine { target: target.clone() }),
            _ => None,
        }
    }
}
```

`Entity.order: Option<CommandKind>` → `Option<OrderSummary>`。已确认 `order` 只在
`engine.rs:662` 写、`hash.rs:300` 读，观察面不下发，所以改动不影响协议。

**Files**：
- Modify: `crates/engine/src/state.rs`（新增 `OrderSummary`，改 `Entity.order` 类型，`lib.rs` 里 `pub use`）
- Modify: `crates/engine/src/engine.rs:600-665`
- Modify: `crates/engine/src/hash.rs:176-185, 300`（新增 `put_opt_order`，删掉不再使用的 `put_opt_command` 若无其他调用）
- Modify: 所有测试里构造 `Entity { order: None, .. }` 的地方无需改；构造 `order: Some(CommandKind::..)` 的地方改成 `OrderSummary`（`Select-String -Path crates -Recurse -Pattern 'order: Some'` 找）
- Test: `crates/engine/tests/unit/movement.rs`（该文件已有 `engine(seed)`、`submit(engine, seat, seq, kind)` 夹具，初始实体 id 0 是席位 0 的 runner）

**Step 1：写失败测试**（`movement.rs` 末尾）

```rust
use engine::OrderSummary; // 加到文件顶部 use 列表

/// 审查 B1：同一 id 重复 2 万次的 Move 只按 1 次处理；order 不携带选择集。
#[test]
fn test_move_with_duplicated_units_is_deduped_and_order_is_summary() {
    let mut e = engine(7);
    let seat = Session::human_player(0);
    e.attach_session(seat.clone());
    let id: EntityId = 0;
    let to = GridPos { x: 5, y: 0 };
    let t0 = std::time::Instant::now();
    submit(&mut e, &seat, 1, CommandKind::Move { units: vec![id; 20_000], to: to.clone() });
    e.step();
    eprintln!("20000 重复 id 的 Move 应用耗时 {:?}", t0.elapsed()); // 只打印，不断言耗时
    let u = &e.world().entities[&id];
    assert_eq!(u.order, Some(OrderSummary::Move { to: to.clone() }), "order 只存摘要");
    assert_eq!(u.move_target, Some(to), "语义与单个 id 相同");
}

/// 去重不改变语义：重复 id 与单个 id 两个世界逐 tick 哈希相同。
#[test]
fn test_duplicated_units_hash_equals_single_unit() {
    let (mut a, mut b) = (engine(7), engine(7));
    let seat = Session::human_player(0);
    a.attach_session(seat.clone());
    b.attach_session(seat.clone());
    let to = GridPos { x: 5, y: 3 };
    submit(&mut a, &seat, 1, CommandKind::Move { units: vec![0; 100], to: to.clone() });
    submit(&mut b, &seat, 1, CommandKind::Move { units: vec![0], to });
    for t in 0..12 {
        a.step();
        b.step();
        assert_eq!(a.state_hash(), b.state_hash(), "tick {t} 哈希不同");
    }
}

/// 越权 id 与重复 id 混在一起：只作用于自己的单位，且不 panic。
#[test]
fn test_move_ignores_foreign_and_unknown_ids() {
    let mut e = engine(7);
    let seat = Session::human_player(0);
    e.attach_session(seat.clone());
    submit(&mut e, &seat, 1, CommandKind::Move { units: vec![999, 0, 999, 0], to: GridPos { x: 2, y: 2 } });
    e.step();
    assert_eq!(e.world().entities[&0].move_target, Some(GridPos { x: 2, y: 2 }));
    assert!(!e.world().entities.contains_key(&999));
}
```

> 注意：第一个测试在修改前**能编译但会因 `OrderSummary` 不存在而编译失败**，这就是"失败"。
> 第二个测试在修改前就能通过（语义本来相同），它是回归护栏，保留。

**Step 2**：`cargo test -p engine --test unit_deterministic test_move_with_duplicated` → 编译失败。

**Step 3：实现**（`engine.rs` 单位类指令分支）

```rust
// 保序去重 + 归属过滤：长度上界 = 本席位实体数，Bot 无法用重复 id 放大开销。
let raw: &[EntityId] = match k {
    CommandKind::Move { units, .. }
    | CommandKind::Attack { units, .. }
    | CommandKind::Stop { units }
    | CommandKind::Mine { units, .. } => units,
    _ => unreachable!("本臂只匹配单位类指令"),
};
let mut seen = BTreeSet::new();
let units: Vec<EntityId> = raw
    .iter()
    .copied()
    .filter(|id| seen.insert(*id) && owns(world, *id))
    .collect();
let summary = OrderSummary::from_command(k);
for id in units {
    // ……原循环体不变，只把最后的 `e.order = Some(k.clone())` 改为：
    e.order = summary.clone();
}
```

保序（首次出现顺序）而不是按 id 排序，是为了不改变现有"按提交顺序逐个应用"的语义。

**Step 4**：哈希编码

```rust
fn put_opt_order(out: &mut Vec<u8>, o: &Option<OrderSummary>) {
    match o {
        None => put_u8(out, 0),
        Some(OrderSummary::Move { to }) => { put_u8(out, 1); put_grid_pos(out, to); }
        Some(OrderSummary::Attack { target }) => { put_u8(out, 2); put_u64(out, *target); }
        Some(OrderSummary::Stop) => put_u8(out, 3),
        Some(OrderSummary::Mine { target }) => { put_u8(out, 4); put_opt_grid_pos(out, target); }
    }
}
```

`EntityId` 的实际类型以 `state.rs` 为准（若是 newtype 就取内部值）。DOMAIN 先不升（E10 统一升）。

**Step 5**：`cargo test --workspace` 全绿。哈希值固定断言（如果有测试把某个 hash 写死）此时会变，
先记录失败列表，E10 统一更新。

**验收**：20 000 重复 id 的指令单 tick 处理时间 < 1 ms（可在测试里用 `Instant` 打印，不做断言）。

**建议 commit**：`fix(engine): 单位指令选择集去重，order 只存摘要（防 Bot 放大攻击）`

---

## Task E2：`Mine{target}` 应用阶段不再寻路（审查 B2）

**问题**：`economy/mining.rs:107-121` 在指令应用阶段对每个 id 调 `building_cells(world, rules)`
和 `find_path_blocked(...)`。1 万个矿车 id × 每 tick 256 条指令 = 宿主卡死。E1 去重后上界变成
"本席位矿车数 × 256"，仍然不应在应用阶段做全图洪泛。

**设计**：应用阶段只写意图，可达性在 `tick_miners` 里每台矿车每 tick 最多判一次。

```rust
// mining.rs apply_miner_order, Mine{Some(cell)} 分支改为：
Some(cell) => {
    st.override_active = false;
    st.target_refinery = None;
    st.target_ore = Some((cell.x, cell.y));
    st.phase = MinerPhase::TravelingToOre;
    travel_to = Some(cell.clone());   // 由原有逻辑写入 move_target
}
```

`tick_miner` 的 `TravelingToOre` 分支增加"不可达即放弃"：由 E3 的自愈逻辑统一处理
（`move_target` 被移动层清掉但人不在目标格 → 判一次可达性 → 不可达回 Idle）。所以 **E2 依赖 E3**，
两者在同一个 PR 里做，先做 E3。

**Files**：
- Modify: `crates/engine/src/economy/mining.rs:107-123`
- Test: `crates/engine/tests/unit/mine_ore.rs`

**测试**：
1. 修改现有 `test_miner_mine_with_target_resets_target_cell`、
   `test_unreachable_ore_skipped_and_all_unreachable_stops`：不可达矿格的判定从"应用当 tick"推迟到
   "下一次 tick_miners"。断言改为"最多 2 tick 后 `target_ore` 被清空 / 改投可达格"，不能远程采集。
2. 新增 `test_mine_command_does_not_pathfind_per_unit`：构造 1 台矿车，提交
   `Mine{units:[id;5000], target:Some(不可达格)}`，step 一次，断言 `phase == TravelingToOre`
   且下一次 tick 后 `phase == Idle`、`target_ore` 不是那个不可达格。

**建议 commit**：`perf(engine): Mine 指令应用期只写意图，可达性移到 tick_miners`

---

## Task E3：矿车卡死自愈，无武器单位忽略 Attack（审查 B3）

**问题**：
- `mining.rs:135` 对 `Attack` 直接 `return Ok(())`，矿车状态仍是 `TravelingToOre/TravelingToRefinery`。
- `engine.rs:637-643` 对 Attack 清 `move_target`、设 `attack_target`。
- `combat.rs:260` 附近：矿车无武器，走清交战状态。
- `mining.rs:231`（以及去精炼厂的对应分支约 `:320`）的到达条件是 `cur == cell && move_target.is_none()`。
结果：矿车停在半路，`move_target` 为空，状态机每 tick 什么都不做，永久卡死。
框选全部单位（含矿车）后右键攻击就能触发；目标格被新建筑挡住、路径永久不可达时也会这样。

**设计**（两层都做）：
1. **入口层**：`apply_command` 对 `Attack`，若实体条目 `weapon.is_none()` 就整条跳过（不改 order、不改 move_target）。
   这和红警一致：选中矿车 + 坦克右键敌人，矿车不动。
2. **状态机自愈**：`tick_miner` 在 `TravelingToOre` / `TravelingToRefinery` 阶段，若
   `move_target.is_none() && cur != 目标格`，则：
   - 用本 tick 的 `blocked` 判一次可达性；
   - 可达 → 重写行程（调用现有 `write_travel`）；
   - 不可达 → `TravelingToOre` 回 `Idle` 并清 `target_ore`（下一 tick 自动选别的矿）；
     `TravelingToRefinery` 回 `Idle` 并清 `target_refinery`（下一 tick 选别的精炼厂；载量保留）。

防抖：为避免"可达但移动层每 tick 都失败"导致每 tick 都 A*，在 `MinerState` 加
`stuck_ticks: u8`，每次自愈 +1，达到 3 次直接回 Idle；进入 Mining/卸货时清零。
`MinerState` 新字段要进哈希（`hash.rs:222 put_miner`），随 E10 升域。

**Files**：
- Modify: `crates/engine/src/engine.rs`（Attack 分支加武器判断）
- Modify: `crates/engine/src/economy/mining.rs`（`tick_miner` 两个 Traveling 分支；`MinerState` 若定义在 `state.rs` 则改那里）
- Modify: `crates/engine/src/hash.rs:222`（`stuck_ticks`）
- Test: `crates/engine/tests/unit/mine_ore.rs`

**Step 1：失败测试**

```rust
/// 审查 B3：框选含矿车的部队下 Attack，矿车不受影响，继续采矿。
#[test]
fn test_attack_order_ignored_by_unarmed_miner() {
    // 用 Engine（不是裸 tick_econ），因为要走 apply_command。
    // 1. 矿车在 (5,5)，精炼厂在 (2,2)，矿格 (12,5)。跑到 phase == TravelingToOre。
    // 2. 提交 Attack{units:[miner], target: 敌方任一实体}。
    // 3. 再跑 200 tick，断言矿车 phase 经历过 Mining 且 funds 增加。
}

/// 审查 B3：行程中 move_target 被清掉（模拟任何外因），状态机自愈。
#[test]
fn test_miner_recovers_when_move_target_cleared_midway() {
    // 用 tick_econ 夹具：跑到 TravelingToOre，手动 e.move_target = None，
    // 再跑 200 tick，断言到达 Mining。
}

/// 审查 B3：目标矿格被围死（不可达），矿车回 Idle 并改投其他矿格。
#[test]
fn test_miner_abandons_unreachable_target_midway() {
    // walk_map 夹具：两块矿；跑到前往矿 A 途中，把通往 A 的唯一通道设为不可走
    // （改 map cells），断言 3 tick 内 target_ore 变成矿 B 或 None，且 stuck_ticks ≤ 3。
}
```

**Step 2**：跑这 3 个测试 → 前两个超时失败（矿车不动），第三个失败。

**Step 3**：实现。入口层：

```rust
CommandKind::Attack { target, .. } => {
    let armed = world.entities.get(&id)
        .and_then(|e| rules.items.get(&e.kind))
        .map_or(false, |d| d.weapon.is_some());
    if !armed { continue; }
    // ……原逻辑
}
```

放在"队伍纪律"检查之后、`apply_miner_order` 之前。

**Step 4**：全量测试。`mine_ore.rs` 现有测试应全部不变地通过（自愈只在异常路径触发）。

**建议 commit**：`fix(engine): 矿车被下 Attack 或路径失效时不再永久卡死`

---

## Task E4：一座生产建筑被毁不再取消同类别整条队列（审查 B14）

**问题**：`production.rs:561-580` 的 `on_building_destroyed` 无条件 `world.queues.remove(&(player, category))`
并退款。有 2 座兵营时被打掉 1 座，整条步兵队列被清空，与"多建筑加速"设计矛盾。

**设计**：移除后如果该席位仍有**其它**已完成的同类生产建筑，只清 `primary_producer`，不动队列。

```rust
pub fn on_building_destroyed(world: &mut WorldState, id: EntityId, rules: &Ruleset) {
    world.primary_producer.retain(|_, primary| *primary != id);
    let Some(e) = world.entities.get(&id) else { return };
    let player = e.owner;
    let Some(category) = rules.items.get(&e.kind).and_then(|d| d.produces) else { return };
    // 本钩子在实体移除前调用：计数时排除自己。
    if has_completed_producer_except(world, rules, player, category, id) {
        return;
    }
    // ……原退款逻辑
}
```

`has_completed_producer_except` 复制 `has_completed_producer`（同文件）的判定，多一个 `id != except` 条件；
然后让 `has_completed_producer` 调用它（`except = EntityId::MAX` 或改成 `Option`），保持单一实现。

**测试**（`tests/unit/production.rs`）：
- `test_destroying_one_of_two_barracks_keeps_queue`：2 座兵营、队列 3 个步兵且第一个已付一部分；
  `apply_damage` 打掉 1 座 → 队列长度仍为 3，资金不变；再打掉第 2 座 → 队列清空，资金 += 已付。
- `test_selling_one_of_two_factories_keeps_queue`：同上，用 `apply_sell`。

**建议 commit**：`fix(engine): 同类生产建筑尚存时，被毁不再清空整条队列`

---

## Task E5：建筑单槽计入待放置建筑；可取消待放置并退款（审查 B11 引擎侧，需 Q2 批准）

**问题**：
- `production.rs:307-315` 的建筑单槽只看 `queues`，不看 `pending_placement`。建好但没放的建筑可以无限堆积，
  官方 AI 放置失败重试时就会重复下单（见 P5 A3）。`deploy.rs` 里 `QueueBusy` 的文档说的是"已有在建/待放置条目时拒绝"，代码与文档不符。
- `apply_cancel_production`（`production.rs:588`）在队列为空时返回 `QueueEmpty`，所以待放置的建筑已全额付款却无法取消。

**设计**：
1. 建筑忙碌 = 队列非空 **或** `pending_placement` 中有本席位条目。
2. `CancelProduction{Building}`：队列非空时行为不变；队列为空且有本席位待放置条目时，
   移除**最早**的一条，并按该条目 `cost` 全额退款（待放置条目一定已付清全款；规则表运行中不变，直接查 `rules.items[item].cost`）。
3. `pending_placement` 结构不变（`Vec<(PlayerId, ItemId)>`），不需要改哈希编码。

```rust
// apply_enqueue 建筑分支
if category == ItemCategory::Building {
    let busy = world.queues.get(&(player, ItemCategory::Building)).map_or(false, |q| !q.is_empty())
        || world.pending_placement.iter().any(|(p, _)| *p == player);
    if busy { return Err(CmdError::QueueBusy { player, item }); }
}

// apply_cancel_production 开头
let key = (player, category);
let queue_empty = world.queues.get(&key).map_or(true, |q| q.is_empty());
if category == ItemCategory::Building && queue_empty {
    if let Some(pos) = world.pending_placement.iter().position(|(p, _)| *p == player) {
        let (_, item) = world.pending_placement.remove(pos);
        let refund = rules.items.get(&item).map_or(0, |d| d.cost.max(0));
        if let Some(ps) = world.players.get_mut(&player) {
            ps.funds = ps.funds.saturating_add(refund);
        }
        return Ok(());
    }
}
// ……原逻辑（注意 `_rules` 参数改名为 `rules`）
```

**连带影响（必须一起改）**：
- `crates/client/src/ui.rs::can_enqueue`（约 150-210 行）：建筑页在本席位有待放置时置灰，原因文案"有建筑待放置"（走 `l10n`）。
- `bots/llm_commander/commander.py::PlanQueue.dispatch` 与 `hybrid.py` 建造派发：同口径（P5 A10 会处理，这里只确认 Bot 不会因 `QueueBusy` 进入死循环——引擎拒绝是静默的，Bot 下一轮会重试，可接受）。
- `docs/测试规约.md` 若有"单槽"条目，补一句"含待放置"。

**测试**（`tests/unit/production.rs`）：
- `test_building_slot_busy_while_pending_placement`：造完电厂进入 pending → 再 `Build` 返回 `QueueBusy`，资金不变。
- `test_cancel_pending_placement_refunds_full_cost`：pending 电厂 → `CancelProduction{Building}` → pending 为空，funds += 600（以 first.toml 为准）。
- `test_cancel_building_prefers_queue_over_pending`：这种情况在新规则下不可能同时出现，写一个断言型测试：队列非空时 pending 必为空（构造不出来就跳过此用例，不要硬造非法状态）。

**建议 commit**：`fix(engine): 待放置建筑占用建筑槽，可取消并全额退款`

---

## Task E6：部署时清空移动/攻击字段，取消部署还原原坐标（审查 B15）

**问题**：`deploy.rs:214-222` 只改 `kind/hp/pos/deploy`，`move_target / attack_target / order / move_int`
原样保留：
- 建造厂（速度 0）身上一直挂着 `move_target`，`combat.rs` 的 `claimed_by_lower_id`（约 456 行）会认为它永久认领了那个槽位；
- 取消部署后，MCV 会继续走向旧目标；位置停在部署偏移后的 `at`，不回到部署前的 `orig`。

**设计**：
1. 部署原子转移时清空：`move_target = None; attack_target = None; auto_attack = false; order = None; move_int.path_param = 0;`（`remainder` 也清 0）。
2. `DeployState::BuildingUnderConstruction` 增加 `orig: GridPos`（部署前 MCV 左上角格）。取消部署时把 `pos_x/pos_y` 还原到 `orig`。
3. `hash.rs:206 put_deploy_state` 编码 `orig`（随 E10 升域）。

**Files**：`crates/engine/src/deploy.rs:195-223` 及 `apply_cancel_deploy`、`state.rs`（DeployState）、`hash.rs:206`、所有构造 `BuildingUnderConstruction { .. }` 的测试（`Select-String -Pattern 'BuildingUnderConstruction \{'`）。

**测试**（`tests/unit/mcv_state.rs`）：
- `test_deploy_clears_motion_fields`：MCV 带 `move_target` 和 `order` 时部署 → 两者为 None。
- `test_cancel_deploy_restores_original_cell`：在 3×2 偏移生效的位置部署（复用现有 `deploy_anchor` 测试的布局），取消 → `pos` 等于部署前，且 `move_target` 为 None。

**建议 commit**：`fix(engine): 部署清空移动态，取消部署还原原位`

---

## Task E7：多席位寻路预算不再饿死高 id 单位（审查 B16）

**问题**：`move_/integrator.rs:99-180`，`MAX_REPATHS_PER_TICK = 8`，按实体 id 升序分配；
预算用完的单位直接 `continue`（原地不动）。追击时目标每移动一格都要重算，8 个以上低 id 单位追击时，
高 id 单位一步都不走。初始实体 id 按席位排列，所以这也是一种座位偏差。

**设计**（保持确定性，不引入新隐藏状态）：
1. **轮转起点**：本 tick 需要重算的单位列表按 id 升序后，从下标 `(world.tick as usize) % len` 开始分配预算（环形）。只依赖 `tick`，无新状态。
2. **预算用完时沿旧 leg 走**：若单位已有缓存 leg 且 `next` 指向的路点当前仍可走（不在 `building_cells` 内），继续沿旧 leg 推进，而不是原地不动。无旧 leg 才等待。

**Files**：`crates/engine/src/move_/integrator.rs:92-180`；Test：`crates/engine/tests/integration/multi_seat.rs`。

**测试**：
- `test_repath_budget_rotates_across_ticks`：3 席世界，20 个单位同时追击各自的移动目标（每 tick 改目标格），跑 40 tick，断言**每个**单位位置都发生过变化。
- 现有 `test_perf_five_seats_250_units`（release）p95 不退化（手动跑一次记录数值，不改闸门）。

**注意**：这会改变 ≥3 席对局的演进，1v1 不受影响（1v1 不走缓存）。多席位的固定哈希断言（若有）在 E10 一起更新。

**建议 commit**：`fix(engine): 多席位寻路预算轮转分配，预算外沿旧路径前进`

---

## Task E8：状态哈希覆盖败因集合，写明移动缓存契约（审查 D1）

**问题**：
- `resigned / disconnected / eliminated` 存在 `Engine` 而不是 `WorldState`，会影响未来演进（`eliminated` 决定 ≥3 席时指令是否生效），但不进哈希。
- ≥3 席的 `MoveCache`（`retry_at`、legs）影响演进，也不进哈希。

**设计**：
1. **败因集合进哈希**：两种做法：
   - (a) 挪进 `WorldState`：状态归一，但 `WorldState` 没有 `Default`，测试里有十几处 `WorldState { .. }` 字面量（`production.rs`、`mcv_state.rs`、`multi_seat.rs`、`deterministic.rs` 等的 `world()` 夹具）全部要补字段，改动面大。
   - (b) **推荐**：字段留在 `Engine`，新增 `hash::hash_state_with_verdict(world, &VerdictView { resigned, disconnected, eliminated })`，`Engine::state_hash` 改调它；`hash_state(world)` 保留给只关心世界的测试。
     编码顺序：先 `put_world`，再三个集合（`put_u64(len)` + 升序元素；`eliminated` 的值编码 `(tick: u64, result: u8 判别值)`）。
   回放与 CI 的哈希门禁用的是 `Engine::state_hash`，所以 (b) 已覆盖"决定未来演进的状态都在哈希里"这一目标。
2. **移动缓存不进哈希，但写明契约**：在 `hash.rs` 模块文档和设计文档"确定性"一节加一句：
   "状态哈希保证'从 tick 0 按日志回放'一致；`MoveCache` 是派生加速结构，不保证'从中途快照恢复'一致。
   将来做快照/续局，必须把 `MoveCache` 一并序列化或在恢复时禁用缓存重放。"
   E7 已去掉"预算轮转游标"这类隐藏状态，剩下的 `retry_at` 只依赖 tick，可接受。

**Files**：`crates/engine/src/{engine,hash}.rs`（采用 (a) 时还有 `state.rs`、`verdict/update.rs` 与全部 `WorldState` 字面量夹具）、
`docs/superpowers/specs/2026-12-12-ra2-like-rts-design.md`（确定性一节补契约，不改其他内容）。

**测试**（`tests/unit/deterministic.rs`）：
- `test_hash_covers_resigned_set`：两个相同引擎，A 提交 `Resign`（在一个不会立刻终局的 5 席世界里），B 不提交；step 后哈希不同。
- 现有所有终局测试不变通过。

**建议 commit**：`fix(engine): 败因集合并入世界状态并入哈希；写明移动缓存契约`

---

## Task E9：实体移除收敛到单一入口（审查 D5）

**问题**：`combat.rs:80-100 apply_damage` 与 `economy/repair.rs:59-100 apply_sell` 各自写了一遍
"`on_building_destroyed` → `entities.remove` → 清理全表引用"；`verdict/update.rs:133 destroy_seat` 通过
`apply_damage(i64::MAX)` 间接复用。以后加集结点、运输等引用字段时容易漏改一处，留下悬挂引用。

**设计**：新建 `crates/engine/src/lifecycle.rs`：

```rust
/// 移除实体的唯一入口：生产钩子 → 移除 → 清理所有指向它的引用。
/// 调用方负责"为什么移除"（击毁/出售/席位淘汰），本函数只负责"移除后世界一致"。
pub fn remove_entity(world: &mut WorldState, rules: &Ruleset, id: EntityId) {
    crate::economy::production::on_building_destroyed(world, id, rules);
    if world.entities.remove(&id).is_none() { return; }
    for e in world.entities.values_mut() {
        if e.attack_target == Some(id) {
            e.attack_target = None;
            // 下面这行的条件必须与当前 apply_damage / apply_sell 的口径逐字一致，
            // 实现前先对比两处现有代码，取它们的并集语义，并在注释里写清。
            if !e.auto_attack { e.move_target = None; e.move_int.path_param = 0; }
            e.auto_attack = false;
        }
        // 矿车引用精炼厂：target_refinery == Some(id) 时清空并回 Idle（若现有代码在别处处理，迁移到这里）。
    }
}
```

`apply_damage`、`apply_sell`、`destroy_seat` 都改为调用 `remove_entity`。

**要点**：这是**纯重构**，目标是"行为完全不变"。先对比两处现有清理代码：
- 若两处语义相同 → 合并后所有测试与哈希不变。
- 若有差异（例如 `apply_sell` 对 `auto_attack` 单位不清 `move_target`，HANDOFF §14 提过）→ 以差异中"更正确"的一方为准，在 commit message 写明行为变化，并补一个测试锁住。

**测试**：新增 `test_remove_entity_clears_all_references`（`tests/unit/combat.rs`）：A 攻击 B、矿车 C 以 B（精炼厂）为卸货目标，`remove_entity(B)` 后 A、C 均无悬挂引用。其余测试不变通过。

**建议 commit**：`refactor(engine): 实体移除收敛到 lifecycle::remove_entity`

---

## Task E10：哈希域 v15 统一升级 + 静态地形层改摘要（审查 O3，收口 V1 批次）

**问题**：`hash.rs:323-327 put_map` 每 tick 把整个可走层 `m.cells`（128×128 = 16 KB）写进哈希。

**前置核实**：`Select-String -Path crates/engine/src -Recurse -Pattern 'cells\[|cells\.(iter_mut|push|clear)|\.cells ='`，
确认 `map.cells` 在初始化后不再被写。若存在运行时写入，本项改为"写入时同步更新摘要"。

**设计**：
1. `MapState` 增加非序列化缓存 `cells_digest: [u8; 32]`（构造时 `blake3::hash(&cells)` 计算）。若 `MapState` 派生了 `Serialize`/`PartialEq`，给该字段加 `#[serde(skip)]` 并在反序列化后重算；`PartialEq` 手写或让摘要参与比较都可以，保持"cells 相同 ⇔ 摘要相同"。
2. `put_map` 改写 `put_u64(len)` + `out.extend_from_slice(&m.cells_digest)`。
3. `DOMAIN` 改为 `b"ra2-world-state-v15"`，在 `hash.rs:30-45` 的版本历史注释里追加一行：
   `v15：Entity.order 改 OrderSummary（E1）、MinerState.stuck_ticks（E3）、DeployState.orig（E6）、败因集合入世界（E8）、map.cells 改摘要（E10）`。
4. `crates/engine/Cargo.toml` `version = "0.31.0"`；`cargo build` 更新 `Cargo.lock`。
5. 若 E11 改了 `TickRecord` 结构则 `LOG_FORMAT` 3 → 4，否则不动。

**测试**：
- 更新所有把哈希写死的断言（E1–E9 期间记录的失败列表）。更新方式：跑一次打印新值、人工确认只因域/编码变化而变，再写回。
- 新增 `test_hash_independent_of_cells_copy`：两个 cells 内容相同但分别构造的世界哈希相同；改一格可走性后哈希不同。

**验收**：P7 的 PF0 基准此时录制（V1 之后所有性能项都对这个基准做等价比对）。

**建议 commit**：`chore(engine): engine 0.31.0 / 哈希域 v15（V1 批次收口）`

---

## Task E11：drain 阶段的空操作记录也有上限（审查 B17）

**问题**：`intake.rs:215` 附近，drain 阶段的 OverCap 空操作没有上限：每席位每 tick 最多 2048 − 256 = 1792 条，
5 席接近 9000 条/tick，全部写进 `TickRecord`、日志并常驻内存（`applied_log`）。`NO_OP_RECORD_CAP` 只管 submit 阶段。

**设计**：drain 产生的 no-op 与 submit 阶段共用同一个每 tick 上限：

```rust
// intake::drain 签名增加 `record_cap: usize` 与 `truncated: &mut u64`
// 或返回 (applied, no_ops, truncated_count)。step() 里：
let remaining = intake::NO_OP_RECORD_CAP;
// 先放 drain 的，再放 submit 的，总数不超过 NO_OP_RECORD_CAP，超出部分累加 self.no_ops_truncated。
```

`TickRecord` 结构不变 → `LOG_FORMAT` 不升。回放不读 no-op，不影响确定性。

**测试**（`tests/integration/tick_loop.rs`）：
`test_drain_no_ops_are_capped`：一个席位单 tick 提交 2048 条有效指令（`cmd_cap_per_tick` 以外的 1792 条被 drain 丢弃），
断言 `applied_log.last().no_ops.len() <= NO_OP_RECORD_CAP` 且 `no_ops_truncated()` 增加了差额。

**建议 commit**：`fix(engine): drain 阶段空操作记录纳入每 tick 上限`

---

## 附录 P1-T：单测清单与验收标准（逐 Task）

> 本附录是上文各 Task "测试"小节的**完整版**，二者冲突时以本附录为准。
> 夹具约定：下表"夹具"列写的是**该测试文件里已存在**的辅助函数，直接复用，不要新造。
> 运行单个测试：`cargo test -p engine --test <test 目标名> <测试名> -- --nocapture`；目标名见 `crates/engine/Cargo.toml` 的 `[[test]] name`。
> 每个 Task 的验收分三层：**A 自动**（必须）、**B 回归**（既有测试的处理）、**C 指标/手动**（记录进 commit message 或 HANDOFF）。

### E1 选择集去重 + OrderSummary

**新增单测**（`unit_movement`，夹具 `engine(seed)`、`submit()`、`Session::human_player(0)`；代码见 E1 Step 1）

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_move_with_duplicated_units_is_deduped_and_order_is_summary` | runner id 0，`Move{units:[0;20000]}` | `order == Some(OrderSummary::Move{to})`；`move_target == Some(to)` |
| `test_duplicated_units_hash_equals_single_unit` | 两引擎同 seed，`[0;100]` vs `[0]` | 12 个 tick 逐 tick `state_hash` 相等 |
| `test_move_ignores_foreign_and_unknown_ids` | `units:[999,0,999,0]` | id 0 生效，不 panic，不创建 999 |

**新增单测**（`unit_deterministic`，夹具 `baseline()`、`entity_alpha()`）

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_order_summary_variants_change_hash` | `baseline()` 的 alpha 依次设 `order = None / Move{(1,1)} / Move{(1,2)} / Attack{5} / Stop / Mine{None} / Mine{Some((3,3))}` | 7 个哈希两两不同 |

**B 回归**：
- `test_hash_changes_on_any_authoritative_field`（`deterministic.rs:181`）里改 `order` 字段的分支，把 `Some(CommandKind::..)` 改成 `Some(OrderSummary::..)`，断言不变。
- 全仓库 `Select-String -Path crates,bots -Recurse -Pattern 'order: Some\('` 命中的测试全部改写；`order: None` 不用动。

**A 自动验收**：`cargo test -p engine` 全绿。
**C 指标**：`test_move_with_duplicated...` 打印的耗时 < 1 ms（release）/ < 20 ms（debug），写进 commit message。

### E3 矿车自愈 + 无武器忽略 Attack（先于 E2）

**新增单测**（`unit_mine_ore`，夹具 `rules()`、`miner_ent()`、`refinery_ent()`、`ore_of()`、`world()`、`walk_map()`、`world_with_map()`、`tick_econ()`、`run_until()`、`miner_state()`）

```rust
/// 行程中 move_target 被外因清掉：3 tick 内恢复行程，最终开采。
#[test]
fn test_miner_recovers_when_move_target_cleared_midway() {
    let r = rules();
    let mut w = world(0, vec![refinery_ent(1, 0, 0, 0), miner_ent(2, 0, 4, 0)], ore_of(&[((20, 0), 1000)]));
    assert!(run_until(&mut w, &r, 50, |w| miner_state(w, 2).phase == MinerPhase::TravelingToOre));
    tick_econ(&mut w, &r); // 走出起点
    w.entities.get_mut(&2).unwrap().move_target = None; // 模拟 Attack 清目标
    assert!(run_until(&mut w, &r, 3, |w| w.entities[&2].move_target.is_some()), "3 tick 内重写行程");
    assert!(run_until(&mut w, &r, 400, |w| miner_state(w, 2).phase == MinerPhase::Mining), "最终开采");
}

/// 半路通道被封死：回 Idle 并改投另一块可达矿。
#[test]
fn test_miner_abandons_unreachable_target_midway() {
    let r = rules();
    // 16×5 图：矿 A 在 (14,2)，被 x=12 一整列墙隔开（先留缺口 (12,2)），矿 B 在 (2,4)。
    let ore = ore_of(&[((14, 2), 1000), ((2, 4), 1000)]);
    let wall: Vec<(i32, i32)> = (0..5).filter(|y| *y != 2).map(|y| (12, y)).collect();
    let mut w = world_with_map(0, vec![refinery_ent(1, 0, 0, 0), miner_ent(2, 0, 8, 2)], walk_map(16, 5, &wall, ore));
    // 让矿车先锁定 A（离得更近），跑到 TravelingToOre。
    assert!(run_until(&mut w, &r, 30, |w| miner_state(w, 2).target_ore == Some((14, 2))));
    // 封死缺口。
    let idx = (2 * 16 + 12) as usize;
    w.map.cells[idx] = 0;
    assert!(run_until(&mut w, &r, 10, |w| miner_state(w, 2).target_ore != Some((14, 2))), "放弃不可达目标");
    assert!(run_until(&mut w, &r, 400, |w| miner_state(w, 2).phase == MinerPhase::Mining
        && miner_state(w, 2).target_ore == Some((2, 4))), "改投矿 B 并开采");
}
```
（坐标按实际 `select_ore` 的就近规则调整，保证初始先选 A；若初始选了 B，把 A 挪近。）

**新增单测**（`unit_combat` 或新文件均可；推荐 `unit_mine_ore`，用 `Engine::new_with_world(EngineConfig::default(), w, map_data, r)`，`map_data` 照 `production.rs::map_data()` 写一个 24×8 全空地版本）

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_attack_order_ignored_by_unarmed_miner` | 席位 0：精炼厂 + 矿车（TravelingToOre）；席位 1：一个步兵；提交 `Attack{units:[矿车], target: 步兵}` | 应用后矿车 `attack_target == None`、`order` 不变、`move_target` 不变；再跑 300 tick 资金增加 |
| `test_attack_mixed_selection_only_armed_units_engage` | 同上 + 席位 0 一个步兵；`Attack{units:[矿车, 步兵]}` | 步兵 `attack_target == Some(..)`；矿车不受影响 |
| `test_miner_stuck_ticks_reset_on_mining` | 走完自愈流程到 Mining | `miner_state.stuck_ticks == 0` |

**B 回归**：`mine_ore.rs` 全部既有测试**不修改断言**直接通过（自愈只在异常路径触发）。`deterministic.rs::test_miner_state_and_ore_reserves_in_state_hash` 补一行：改 `stuck_ticks` 哈希变化。

**A 自动验收**：`cargo test -p engine --test unit_mine_ore --test unit_deterministic` 全绿。

### E2 Mine 指令应用期不寻路（在 E3 之后）

**新增单测**（`unit_mine_ore`）

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_mine_command_does_not_pathfind_per_unit` | 1 台矿车，`apply_miner_order(w, r, id, &Mine{units:[id;5000], target:Some(不可达格)})` 循环 5000 次模拟应用（或走 Engine 提交一次） | 应用后 `phase == TravelingToOre`、`target_ore == Some(不可达格)`；`tick_econ` 2 次后 `target_ore != Some(不可达格)` |
| `test_mine_explicit_target_reachable_still_mines` | 指定可达矿格 | 与改动前同样到达并开采（经济断言） |

**B 回归（预期需要改断言）**：
- `test_miner_mine_with_target_resets_target_cell`（`mine_ore.rs:382`）
- `test_unreachable_ore_skipped_and_all_unreachable_stops`（`mine_ore.rs:545`）

改法：凡断言"应用 `Mine{Some(不可达)}` 后**立即** `target_ore == None`"的，改为"≤ 2 次 `tick_econ` 后 `target_ore` 不等于该格，且全程资金不增加（无远程采集）"。在测试注释里写明"E2：不可达判定从应用期推迟到 tick 期"。

**C 指标**：用 `perf_bench`（P7 PF0）或临时 `Instant` 测"`Mine{units:[id;5000]}` 单条应用耗时"，改动前后对比写进 commit message。

### E4 兵营被毁保留同类队列

**新增单测**（`unit_production`，夹具 `rules()`、`ent()`、`world()`、`q()`、`full_power()`、`tick_production`、`on_building_destroyed`）

```rust
#[test]
fn test_destroying_one_of_two_barracks_keeps_queue() {
    let r = rules();
    let mut w = world(10_000, vec![ent(1, 0, BARRACKS, 0, 0), ent(2, 0, BARRACKS, 4, 0), ent(3, 0, POWER_PLANT, 0, 4)]);
    for _ in 0..3 { apply_enqueue(&mut w, &r, 0, INFANTRY).unwrap(); }
    for _ in 0..10 { tick_production(&mut w, &r, &full_power()); }
    let funds = w.players[&0].funds;
    let before = q(&w, 0, ItemCategory::Infantry);
    on_building_destroyed(&mut w, 1, &r);
    w.entities.remove(&1); // 钩子契约：调用方随后移除实体
    assert_eq!(q(&w, 0, ItemCategory::Infantry), before, "仍有兵营：队列原样保留");
    assert_eq!(w.players[&0].funds, funds, "不退款");
    on_building_destroyed(&mut w, 2, &r);
    assert!(q(&w, 0, ItemCategory::Infantry).is_empty(), "最后一座兵营被毁：取消");
    assert!(w.players[&0].funds > funds, "退已付");
}
```

| 其他新增 | 断言 |
|---|---|
| `test_destroyed_primary_producer_falls_back` | 两座兵营、主厂设为 2；毁 2 → `primary_producer` 不再指向 2，队列保留，后续出兵位置在兵营 1 旁 |
| `test_selling_one_of_two_factories_keeps_queue` | 用 `apply_sell`（`economy/repair.rs`）卖一座车厂，载具队列保留 |

**B 回归**：`test_production_building_destroyed_cancels_only_its_category_queue`（`production.rs:361`）每类只有一座建筑，**断言不变**直接通过——它就是"最后一座被毁才取消"的回归护栏。`test_kill_production_building_refunds_queue_through_tick_combat`（`combat.rs:430`）同样应原样通过。

### E5 待放置占槽 + 取消退款

**新增单测**（`unit_production`）

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_building_slot_busy_while_pending_placement` | 建造厂 + 资金 10000；`w.pending_placement.push((0, POWER_PLANT))` | `apply_enqueue(.., POWER_PLANT)` 返回 `Err(CmdError::QueueBusy{..})`，资金与队列不变 |
| `test_cancel_pending_placement_refunds_full_cost` | 同上 pending 电厂，资金 1000 | `apply_cancel_production(.., Building)` 返回 Ok；pending 为空；资金 = 1000 + 600 |
| `test_cancel_pending_only_affects_own_seat` | pending = [(1, 电厂), (0, 兵营)] | 席位 0 取消后 pending = [(1, 电厂)]；席位 1 资金不变 |
| `test_cancel_building_with_empty_queue_and_no_pending_is_error` | 无队列无 pending | 返回 `Err(CmdError::QueueEmpty{..})`（原行为） |
| `test_unit_queue_not_blocked_by_pending_building` | pending 电厂 + 兵营 | `apply_enqueue(.., INFANTRY)` 成功 |
| `test_full_flow_build_complete_cancel` | 建造厂；入队电厂，`tick_production` 跑到进入 pending | 进入 pending 时资金已扣 600；取消后资金回到初值 |

**B 回归**：检查 `production.rs` 中依赖"pending 存在时还能再 Build"的测试（`Select-String -Path crates/engine/tests -Recurse -Pattern 'pending_placement'`），若存在按新规则改写并注明 E5。
**客户端连带**（P4 范围，但 E5 合并前必须有）：`crates/client/src/ui.rs` tests 新增 `test_can_enqueue_building_disabled_while_pending`。

**A 自动验收**：`cargo test -p engine --test unit_production` + `cargo test -p client` 全绿。
**C 手动**：真人局造电厂完成后不放置，再点电厂图标 → 置灰"有建筑待放置"；右键取消 → 资金回到点击前（这是 RA2 手感，交给用户试玩确认）。

### E6 部署清移动态 + 取消还原

**新增单测**（`unit_mcv_state`，夹具 `rules()`、`blank_map()`、`ent()`、`mcv()`、`world()`）

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_deploy_clears_motion_fields` | `mcv(1,0,4,4,1000)`，手动设 `move_target=Some((9,9))`、`order=Some(OrderSummary::Move{..})`、`move_int.path_param=3` | `apply_deploy` 后 `move_target/attack_target/order == None`、`path_param == 0`、`auto_attack == false` |
| `test_cancel_deploy_restores_original_cell` | MCV 在会触发 `deploy_anchor` 偏移的位置（复用 `mcv_state.rs` 或 `deploy` 相关测试里的偏移布局） | 部署后 `pos != orig`；`apply_cancel_deploy` 后 `pos == orig`、`deploy == Some(McvMobile)`、`move_target == None` |
| `test_deploy_state_orig_in_hash` | 两个世界只差 `DeployState::BuildingUnderConstruction.orig` | 哈希不同 |

**B 回归**：`test_mcv_deploy_transition_atomically`、`test_under_construction_cancel_return_mobile_mcv`、`test_hash_tracks_progress_and_from_item` 需要在构造 `BuildingUnderConstruction` 时补 `orig` 字段；`test_under_construction_cancel_return_mobile_mcv` 若断言过取消后的位置，按"还原到 orig"更新并注明。

### E7 多席位寻路预算轮转

**新增单测**（`unit_movement`，该文件已有 `test_cached_movement_matches_uncached_on_open_map`（`:240`）和 `test_unreachable_movers_do_not_starve_repath_budget`（`:302`），复用其中构造 ≥3 席世界与 `MoveCache` 的代码）

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_repath_budget_rotates_across_ticks` | 3 席、20 个 runner（id 0..19），每 tick 给每个单位设一个新的 `move_target`（例如在两个目标格之间交替），调用 `step_movement_with_cache` 40 次 | 每个单位的位置在 40 tick 内**都**变化过（记录初始位置，最后比较） |
| `test_over_budget_unit_continues_on_old_leg` | 9 个单位都有缓存 leg；第 9 个本 tick 分不到预算但旧 leg 下一路点可走 | 该 tick 第 9 个单位位置前进 |
| `test_rotation_is_deterministic` | 同一初始世界跑两次 40 tick | 逐 tick `hash_state` 相同 |

**B 回归**：`test_cached_movement_matches_uncached_on_open_map` 若断言"缓存与无缓存逐 tick 相同"，在预算不饱和的场景下应仍成立；若该测试场景会饱和预算导致不同，**不要改断言**，先确认是不是 E7 的行为变化，再在测试注释写清楚后更新。`test_perf_five_seats_250_units` 闸门（max 25 ms）必须仍通过。

### E8 败因集合入哈希

**新增单测**（`integration_multi_seat`，夹具 `world(seats, entities)`、`engine(w, teams)`、`infantry()`、`mcv()`）

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_hash_covers_resigned_set` | 5 席、每席一台 MCV（不会立刻终局）；引擎 A 席位 0 提交 `Resign`，B 不提交；各 step 1 次 | `a.state_hash() != b.state_hash()` |
| `test_hash_covers_disconnected_set` | 同上，A 调 `mark_disconnected(0)` | 哈希不同 |
| `test_hash_covers_eliminated_map` | 同上，A 中席位 0 只剩步兵（下一 tick 出局） | step 后哈希不同，且 `eliminated` 含 0 |
| `test_engine_hash_is_reproducible_without_verdicts` | 两个相同引擎、无任何败因，各 step 5 次 | 两者 `state_hash()` 相同；`hash_state(world)` 仍可调用且两者相同（世界级 API 未被破坏） |

**B 回归**：所有把 `engine.state_hash()` 写死的断言在 E10 统一重录；`hash_state(&world)` 的写死值不受 E8 影响。

### E9 实体移除单入口

**新增单测**（`unit_combat`，夹具 `rules()`、`ent()`、`world()`；该文件规则表里有 `GUNNER`、`DUCK`、`BARRACKS`）

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_remove_entity_clears_attack_references` | A(GUNNER) 攻击 B(DUCK)，C(GUNNER) 也攻击 B；`remove_entity(B)` | A、C 的 `attack_target == None`；B 不在实体表 |
| `test_remove_entity_keeps_move_for_auto_attackers` | A 在移动中自动索敌 B（`auto_attack=true`、有 `move_target`） | 移除 B 后 A 的 `move_target` 保留（与 HANDOFF §14 口径一致） |
| `test_remove_entity_runs_production_hook` | 移除有队列的兵营（唯一一座） | 队列取消并退款（与 E4 口径一致） |
| `test_apply_damage_and_sell_and_destroy_seat_agree` | 三个相同世界分别用击毁、出售、`destroy_seat` 移除同一建筑 | 三者除资金（出售有返还）外，实体表与所有引用字段完全相同 |

**B 回归**：`test_death_cleans_attack_references`、`test_sell_building_keeps_moving_auto_target_move_order`、`test_moving_auto_target_death_keeps_move_order` **断言不改**直接通过——这是"纯重构"的证明。如有失败，说明两处原实现确有差异，按 E9 正文处理并在 commit message 写明。

### E10 哈希域 v15 + 静态层摘要

**新增单测**（`unit_deterministic`）

| 测试名 | 断言 |
|---|---|
| `test_hash_independent_of_cells_copy` | 两个分别构造、`cells` 内容相同的世界哈希相同 |
| `test_hash_changes_when_cell_walkability_changes` | 改一格可走性（并重算摘要）后哈希不同 |
| `test_domain_is_v15` | `hash.rs` 若不导出 DOMAIN，改为测"对空世界的哈希等于一个写死值"，写死值在本 Task 首次运行时录入 |

**B 回归（预期全部要重录）**：所有写死 `state_hash`/`hash_state` 值的断言、`regression_m0_smoke`/`m1_economic`/`m2_combat_endgame` 的金标准。重录流程：
1. 修改前在 `main` 上跑一次，保存失败前的期望值清单（`cargo test --workspace 2>&1 | Select-String 'left:|right:'` 存到 `out/hash_rerecord_before.txt`）；
2. 修改后打印新值；
3. **逐条确认**新旧差异只来自 E1/E3/E6/E8/E10 的编码变化：做法是临时把 DOMAIN 改回 v14、把 E10 摘要关掉，只保留 E1–E9 的行为修复，确认 m0/m1 回归在"无矿车异常、无部署、无多兵营"的场景下**行为**一致（实体位置/资金序列相同）——这一步可以用回归测试里已有的"逐 tick 位置/资金"断言；
4. 回填新值。

**A 自动验收**：`cargo test --workspace` 全绿；`cargo build --release --workspace` 后 `target/release/tcp_host --fast` 同 seed 跑两次哈希一致（命令见 `scripts/README.md`）。

### E11 drain 阶段 no-op 上限

**新增单测**（`integration_tick_loop`，夹具 `engine()`、`engine_with(cfg)`、`seat()`、`cmd(player, seq, to)`；参考同文件 `test_command_cap_per_tick_drops_excess`（`:163`）的构造）

| 测试名 | 构造 | 断言 |
|---|---|---|
| `test_drain_no_ops_are_capped` | 一个席位单 tick 提交 2048 条（`cmd_cap_per_tick` 之外的被 drain 丢弃） | `applied_log().last().no_ops.len() <= NO_OP_RECORD_CAP`；`no_ops_truncated()` 增量 = 总丢弃 − 记录数 |
| `test_no_op_cap_shared_by_submit_and_drain` | 同时制造 submit 期丢弃（重复 seq）与 drain 期丢弃 | 两类合计 ≤ 上限，且 drain 类在前（与 step() 的归档顺序注释一致） |

**B 回归**：`test_command_cap_per_tick_drops_excess` 若断言了 no_ops 的精确条数且超过上限，按新上限更新。

### P1 批次验收（全部 Task 完成后）

| 层 | 命令 / 动作 | 通过标准 |
|---|---|---|
| A | `cargo test --workspace 2>&1 \| Select-String -Pattern '^test result\|FAILED\|panicked\|error\['` | 无 FAILED / panicked / error；记录 passed 总数（应 ≥ 改动前 + 本附录新增数量） |
| A | `cargo clippy --workspace --all-targets 2>&1 \| Select-String 'warning:'` | 无新增告警（与改动前数量比较） |
| A | `cargo build --release --workspace` | 成功 |
| A | `tcp_host --fast` 同 seed 两次 | 最终哈希一致 |
| B | `python scripts/run_multi_matches.py --seeds 1 2 3 4 5 6 7 8 --jobs 4 --speed 20`（需 P3 L1–L3） | 8 局全部正常终局；无负资金、无"pending 永久残留"、无"矿车 > 300 tick 原地不动" |
| B | 5 席 FFA 100× 一局（HANDOFF §12 的命令） | 正常终局，p95 step 不劣于 §12 记录值（0.26 ms）的 2 倍 |
| C | 真人试玩（交给用户）：框选含矿车的部队右键敌人 | 矿车继续采矿；坦克/步兵出击 |
| C | 真人试玩：造好的电厂不放，再点电厂 / 取消 | 置灰 / 全额退款 |

## P1 完成检查

- [ ] E1–E11 全部完成，`cargo test --workspace` 全绿。
- [ ] engine 0.31.0、DOMAIN v15，`Cargo.lock` 已更新，`bots/official` 与宿主握手通过（`cargo build --release --workspace`）。
- [ ] `python scripts/run_multi_matches.py --seeds 1 2 3 4 --jobs 4 --speed 20`（需 P3 L1–L3 已完成）全部正常终局。
- [ ] `docs/AGENT_HANDOFF.md` 新增一节"2026-12-16 审查修复 V1"，写明版本号与行为变化：矿车忽略 Attack、待放置占槽可退款、多兵营队列保留、部署清移动态、多席寻路轮转。
