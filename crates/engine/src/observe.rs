//! 观察过滤与经济摘要（Task 18，公平性关键）：按 slot 过滤的观察管线。
//!
//! # 语义契约（公平性红线，规则变更 = 确定性破坏性变更）
//!
//! - **设计反目标落地「禁止仅官方全图」**：官方 Bot 与第三方 Bot 走**同一过滤
//!   API**（[`visible`] 单一入口 + [`build_observation`]）——不存在任何「官方
//!   全图、第三方过滤」的旁路。
//! - **视野过滤 API 第一天就真存在**：第一版雾战极简（[`VisionState::all_visible`]
//!   全图可见），但参赛 Bot 必须走同一过滤函数；**加真雾战只换
//!   [`VisionState`] 结构与 [`visible`] 实现，不重写 Bot**（设计明文）。
//!   过滤入口单一：[`visible`] 是唯一出口，全图实现只是它的一种实现。
//! - **参赛席位观察**（[`Role::Player`]）：只含**可见实体**（经 [`visible`]）
//!   + **己方**经济摘要（资金/电力）；**永不包含敌方资金/电力/产量**（设计
//!   明文）。
//! - **Spectator**（[`Role::Spectator`]）：上帝全图 + 全部经济——**角色权限，
//!   不是过滤开关的副作用**（与参赛观察分支分离：旁观走上帝分支，绝不因
//!   「关掉过滤」而得）。`Observation::economy` 无己方概念（填零），全场
//!   经济在 `Observation::spectator_economy`（每席位一份、`PlayerId` 升序）。
//! - **字段级信息分级**：敌方实体的**战况字段**（id/归属/条目/位置/血量）可见
//!   （[`EntityView`]：可被打的都看得见）；**经济字段**（资金/电力/产量）只填
//!   己方、绝不外泄。
//! - **协议绝不输出小地图/空间聚合数据**（设计明文）：[`Observation`] 只有
//!   实体列表 + 经济摘要 + **己方生产面**（Task 22 补全：生产队列 / 完成未放置），
//!   无 occupancy/minimap/grid 之类聚合面——Bot 想聚合只能自己算
//!   （`tests/integration/endgame_cases.rs` 键集断言钉死）。
//! - **生产面只填己方**（Task 22 协议补全）：[`Observation::production`] 与
//!   [`Observation::pending_placement`] 只含 `viewer` 自己的队列/待放置；
//!   敌方生产队列永不外泄。旁观无「己方」概念 → 两字段恒空（上帝战况走
//!   `entities`、全场经济走 `spectator_economy`）。
//! - **终局帧**：对局终局后 [`Engine::observation`] 在帧上挂
//!   [`Observation::end_state`]（[`crate::verdict::EndState`] 的线格式视图），
//!   宿主随最后一条观察下发；未终局恒 `None`（不序列化该键）。
//! - **[`VisionState`] 不落 [`WorldState`]**（Standing 哈希红线）：按 tick 派生
//!   （[`Engine::observation`] 每次构造），非权威状态、不入状态哈希；
//!   权威状态禁浮点——观察字段全整数。
//! - **经济摘要口径**：电力供需与 [`crate::economy::power`] 同源
//!   （[`crate::economy::power::power_by_player`] 同一核心，建造中实体两侧不计），
//!   **按当前世界派生**（与 `step()` ⓪ 相位缓存可能差一个 tick 的口径：观察是
//!   信息快照、非权威状态，确定性不受影响）；资金取
//!   [`crate::state::PlayerState::funds`]。产量（生产队列进度）在
//!   [`Observation::production`]（仅己方）。

use std::collections::BTreeSet;

use protocol::{
    ConstructionView, EconomySummary, EndStateView, EntityView, Observation, OreCellView, OutcomeView,
    PlayerId, PlayerResultView, ProductionCategory, QueueItemView, ReasonView, Role, VerdictView,
};

use crate::engine::Engine;
use crate::economy::power::power_by_player;
use crate::ruleset::{ItemCategory, Ruleset};
use crate::state::{Entity, WorldState};

/// PF5：观察帧矿量全量下发间隔（tick）。每 20 tick 全量一次，其余帧 `ore` 为空。
pub const ORE_FULL_INTERVAL: u64 = 20;

/// 雾战视野状态（第一版 = 全图可见）。
///
/// **按 tick 派生、不落 [`WorldState`]、不入状态哈希**（Standing 哈希红线）。
/// 真雾战只换本结构与 [`visible`] 实现（Bot 侧 API 不变、不重写）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VisionState {
    /// 第一版无字段：全图可见。
    _reserved: (),
}

impl VisionState {
    /// 第一版视野：全图可见（[`visible`] 的「全图」实现所用）。
    pub fn all_visible() -> VisionState {
        VisionState::default()
    }
}

/// 视野过滤**单一入口**：返回 `viewer` 在 `vision` 下**可见**的实体
/// （`EntityId` 升序 = [`WorldState::entities`] 自然键序，确定性）。
///
/// 第一版实现 = **全图可见**（[`VisionState::all_visible`]）——这是本入口的
/// **一种实现**；真雾战只换本函数实现（配合 [`VisionState`] 携带视野数据），
/// 参赛 Bot（官方与第三方同构）永远只经本函数取实体。
///
/// `viewer` 在全图实现下暂不参与判定，签名保留语义位（真雾战按 viewer 的
/// 视野集过滤）。
pub fn visible<'a>(
    world: &'a WorldState,
    _viewer: PlayerId,
    _vision: &VisionState,
) -> Vec<&'a Entity> {
    world.entities.values().collect()
}

/// 按 slot 构建观察帧（参赛过滤 / 旁观上帝视角，见模块语义契约）。
///
/// - [`Role::Player`]：`entities` = [`visible`] 输出（可见实体战况字段），
///   `economy` = **己方**经济摘要，`spectator_economy` = `None`。
/// - [`Role::Spectator`]：`entities` = 全图实体（角色权限，上帝分支），
///   `economy` = 零（无己方概念），`spectator_economy` = 全场经济
///   （每席位一份、`PlayerId` 升序）。
///
/// `rules` 供条目数值（电力等，经 [`power_by_player`]）；`vision` 第一版传
/// [`VisionState::all_visible`]。纯读世界、不改状态；全整数（禁浮点）。
pub fn build_observation(
    world: &WorldState,
    rules: &Ruleset,
    viewer: PlayerId,
    role: Role,
    vision: &VisionState,
) -> Observation {
    build_observation_with_teams(
        world,
        rules,
        viewer,
        role,
        vision,
        &crate::teams::TeamAssignment::ffa(world.players.len()),
        &std::collections::BTreeMap::new(),
    )
}

/// 队伍/出局感知的观察构建（引擎真实路径）：填 `allies` / `alive_players` /
/// `eliminated`。空 `/` 空地图照常构建（FFA、全员存活）。
pub fn build_observation_with_teams(
    world: &WorldState,
    rules: &Ruleset,
    viewer: PlayerId,
    role: Role,
    vision: &VisionState,
    teams: &crate::teams::TeamAssignment,
    eliminated: &std::collections::BTreeMap<PlayerId, (u64, crate::verdict::PlayerResult)>,
) -> Observation {
    build_observation_inner(world, rules, viewer, role, vision, teams, eliminated, false)
}

/// 内层观察构造（`force_full_ore` = 新连接首帧强制带全量矿量）。
fn build_observation_inner(
    world: &WorldState,
    rules: &Ruleset,
    viewer: PlayerId,
    role: Role,
    vision: &VisionState,
    teams: &crate::teams::TeamAssignment,
    eliminated: &std::collections::BTreeMap<PlayerId, (u64, crate::verdict::PlayerResult)>,
    force_full_ore: bool,
) -> Observation {
    // PF5：矿量每 20 tick 全量一次，其余帧空列表 + ore_tick 指向最近全量 tick。
    let (ore, ore_tick) = if force_full_ore || world.tick % ORE_FULL_INTERVAL == 0 {
        (ore_view(world), world.tick)
    } else {
        (Vec::new(), world.tick - world.tick % ORE_FULL_INTERVAL)
    };
    // 电力供需按当前世界派生（与 economy::power 同口径核心；观察是非权威快照）。
    let power = power_by_player(world, rules);
    let economy_of = |player: PlayerId| {
        let p = power.get(&player).copied().unwrap_or_default();
        EconomySummary {
            funds: world.players.get(&player).map(|s| s.funds).unwrap_or(0),
            power_supply: p.supply,
            power_demand: p.demand,
        }
    };
    // 「主生产建筑」标记（己方 = 自己指定的；旁观 = 全部席位的）。
    let primaries: BTreeSet<protocol::EntityId> = world
        .primary_producer
        .iter()
        .filter(|((p, _), _)| role == Role::Spectator || *p == viewer)
        .map(|(_, id)| *id)
        .collect();
    match role {
        Role::Player => Observation {
            tick: world.tick,
            you: viewer,
            entities: visible(world, viewer, vision)
                .into_iter()
                .map(|e| entity_view(e, world, rules, primaries.contains(&e.id)))
                .collect(),
            economy: economy_of(viewer),
            production: own_production(world, viewer),
            pending_placement: own_pending_placement(world, viewer),
            ore: ore.clone(),
            ore_tick,
            spectator_economy: None,
            end_state: None,
            delta: None,
            allies: teams.allies_of(viewer),
            alive_players: alive_players(world, eliminated),
            eliminated: eliminated_view(eliminated),
        },
        // 上帝分支 = **角色权限**（不是过滤开关的副作用）：旁观不经参赛过滤
        // 入口、直接全量可见——加真雾战后旁观仍是全图（参赛 Bot 仍走 visible）。
        // 旁观无「己方」概念：生产面恒空（不是把敌方生产面漏给他）。
        Role::Spectator => Observation {
            tick: world.tick,
            you: viewer,
            entities: world
                .entities
                .values()
                .map(|e| entity_view(e, world, rules, primaries.contains(&e.id)))
                .collect(),
            economy: EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
            production: Vec::new(),
            pending_placement: Vec::new(),
            ore: ore.clone(),
            ore_tick,
            spectator_economy: Some(
                world.players.keys().map(|&p| (p, economy_of(p))).collect(),
            ),
            end_state: None,
            delta: None,
            allies: Vec::new(),
            alive_players: alive_players(world, eliminated),
            eliminated: eliminated_view(eliminated),
        },
    }
}

/// 己方生产队列视图（按「席位 × 类别」键序 = 类别升序、类别内 FIFO 序）。
/// 只输出 `viewer` 自己的条目——敌方生产队列永不外泄。
fn own_production(world: &WorldState, viewer: PlayerId) -> Vec<QueueItemView> {
    let mut out = Vec::new();
    for (&(player, category), queue) in &world.queues {
        if player != viewer {
            continue;
        }
        let category = wire_category(category);
        for entry in queue {
            out.push(QueueItemView {
                item: entry.item,
                category,
                progress: entry.progress,
                total: entry.total,
            });
        }
    }
    out
}

/// 己方完成未放置建筑（完成序）；只输出 `viewer` 自己的条目。
fn own_pending_placement(world: &WorldState, viewer: PlayerId) -> Vec<protocol::ItemId> {
    world
        .pending_placement
        .iter()
        .filter(|(player, _)| *player == viewer)
        .map(|&(_, item)| item)
        .collect()
}

/// 引擎类别 → 协议类别（同口径；新增类别两边同步扩展）。
fn wire_category(category: ItemCategory) -> ProductionCategory {
    match category {
        ItemCategory::Building => ProductionCategory::Building,
        ItemCategory::Infantry => ProductionCategory::Infantry,
        ItemCategory::Vehicle => ProductionCategory::Vehicle,
        ItemCategory::Defense => ProductionCategory::Defense,
    }
}

/// 终局裁决 → 线格式视图（[`Observation::end_state`] 的终局帧）。
fn end_state_view(end: &crate::verdict::EndState) -> EndStateView {
    use crate::verdict::{Outcome, PlayerResult, Reason, Verdict};

    let outcome = match end.outcome {
        Outcome::Winner(slot) => OutcomeView::Winner(slot),
        Outcome::Draw => OutcomeView::Draw,
    };
    let detail = end
        .detail
        .iter()
        .map(|(&player, r)| {
            let PlayerResult { verdict, reason } = *r;
            let verdict = match verdict {
                Verdict::Win => VerdictView::Win,
                Verdict::Lose => VerdictView::Lose,
                Verdict::Draw => VerdictView::Draw,
            };
            let reason = match reason {
                Reason::Rout => ReasonView::Rout,
                Reason::Timeout => ReasonView::Timeout,
                Reason::Resign => ReasonView::Resign,
                Reason::Disconnect => ReasonView::Disconnect,
            };
            (player, PlayerResultView { verdict, reason })
        })
        .collect();
    EndStateView { outcome, detail }
}

impl Engine {
    /// 按 tick 构建该席位的观察帧（Task 18 过滤管线；**替换 M0 占位帧**）。
    /// **宿主**每 tick（开局首帧 + `step()` 后）构建并经
    /// [`Engine::push_observation`] 推入席位
    /// [`crate::session::ObsQueue`]（宿主侧有界发送缓冲，满则丢新帧、模拟
    /// 永不阻塞），消费方出队（内存连接 `recv_obs` / 无头宿主 bot 循环 /
    /// 未来 TCP 宿主发送线程）。`viewer` = 席位号、`role` = 席位角色（参赛走
    /// 同一过滤 API，官方/第三方同构）。[`VisionState`] 按 tick 派生、不落世界状态。
    ///
    /// **信任边界**：`role` 由调用方（宿主）按挂载 [`crate::session::Session`]
    /// 的角色传入——观察分级是**角色权限**，防伪造边界在宿主会话层/进程隔离
    /// （同 `submit` 的会话校验口径），本函数不重复校验、纯读构建。
    pub fn observation(&self, viewer: PlayerId, role: Role) -> Observation {
        let mut obs = build_observation_inner(
            self.world(),
            self.rules(),
            viewer,
            role,
            &VisionState::all_visible(),
            self.teams(),
            self.eliminated(),
            false,
        );
        // 终局帧：终局后每条观察都携带 EndState（宿主在终局时仍会强制推送
        // 最后一条，保证客户端能看到合法终局而不只是连接关闭）。
        obs.end_state = self.end_state().map(end_state_view);
        obs
    }

    /// 强制全量矿量的观察帧（PF5）：用于新接入观众/旁观者的首帧（任意 tick），
    /// 保证消费方无需等待下一个 20 tick 周期即可建立矿量缓存。
    pub fn observation_full_ore(&self, viewer: PlayerId, role: Role) -> Observation {
        let mut obs = build_observation_inner(
            self.world(),
            self.rules(),
            viewer,
            role,
            &VisionState::all_visible(),
            self.teams(),
            self.eliminated(),
            true,
        );
        obs.end_state = self.end_state().map(end_state_view);
        obs
    }
}

/// 存活席位（升序）。
fn alive_players(
    world: &WorldState,
    eliminated: &std::collections::BTreeMap<PlayerId, (u64, crate::verdict::PlayerResult)>,
) -> Vec<PlayerId> {
    world.players.keys().filter(|seat| !eliminated.contains_key(seat)).copied().collect()
}

/// 已出局席位（按出局 tick、席位升序）。
fn eliminated_view(
    eliminated: &std::collections::BTreeMap<PlayerId, (u64, crate::verdict::PlayerResult)>,
) -> Vec<(PlayerId, PlayerResultView)> {
    let mut rows: Vec<(u64, PlayerId, PlayerResultView)> = eliminated
        .iter()
        .map(|(&seat, &(tick, result))| (tick, seat, result_view(result)))
        .collect();
    rows.sort_unstable_by_key(|(tick, seat, _)| (*tick, *seat));
    rows.into_iter().map(|(_, seat, view)| (seat, view)).collect()
}

fn result_view(result: crate::verdict::PlayerResult) -> PlayerResultView {
    use crate::verdict::{Reason, Verdict};
    let verdict = match result.verdict {
        Verdict::Win => protocol::VerdictView::Win,
        Verdict::Lose => protocol::VerdictView::Lose,
        Verdict::Draw => protocol::VerdictView::Draw,
    };
    let reason = match result.reason {
        Reason::Rout => protocol::ReasonView::Rout,
        Reason::Timeout => protocol::ReasonView::Timeout,
        Reason::Resign => protocol::ReasonView::Resign,
        Reason::Disconnect => protocol::ReasonView::Disconnect,
    };
    PlayerResultView { verdict, reason }
}

/// 矿脉剩余储量（稀疏：只列 > 0 的格；`BTreeMap` 键序 `(x, y)` 升序，确定性）。
fn ore_view(world: &WorldState) -> Vec<OreCellView> {
    world
        .map
        .ore_amounts
        .iter()
        .filter(|(_, a)| **a > 0)
        .map(|(&(x, y), &amount)| OreCellView {
            x: x.max(0) as u32,
            y: y.max(0) as u32,
            amount: u64::from(amount),
        })
        .collect()
}

/// 单实体观察（**战况字段**：id/归属/条目/位置/血量/在建进度；经济类字段不在此、
/// 绝不外泄）。
fn entity_view(e: &Entity, world: &WorldState, rules: &Ruleset, primary: bool) -> EntityView {
    // 在建进度（MCV → 建造厂过渡态）：`progress / build_time`，让客户端能禁产/画进度。
    let constructing = match e.deploy {
        Some(crate::state::DeployState::BuildingUnderConstruction { progress, .. }) => {
            let total = rules
                .items
                .get(&e.kind)
                .map(|d| d.build_time)
                .unwrap_or(u64::from(progress).max(1));
            Some(ConstructionView { progress: u64::from(progress), total })
        }
        _ => None,
    };
    // 炮塔朝向：有攻击目标就指向它（观察期派生，**不入状态哈希**）。
    // 引擎没有独立炮塔状态——车体朝向由客户端按位移推导，炮塔只跟目标，
    // 于是「车体赶路、炮塔索敌」不需要多存一个字段、也不影响确定性。
    let turret = e
        .attack_target
        .and_then(|tid| world.entities.get(&tid))
        .map(|t| protocol::facing8(t.pos_x.0 - e.pos_x.0, t.pos_y.0 - e.pos_y.0));
    EntityView {
        id: e.id,
        owner: e.owner,
        kind: e.kind,
        pos_x: e.pos_x.0,
        pos_y: e.pos_y.0,
        hp: e.hp,
        repairing: e.repairing,
        primary,
        constructing,
        turret,
        attack_target: e.attack_target,
        attack_cooldown: e.attack_cooldown,
    }
}
