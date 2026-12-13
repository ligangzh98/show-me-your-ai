//! 确定性状态哈希：权威状态规范化序列化 → blake3。
//!
//! # 语义契约（编码变更 = 回放/校验破坏性变更）
//!
//! - 覆盖 [`WorldState`] 的**全部**权威字段：tick、RNG 状态、玩家、**生产队列**
//!   （[`WorldState::queues`] 按「席位 × 类别」键控，键与 [`QueueEntry`]
//!   item/进度/总量及 FIFO 序都入哈希）、实体（含移动积分器余数、**移动目标**
//!   [`Entity::move_target`]、**攻击目标/攻击冷却** [`Entity::attack_target`] /
//!   [`Entity::attack_cooldown`]、**部署状态**
//!   [`DeployState`]、**矿车态** [`MinerState`]（含目标矿格/目标精炼厂））、地图（`w`/`h` 可走层尺寸、含**矿脉储量**
//!   [`MapState::ore_amounts`]）、**完成未放置建筑** [`WorldState::pending_placement`]
//!   （完成序即写入序）与**实体 id 分配水位** [`WorldState::next_entity_id`]）。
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

use std::collections::{BTreeMap, VecDeque};

use protocol::{CommandKind, EntityId, Fixed, GridPos, PlayerId};

use crate::ruleset::ItemCategory;
use crate::state::{DeployState, Entity, MapState, MinerPhase, MinerState, MoveIntegrator, PlayerState, QueueEntry, WorldState};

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
const DOMAIN: &[u8] = b"ra2-world-state-v14";

/// 权威状态哈希（blake3，32 字节）。
pub fn hash_state(state: &WorldState) -> [u8; 32] {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(DOMAIN);
    put_world(&mut out, state);
    *blake3::hash(&out).as_bytes()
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

/// 实体寻址选择集：`u64` 个数前缀 + 逐 id（顺序本身是权威语义，原样入编码）。
fn put_entity_ids(out: &mut Vec<u8>, ids: &[EntityId]) {
    put_u64(out, ids.len() as u64);
    for &id in ids {
        put_u64(out, id);
    }
}

fn put_command(out: &mut Vec<u8>, c: &CommandKind) {
    match c {
        CommandKind::Move { units, to } => {
            put_u8(out, 0);
            put_entity_ids(out, units);
            put_grid_pos(out, to);
        }
        CommandKind::Attack { units, target } => {
            put_u8(out, 1);
            put_entity_ids(out, units);
            put_u64(out, *target);
        }
        CommandKind::Stop { units } => {
            put_u8(out, 2);
            put_entity_ids(out, units);
        }
        CommandKind::Deploy { unit } => {
            put_u8(out, 3);
            put_u64(out, *unit);
        }
        CommandKind::CancelDeploy { unit } => {
            put_u8(out, 4);
            put_u64(out, *unit);
        }
        CommandKind::Build { item } => {
            put_u8(out, 5);
            put_u32(out, *item);
        }
        CommandKind::Place { item, at } => {
            put_u8(out, 6);
            put_u32(out, *item);
            put_grid_pos(out, at);
        }
        CommandKind::Train { item } => {
            put_u8(out, 7);
            put_u32(out, *item);
        }
        CommandKind::SetRally { at } => {
            put_u8(out, 8);
            put_grid_pos(out, at);
        }
        CommandKind::Mine { units, target } => {
            put_u8(out, 9);
            put_entity_ids(out, units);
            match target {
                None => put_u8(out, 0),
                Some(g) => {
                    put_u8(out, 1);
                    put_grid_pos(out, g);
                }
            }
        }
        CommandKind::CancelProduction { category } => {
            put_u8(out, 11);
            put_u8(out, match category {
                protocol::ProductionCategory::Building => 0,
                protocol::ProductionCategory::Infantry => 1,
                protocol::ProductionCategory::Vehicle => 2,
            });
        }
        // 宿主节拍倍速（无世界效果，但仍入日志/哈希域：指令序列本身是权威输入）
        CommandKind::SetSpeed { permille } => {
            put_u8(out, 12);
            put_u64(out, *permille);
        }
        CommandKind::SetPrimaryProducer { building } => {
            put_u8(out, 15);
            put_u64(out, *building);
        }
        CommandKind::Repair { building, on } => {
            put_u8(out, 13);
            put_u64(out, *building);
            put_u8(out, u8::from(*on));
        }
        CommandKind::Sell { building } => {
            put_u8(out, 14);
            put_u64(out, *building);
        }
        CommandKind::Resign => put_u8(out, 10),
    }
}

fn put_opt_command(out: &mut Vec<u8>, c: &Option<CommandKind>) {
    match c {
        None => put_u8(out, 0),
        Some(k) => {
            put_u8(out, 1);
            put_command(out, k);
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
        Some(DeployState::BuildingUnderConstruction { progress, from_item }) => {
            put_u8(out, 2);
            put_u32(out, *progress);
            put_u32(out, *from_item);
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
    put_opt_command(out, &e.order);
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
    out.extend_from_slice(&m.cells);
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
