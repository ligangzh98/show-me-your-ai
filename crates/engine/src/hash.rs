//! 确定性状态哈希：权威状态规范化序列化 → blake3。
//!
//! # 语义契约（编码变更 = 回放/校验破坏性变更）
//!
//! - 覆盖 [`WorldState`] 的**全部**权威字段：tick、RNG 状态、玩家、**生产队列**
//!   （[`WorldState::queues`] 按「席位 × 类别」键控，键与 [`QueueEntry`]
//!   item/进度/总量及 FIFO 序都入哈希）、实体（含移动积分器余数、**移动目标**
//!   [`Entity::move_target`]、**攻击目标/攻击冷却** [`Entity::attack_target`] /
//!   [`Entity::attack_cooldown`]、**部署状态**
//!   [`DeployState`]、**矿车态** [`MinerState`]（含目标矿格/目标精炼厂/自愈计数））、地图（`w`/`h` 可走层尺寸、`cells` 的
//!   blake3 摘要、含**矿脉储量** [`MapState::ore_amounts`]）、**完成未放置建筑**
//!   [`WorldState::pending_placement`]（完成序即写入序）与**实体 id 分配水位**
//!   [`WorldState::next_entity_id`]），以及引擎级 [`hash_state_with_verdict`] 的败因集合。
//!   **不含日志游标**——`hash_state` 只接受 `&WorldState`，而 [`WorldState`]
//!   结构上没有该字段。
//! - 规范化编码（手写定长大端）：**同状态必同字节、跨运行/跨平台必同字节**。
//!   键序稳定：玩家与实体按 `BTreeMap` 自然键序（`PlayerId`/`EntityId` 升序）写出。
//! - 编码细则：定长整数一律**大端两补码**（`u64`/`i64` 8 字节、`u32`/`i32` 4 字节、
//!   `u8` 1 字节；[`Fixed`] 写其底层 `i64`）；变长数据（`map.cells`）与集合写 `u64`
//!   个数前缀；`Option`/枚举写 1 字节标签；字段序为结构体声明序。
//! - 哈希 = blake3(域分隔前缀 [`DOMAIN`] ‖ 编码字节)，返回 32 字节。
//!   改编码结构必须同步改 [`DOMAIN`] 或升版本。
//! - **纪律（写死）**：日志格式（[`crate::log`]）或哈希域（本文件编码）变更
//!   必须**同步升 [`crate::log::LOG_FORMAT`] 与 crate 版本**——格式/哈希契约的
//!   显式门禁，不依赖 `engine_version` 的隐式纪律。
//! - **移动缓存契约（E8 / 审查 D1）**：状态哈希保证「从 tick 0 按日志回放」一致；
//!   `MoveCache` 是派生加速结构，不保证「从中途快照恢复」一致。将来做快照/续局，
//!   必须把 `MoveCache` 一并序列化或在恢复时禁用缓存重放。
//! - **败因集合（E8 / 审查 D1）**：`Engine::state_hash` 额外经
//!   [`hash_state_with_verdict`] 把 `resigned` / `disconnected` / `eliminated`
//!   写入哈希（它们决定未来演进）；只关心世界的调用方仍可用 [`hash_state`]。

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use protocol::{EntityId, Fixed, GridPos, PlayerId};

use crate::ruleset::ItemCategory;
use crate::state::{
    DeployState, Entity, MapState, MinerPhase, MinerState, MoveIntegrator, OrderSummary, PlayerState,
    QueueEntry, WorldState,
};
use crate::verdict::{PlayerResult, Reason, Verdict};

/// 域分隔前缀：标识编码结构与版本（`DeployState` 增 `from_item` 载荷 → v2；
/// 增 `Entity.miner` 矿车态与 `MapState.ore_amounts` 矿脉储量 → v3；
/// 增 `PlayerState.queue` 生产队列、`WorldState.pending_placement`/`next_entity_id`
/// → v4；生产队列改「席位 × 类别」键控（`PlayerState.queue` 移为
/// `WorldState.queues`，键含 `ItemCategory`）→ v5；`CommandKind` 布局变更
///（单位类指令增实体寻址选择集 `units`、部署链增 `unit`、`Mine.target` 改矿区格
/// [`GridPos`]）→ v6（`Entity.order` 入编码，布局变更必须升域前缀）；
/// 增 `Entity.move_target` 移动目标与 `MapState.w`/`h` 可走层尺寸（Task 14
/// 移动/寻路字段布局变更）→ v7；增 `Entity.attack_target` 攻击目标与
/// `Entity.attack_cooldown` 攻击冷却（Task 15 战斗字段布局变更）→ v8；
/// 矿车真实行程：`MinerPhase` 阶段载荷改为无 `ticks_left`、`MinerState` 增
/// `target_refinery`（矿车字段布局变更）→ v9。
/// v15：Entity.order 改 OrderSummary（E1）、MinerState.stuck_ticks（E3）、
/// DeployState.orig（E6）、败因集合入世界（E8）、map.cells 改摘要（E10）。
pub const DOMAIN: &[u8] = b"ra2-world-state-v16";

/// 败因集合视图（E8 / 审查 D1）：`Engine` 持有的决定未来演进的败因状态。
/// 世界级 [`hash_state`] 只哈希 `WorldState`；引擎级 [`hash_state_with_verdict`]
/// 额外把本视图纳入哈希。
pub struct VerdictView<'a> {
    pub resigned: &'a BTreeSet<PlayerId>,
    pub disconnected: &'a BTreeSet<PlayerId>,
    pub eliminated: &'a BTreeMap<PlayerId, (u64, PlayerResult)>,
}

/// 权威状态哈希（blake3，32 字节；只覆盖 [`WorldState`]，不含败因集合）。
pub fn hash_state(state: &WorldState) -> [u8; 32] {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(DOMAIN);
    put_world(&mut out, state);
    *blake3::hash(&out).as_bytes()
}

/// 引擎权威状态哈希：`WorldState` + 败因集合（E8：败因决定未来演进，必须入哈希）。
/// 编码顺序：先 `put_world`，再三个集合（`put_u64(len)` + 升序元素；
/// `eliminated` 值编码 `(tick: u64, verdict: u8, reason: u8)`）。
pub fn hash_state_with_verdict(state: &WorldState, verdict: &VerdictView<'_>) -> [u8; 32] {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(DOMAIN);
    put_world(&mut out, state);
    put_player_set(&mut out, verdict.resigned);
    put_player_set(&mut out, verdict.disconnected);
    put_u64(&mut out, verdict.eliminated.len() as u64);
    for (&seat, &(tick, result)) in verdict.eliminated {
        put_u8(&mut out, seat);
        put_u64(&mut out, tick);
        put_u8(
            &mut out,
            match result.verdict {
                Verdict::Win => 0,
                Verdict::Lose => 1,
                Verdict::Draw => 2,
            },
        );
        put_u8(
            &mut out,
            match result.reason {
                Reason::Rout => 0,
                Reason::Timeout => 1,
                Reason::Resign => 2,
                Reason::Disconnect => 3,
            },
        );
    }
    *blake3::hash(&out).as_bytes()
}

fn put_player_set(out: &mut Vec<u8>, set: &BTreeSet<PlayerId>) {
    put_u64(out, set.len() as u64);
    for &seat in set {
        put_u8(out, seat);
    }
}

// ---- 规范化编码：定长大端 + 个数前缀；全部确定性，无哈希表迭代 ----

fn put_u8(out: &mut Vec<u8>, v: u8) {
    out.push(v);
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_i64(out: &mut Vec<u8>, v: i64) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_fixed(out: &mut Vec<u8>, v: Fixed) {
    put_i64(out, v.0);
}

fn put_grid_pos(out: &mut Vec<u8>, g: &GridPos) {
    put_i32(out, g.x);
    put_i32(out, g.y);
}

/// E1：`Entity.order` 改存 `OrderSummary`（只记做什么，不记同批选择集）。
fn put_opt_order(out: &mut Vec<u8>, o: &Option<OrderSummary>) {
    match o {
        None => put_u8(out, 0),
        Some(OrderSummary::Move { to }) => {
            put_u8(out, 1);
            put_grid_pos(out, to);
        }
        Some(OrderSummary::Attack { target }) => {
            put_u8(out, 2);
            put_u64(out, *target);
        }
        Some(OrderSummary::Stop) => put_u8(out, 3),
        Some(OrderSummary::Mine { target }) => {
            put_u8(out, 4);
            put_opt_grid_pos(out, target);
        }
    }
}

fn put_opt_grid_pos(out: &mut Vec<u8>, g: &Option<GridPos>) {
    match g {
        None => put_u8(out, 0),
        Some(p) => {
            put_u8(out, 1);
            put_grid_pos(out, p);
        }
    }
}

fn put_opt_entity_id(out: &mut Vec<u8>, t: &Option<EntityId>) {
    match t {
        None => put_u8(out, 0),
        Some(id) => {
            put_u8(out, 1);
            put_u64(out, *id);
        }
    }
}

fn put_deploy_state(out: &mut Vec<u8>, d: &Option<DeployState>) {
    match d {
        None => put_u8(out, 0),
        Some(DeployState::McvMobile) => put_u8(out, 1),
        Some(DeployState::BuildingUnderConstruction { progress, from_item, orig }) => {
            put_u8(out, 2);
            put_u32(out, *progress);
            put_u32(out, *from_item);
            // E6：部署前原坐标（取消还原用）
            put_grid_pos(out, orig);
        }
        Some(DeployState::BuildingComplete { from_item }) => {
            put_u8(out, 3);
            put_u32(out, *from_item);
        }
    }
}

fn put_miner(out: &mut Vec<u8>, m: &Option<MinerState>) {
    match m {
        None => put_u8(out, 0),
        Some(s) => {
            put_u8(out, 1);
            put_u8(out, u8::from(s.override_active));
            put_u32(out, s.load);
            match s.target_ore {
                None => put_u8(out, 0),
                Some((x, y)) => {
                    put_u8(out, 1);
                    put_i32(out, x);
                    put_i32(out, y);
                }
            }
            put_opt_entity_id(out, &s.target_refinery);
            put_u8(
                out,
                match s.phase {
                    MinerPhase::Idle => 0,
                    MinerPhase::TravelingToOre => 1,
                    MinerPhase::Mining => 2,
                    MinerPhase::TravelingToRefinery => 3,
                },
            );
            // E3：矿车行程自愈计数（权威字段）
            put_u8(out, s.stuck_ticks);
        }
    }
}

fn put_queue_entry(out: &mut Vec<u8>, q: &QueueEntry) {
    put_u32(out, q.item);
    put_u64(out, q.progress);
    put_u64(out, q.total);
    // 渐进扣款：已支付金额也是权威状态（取消/被毁退款口径）
    put_i64(out, q.paid);
}

/// 类别编码标签（Building = 0 / Infantry = 1 / Vehicle = 2；与
/// [`crate::ruleset`] 的 `ruleset_hash` 同口径）。
fn put_item_category(out: &mut Vec<u8>, c: &ItemCategory) {
    put_u8(out, match c {
        ItemCategory::Building => 0,
        ItemCategory::Infantry => 1,
        ItemCategory::Vehicle => 2,
        ItemCategory::Defense => 3,
    });
}

/// 生产队列（键 = `(PlayerId, ItemCategory)`，BTreeMap 迭代即自然键序）；
/// VecDeque 迭代即写入序（生产 FIFO 序——顺序本身是权威状态）。
fn put_queues(out: &mut Vec<u8>, q: &BTreeMap<(PlayerId, ItemCategory), VecDeque<QueueEntry>>) {
    put_u64(out, q.len() as u64);
    for ((player, cat), entries) in q {
        put_u8(out, *player);
        put_item_category(out, cat);
        put_u64(out, entries.len() as u64);
        for e in entries {
            put_queue_entry(out, e);
        }
    }
}

fn put_player(out: &mut Vec<u8>, p: &PlayerState) {
    put_i64(out, p.funds);
}

fn put_move_int(out: &mut Vec<u8>, m: &MoveIntegrator) {
    put_u64(out, m.path_param);
    put_fixed(out, m.remainder);
}

fn put_entity(out: &mut Vec<u8>, e: &Entity) {
    put_u64(out, e.id);
    put_u8(out, e.owner);
    put_u32(out, e.kind);
    put_fixed(out, e.pos_x);
    put_fixed(out, e.pos_y);
    put_i64(out, e.hp);
    put_move_int(out, &e.move_int);
    put_opt_order(out, &e.order);
    put_opt_grid_pos(out, &e.move_target);
    put_opt_entity_id(out, &e.attack_target);
    put_u64(out, e.attack_cooldown);
    put_u8(out, u8::from(e.auto_attack));
    put_u8(out, u8::from(e.repairing));
    put_deploy_state(out, &e.deploy);
    put_miner(out, &e.miner);
}

/// 主生产建筑（键 = 席位 × 类别，BTreeMap 自然序）。
fn put_primary(
    out: &mut Vec<u8>,
    p: &BTreeMap<(protocol::PlayerId, ItemCategory), protocol::EntityId>,
) {
    put_u64(out, p.len() as u64);
    for ((player, cat), id) in p {
        put_u8(out, *player);
        put_item_category(out, cat);
        put_u64(out, *id);
    }
}

fn put_map(out: &mut Vec<u8>, m: &MapState) {
    put_u32(out, m.w);
    put_u32(out, m.h);
    put_u64(out, m.cells.len() as u64);
    // E10：静态可走层只写摘要（构造时算好），不再每 tick 写 16KB cells。
    out.extend_from_slice(&m.cells_digest);
    // BTreeMap 迭代即自然键序（(x, y) 字典序）
    put_u64(out, m.ore_amounts.len() as u64);
    for (&(x, y), &amount) in &m.ore_amounts {
        put_i32(out, x);
        put_i32(out, y);
        put_u32(out, amount);
    }
}

fn put_world(out: &mut Vec<u8>, w: &WorldState) {
    put_u64(out, w.tick);
    put_u64(out, w.rng.0);
    // BTreeMap 迭代即自然键序（PlayerId 升序）
    put_u64(out, w.players.len() as u64);
    for (id, p) in &w.players {
        put_u8(out, *id);
        put_player(out, p);
    }
    // 生产队列：键 = (PlayerId, ItemCategory) 自然键序（席位 × 类别）
    put_queues(out, &w.queues);
    // BTreeMap 迭代即 EntityId 升序
    put_u64(out, w.entities.len() as u64);
    for (id, e) in &w.entities {
        put_u64(out, *id);
        put_entity(out, e);
    }
    put_map(out, &w.map);
    put_primary(out, &w.primary_producer);
    // Vec 迭代即写入序（完成序——顺序本身是权威状态）
    put_u64(out, w.pending_placement.len() as u64);
    for &(player, item) in &w.pending_placement {
        put_u8(out, player);
        put_u32(out, item);
    }
    put_u64(out, w.next_entity_id);
}
