//! 生产队列与建筑被毁退款（Task 12）：经济闭环最后一块——
//! 「队列产出 → 完成未放置 → 放置即完成 / 出兵」。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **按席位单队列（第一版定案）**：每席位**一条** FIFO（[`PlayerState::queue`]，
//!   兵营/车厂/建造厂**共享**），逐 tick 只推进**队首**一条（一次只产一件）。
//! - **进度单位 = ‰资金**：[`apply_enqueue`] 一次性扣**全款**（设计「建造与生产
//!   消耗资金」），条目 `total = max(cost × 1000, 1)`；[`tick_production`] 每 tick
//!   队首 `progress += production_speed_permille`（[`crate::economy::power`]，
//!   **按席位**取当 tick 电力结算值；缺席位 = 无实体 = 无需求 = 充足档），钳
//!   `total`。低电调制**含建筑生产**（电厂自身建造同罚）；防御 `.max(1)` 保证
//!   「进度永不归零」硬约束（非零下限，[`Ruleset::low_power_floor_permille`]）。
//! - **完成语义（模型定案：普通建筑无「建造中」态）**：
//!   - **建筑**（v1 判别 = 占地 > 1×1；数据形态约定：单位恒 1×1、建筑 ≥ 2×2，
//!     规则表加类别字段后换真判别——规则破坏性变更）→
//!     [`WorldState::pending_placement`] 追加 `(席位, 条目)`（完成未放置；
//!     **不是建造手段**、不否决 rout——Task 16 判定口径）→ [`apply_place`]
//!     **放置即完成**（满血、普通建筑 `deploy: None`）。放置生效的建筑自
//!     **下一次结算**计入电力（结算不追补，Task 11「下 tick 生效」确定性口径；
//!     接线纪律：`Place` 生效点放在该 tick 电力结算之后）。
//!   - **单位** → 创建 [`Entity`]：出兵点 = 席位**最小 `EntityId` 实体**锚点格
//!     （v1 占位集结点，无实体 → (0, 0)；真实出兵点/集结点随移动/寻路接线）；
//!     `miner`/`deploy` 初值走 [`initial_miner_state`]/[`initial_deploy_state`]
//!     建不变量（`Some ⟺` 条目能力有值）。
//! - **建筑被毁退款（设计默认规约）**：[`on_building_destroyed`] 取消该席位队列
//!   （全部条目）并**按剩余进度比例退款** `refund = cost × (total − progress) / total`
//!   （trunc，i128 中间值防溢出、饱和收口——协议溢出纪律）。**必须在实体移除前
//!   调用**（需按 `id` 解析归属席位）；实体已不在 → 防御性无操作。v1 只对建筑
//!   （占地 > 1×1）生效，单位被毁**不**取消队列。
//! - **第一版禁产建造手段类**（设计：数据校验禁生产项产出第二基地车/第二建造厂）：
//!   [`apply_enqueue`] 拒绝 [`crate::ruleset::BuildMethod`] 类条目
//!   （[`CmdError::NotProducible`]）。校验失败一律整体拒绝、绝不动世界。
//! - **确定性**：席位按 `PlayerId` 升序推进；无随机、无浮点、不读 RNG
//!   （RNG 由 `Engine::step` 独占推进）。队列（item/进度/总量与 FIFO 序）、
//!   `pending_placement`（完成序）、`next_entity_id`（id 分配水位）均为权威状态、
//!   入状态哈希（[`crate::hash`]）。

use std::collections::BTreeMap;

use protocol::{EntityId, Fixed, GridPos, ItemId, PlayerId, COORD_SCALE};

use crate::deploy::{initial_deploy_state, CmdError};
use crate::economy::mining::initial_miner_state;
use crate::economy::power::{production_speed_permille, PowerState};
use crate::map::{can_place, MapData};
use crate::ruleset::{ItemDef, Ruleset};
use crate::state::{MoveIntegrator, QueueEntry, WorldState};

/// 生产总量换算：进度单位 = ‰资金（`total = max(cost × 1000, 1)`）。
/// 全速（1000‰/tick）1 tick 推进 1 资金当量、`cost` tick 完成；下限 250‰ → 4 倍时长。
fn entry_total(cost: i64) -> u64 {
    u64::try_from(cost).unwrap_or(u64::MAX).saturating_mul(1000).max(1)
}

/// v1 建筑/单位判别：占地 > 1×1 = 建筑（数据形态约定：单位恒 1×1、建筑 ≥ 2×2；
/// 规则表加类别字段后换真判别——规则破坏性变更）。
fn is_structure(def: &ItemDef) -> bool {
    def.footprint.0 > 1 || def.footprint.1 > 1
}

/// 实体 id 分配（[`WorldState::next_entity_id`] 水位只前进，防 id 复用 ABA）：
/// 取水位与「现存最大 id + 1」的较大者（防御手造世界水位落后），再前移水位。
fn alloc_entity_id(world: &mut WorldState) -> EntityId {
    let max_existing = world.entities.keys().next_back().copied().unwrap_or(0);
    let id = world.next_entity_id.max(max_existing.saturating_add(1));
    world.next_entity_id = id.saturating_add(1);
    id
}

/// 出兵点（v1 占位集结点）：席位**最小 `EntityId` 实体**的锚点格；无实体 → (0, 0)。
fn spawn_anchor(world: &WorldState, player: PlayerId) -> (i64, i64) {
    world
        .entities
        .values()
        .find(|e| e.owner == player)
        .map(|e| (e.pos_x.0.div_euclid(COORD_SCALE), e.pos_y.0.div_euclid(COORD_SCALE)))
        .unwrap_or((0, 0))
}

/// 创建实体（出兵/放置共用；`deploy`/`miner` 初值建不变量）。
fn create_entity(
    world: &mut WorldState,
    owner: PlayerId,
    item: ItemId,
    def: &ItemDef,
    gx: i64,
    gy: i64,
) -> EntityId {
    let id = alloc_entity_id(world);
    world.entities.insert(
        id,
        crate::state::Entity {
            id,
            owner,
            kind: item,
            pos_x: Fixed(gx * COORD_SCALE),
            pos_y: Fixed(gy * COORD_SCALE),
            // 放置即完成 / 满血出厂（普通建筑无「建造中」态；单位出厂满血）。
            hp: def.hp,
            move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
            order: None,
            deploy: initial_deploy_state(item, def),
            miner: initial_miner_state(def),
        },
    );
    id
}

/// 入队生产（`Build`/`Train` 指令的应用入口；第一版共享席位单队列）。
///
/// 校验顺序写死（失败整体拒绝、绝不动世界）：席位存在 → 条目存在 →
/// **非建造手段类**（[`CmdError::NotProducible`]，第一版禁产第二基地）→
/// 资金足够（[`CmdError::InsufficientFunds`]）→ 一次性扣全款、追加队尾。
/// 条目 `total = max(cost × 1000, 1)`（‰资金进度单位，见模块契约）。
pub fn apply_enqueue(
    world: &mut WorldState,
    rules: &Ruleset,
    player: PlayerId,
    item: ItemId,
) -> Result<(), CmdError> {
    let def = rules.items.get(&item).ok_or(CmdError::UnknownItem { item })?;
    if def.build_method().is_some() {
        return Err(CmdError::NotProducible { item });
    }
    let cost = def.cost;
    let p = world.players.get_mut(&player).ok_or(CmdError::NoSuchPlayer { player })?;
    if p.funds < cost {
        return Err(CmdError::InsufficientFunds { player });
    }
    p.funds -= cost;
    p.queue.push_back(QueueEntry { item, progress: 0, total: entry_total(cost) });
    Ok(())
}

/// 生产队列步进（`Engine::step` ③ 模拟步进阶段，取 ② 电力结算值调制）。
///
/// 席位按 `PlayerId` 升序推进；每席位每 tick 只推进**队首**一条，
/// `progress += production_speed_permille`（钳 `total`）；达标即出队完成：
/// 建筑 → [`WorldState::pending_placement`] 追加；单位 → 创建 [`Entity`]
/// （出兵点 = 席位最小 `EntityId` 实体锚点格）。条目缺失规则表属不变量违例，
/// 防御性丢弃不 panic（确定性不破坏）。
pub fn tick_production(
    world: &mut WorldState,
    rules: &Ruleset,
    power: &BTreeMap<PlayerId, PowerState>,
) {
    let players: Vec<PlayerId> = world.players.keys().copied().collect();
    for player in players {
        // 缺席位 = 无实体 = 无需求 = 充足档（power.rs 契约）。
        let speed = production_speed_permille(&power.get(&player).copied().unwrap_or_default(), rules)
            // 「进度永不归零」硬约束的防御收口（正常口径由非零下限保证）。
            .max(1) as u64;
        let done = {
            let Some(p) = world.players.get_mut(&player) else { continue };
            let Some(entry) = p.queue.front_mut() else { continue };
            entry.progress = entry.progress.saturating_add(speed).min(entry.total);
            entry.progress >= entry.total
        };
        if !done {
            continue;
        }
        let entry = world
            .players
            .get_mut(&player)
            .and_then(|p| p.queue.pop_front())
            .expect("队首已证存在");
        complete_entry(world, rules, player, &entry);
    }
}

/// 完成语义：建筑 → 完成未放置（`pending_placement`）；单位 → 创建实体出兵。
fn complete_entry(world: &mut WorldState, rules: &Ruleset, player: PlayerId, entry: &QueueEntry) {
    // 条目缺失规则表属不变量违例：防御性丢弃（不生成、不退款、不 panic）。
    let Some(def) = rules.items.get(&entry.item) else { return };
    if is_structure(def) {
        // 完成未放置：不是建造手段（无 DeployState 语义、不入实体表）、不否决 rout。
        world.pending_placement.push((player, entry.item));
    } else {
        let (gx, gy) = spawn_anchor(world, player);
        create_entity(world, player, entry.item, def, gx, gy);
    }
}

/// 放置已完成建筑（`Place` 指令的应用入口；「队列产出 → 完成未放置 → 放置即完成」）。
///
/// 校验顺序写死（失败整体拒绝、绝不动世界）：`pending_placement` 存在
/// `(player, item)` 条目（FIFO 消除**最早**完成的一条；[`CmdError::NoPendingPlacement`]）
/// → 地形/占地合法（[`can_place`]，[`CmdError::Placement`]——**失败保留条目可重试**）
/// → 消除条目并创建**完成**实体（满血；普通建筑 `deploy: None`）。返回新实体 id。
/// 放置生效的建筑自**下一次** `settle_power` 计入电力（结算不追补）。
pub fn apply_place(
    world: &mut WorldState,
    map: &MapData,
    rules: &Ruleset,
    player: PlayerId,
    item: ItemId,
    at: GridPos,
) -> Result<EntityId, CmdError> {
    let idx = world
        .pending_placement
        .iter()
        .position(|&e| e == (player, item))
        .ok_or(CmdError::NoPendingPlacement { player, item })?;
    let def = rules.items.get(&item).ok_or(CmdError::UnknownItem { item })?;
    can_place(map, world, rules, item, at.clone()).map_err(CmdError::Placement)?;
    world.pending_placement.remove(idx);
    let (gx, gy) = (i64::from(at.x), i64::from(at.y));
    Ok(create_entity(world, player, item, def, gx, gy))
}

/// 建筑被毁处置（设计默认规约）：**队列取消 + 按剩余进度比例退款**。
///
/// `refund = cost × (total − progress) / total`（trunc，i128 中间值防溢出、
/// 饱和收口——协议溢出纪律），逐条目计算、总和入账 `PlayerState::funds`。
///
/// **必须在实体移除前调用**（按 `id` 解析归属席位与条目；击毁边在
/// [`crate::deploy::apply_damage`]，本钩子不负责移除实体）；实体已不在 →
/// 防御性无操作。v1 只对**建筑**（占地 > 1×1，[`is_structure`]）生效——
/// 单位被毁不取消队列（数据表无类别字段，同判别口径）；条目缺失规则表属
/// 不变量违例，防御性按 0 退款。
pub fn on_building_destroyed(world: &mut WorldState, id: EntityId, rules: &Ruleset) {
    let Some(e) = world.entities.get(&id) else { return };
    let player = e.owner;
    let is_building = rules.items.get(&e.kind).map(is_structure).unwrap_or(false);
    if !is_building {
        return;
    }
    let Some(p) = world.players.get_mut(&player) else { return };
    let queue = std::mem::take(&mut p.queue);
    let mut refund: i64 = 0;
    for entry in &queue {
        let cost = rules.items.get(&entry.item).map(|d| d.cost).unwrap_or(0);
        let remaining = entry.total.saturating_sub(entry.progress);
        let r = if entry.total == 0 {
            0
        } else {
            (i128::from(cost) * i128::from(remaining) / i128::from(entry.total))
                .clamp(0, i128::from(i64::MAX)) as i64
        };
        refund = refund.saturating_add(r);
    }
    p.funds = p.funds.saturating_add(refund);
}
