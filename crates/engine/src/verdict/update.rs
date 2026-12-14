//! N 席逐 tick 淘汰与队伍胜负——`verdict::update` 的唯一实现。
//!
//! 规则见 spec 5.3/5.4：
//! - 评估点 = tick 末稳定状态；有败因的席位**一次性批量出局**。
//! - 出局后仍有 ≥2 队存活（对局继续）→ 销毁该席全部实体、清空其队列/待放置；
//!   出局直接终局（存活队 ≤1）→ **不销毁**（1v1 终局世界状态不变）。
//! - 存活队恰好 1 → 该队胜；0 → Draw；≥2 → 继续。
//! - 软超时只在「本 tick 无席位出局」且存活队 ≥2 时，按存活队伍总分裁决。
//!
//! 2 席世界：出局必然终局，因此不会走到「继续」分支；`evaluate` 保持旧语义。

use std::collections::{BTreeMap, BTreeSet};

use protocol::{EntityId, PlayerId};

use crate::ruleset::Ruleset;
use crate::state::WorldState;
use crate::teams::TeamAssignment;

use super::decision_table::{seat_defeat, timeout_score};
use super::{EndState, Outcome, PlayerResult, Reason, Verdict};

/// 逐 tick 评估：写入新出局席位、必要时销毁实体，返回终局（`None` = 继续）。
pub fn update(
    world: &mut WorldState,
    rules: &Ruleset,
    resigned: &BTreeSet<PlayerId>,
    disconnected: &BTreeSet<PlayerId>,
    soft_timeout_ticks: u64,
    teams: &TeamAssignment,
    eliminated: &mut BTreeMap<PlayerId, (u64, PlayerResult)>,
) -> Option<EndState> {
    // 0/1 席世界（M0/夹具）不裁决。
    if world.players.len() < 2 {
        return None;
    }

    // ① 收集本 tick 出局席位（席位升序 = BTreeMap 键序）。
    let mut batch: Vec<(PlayerId, Reason)> = Vec::new();
    for &seat in world.players.keys() {
        if eliminated.contains_key(&seat) {
            continue;
        }
        if let Some(reason) = seat_defeat(world, rules, seat, resigned, disconnected) {
            batch.push((seat, reason));
        }
    }

    if !batch.is_empty() {
        for &(seat, reason) in &batch {
            eliminated.insert(
                seat,
                // 本评估点对应刚结束的 tick（step 在评估前已 +1）。
                (world.tick.saturating_sub(1), PlayerResult { verdict: Verdict::Lose, reason }),
            );
        }
        let alive_teams = alive_teams(world, eliminated, teams);

        // 0 队存活：最后一批同 tick 全灭 → Draw。
        if alive_teams.is_empty() {
            for &(seat, _) in &batch {
                if let Some((_, r)) = eliminated.get_mut(&seat) {
                    r.verdict = Verdict::Draw;
                }
            }
            return Some(EndState {
                outcome: Outcome::Draw,
                detail: draw_detail(world, eliminated, teams, &BTreeSet::new(), Reason::Rout),
            });
        }

        // 1 队存活：胜队最小存活席位为 outcome；本批最低席位 reason 作为胜方 reason。
        if alive_teams.len() == 1 {
            let team = *alive_teams.iter().next().expect("非空");
            let winner_reason = batch.iter().min_by_key(|(seat, _)| *seat).map(|(_, r)| *r)
                .unwrap_or(Reason::Rout);
            let winner_seat = winner_seat(world, eliminated, teams, team).expect("存活队必有席位");
            return Some(EndState {
                outcome: Outcome::Winner(winner_seat),
                detail: win_detail(world, eliminated, teams, team, winner_reason),
            });
        }

        // ≥2 队存活：对局继续。只有“继续”才销毁残军（含终局 tick 不销毁的 1v1 语义）。
        for &(seat, _) in &batch {
            destroy_seat(world, rules, seat);
        }
        return None;
    }

    // ② 软超时：本 tick 没有任何席位出局，且至少 2 队存活（否则上一轮已终局）。
    if world.tick < soft_timeout_ticks {
        return None;
    }
    let alive_teams = alive_teams(world, eliminated, teams);
    if alive_teams.len() < 2 {
        return None;
    }

    // 队伍总分 = 队内存活席位 `timeout_score` 逐分量饱和求和。
    let mut scores: BTreeMap<PlayerId, (u32, i64, i64)> = BTreeMap::new();
    for &seat in world.players.keys() {
        if eliminated.contains_key(&seat) {
            continue;
        }
        let (c, army, funds) = timeout_score(world, rules, seat);
        let entry = scores.entry(teams.team_of(seat)).or_insert((0, 0, 0));
        entry.0 = entry.0.saturating_add(c);
        entry.1 = entry.1.saturating_add(army);
        entry.2 = entry.2.saturating_add(funds);
    }
    let best = scores.values().copied().max().expect("至少 2 队");
    let top: BTreeSet<PlayerId> =
        scores.iter().filter(|(_, score)| **score == best).map(|(&team, _)| team).collect();

    if top.len() == 1 {
        let team = *top.iter().next().expect("非空");
        let winner_seat = winner_seat(world, eliminated, teams, team).expect("存活队必有席位");
        Some(EndState {
            outcome: Outcome::Winner(winner_seat),
            detail: win_detail(world, eliminated, teams, team, Reason::Timeout),
        })
    } else {
        Some(EndState {
            outcome: Outcome::Draw,
            detail: draw_detail(world, eliminated, teams, &top, Reason::Timeout),
        })
    }
}

/// 出局席位销毁：按 `EntityId` 升序走既有击毁路径（`on_building_destroyed` → 移除
/// → 清理全表引用），再清空该席队列 / 待放置 / 主生产建筑。仅在“对局继续”时调用。
pub fn destroy_seat(world: &mut WorldState, rules: &Ruleset, seat: PlayerId) {
    let ids: Vec<EntityId> =
        world.entities.values().filter(|e| e.owner == seat).map(|e| e.id).collect();
    for id in ids {
        let _ = crate::combat::apply_damage(world, rules, id, i64::MAX);
    }
    world.queues.retain(|(player, _), _| *player != seat);
    world.pending_placement.retain(|(player, _)| *player != seat);
    world.primary_producer.retain(|(player, _), _| *player != seat);
}

fn alive_teams(
    world: &WorldState,
    eliminated: &BTreeMap<PlayerId, (u64, PlayerResult)>,
    teams: &TeamAssignment,
) -> BTreeSet<PlayerId> {
    world
        .players
        .keys()
        .filter(|seat| !eliminated.contains_key(seat))
        .map(|seat| teams.team_of(*seat))
        .collect()
}

fn winner_seat(
    world: &WorldState,
    eliminated: &BTreeMap<PlayerId, (u64, PlayerResult)>,
    teams: &TeamAssignment,
    team: PlayerId,
) -> Option<PlayerId> {
    world
        .players
        .keys()
        .filter(|seat| !eliminated.contains_key(seat) && teams.team_of(**seat) == team)
        .min()
        .copied()
}

fn win_detail(
    world: &WorldState,
    eliminated: &BTreeMap<PlayerId, (u64, PlayerResult)>,
    teams: &TeamAssignment,
    winner_team: PlayerId,
    winner_reason: Reason,
) -> BTreeMap<PlayerId, PlayerResult> {
    world
        .players
        .keys()
        .map(|&seat| {
            let result = if let Some((_, r)) = eliminated.get(&seat) {
                *r
            } else if teams.team_of(seat) == winner_team {
                PlayerResult { verdict: Verdict::Win, reason: winner_reason }
            } else {
                // 正常终局不应出现；超时胜时非胜队存活席位记 lose + timeout。
                PlayerResult { verdict: Verdict::Lose, reason: winner_reason }
            };
            (seat, result)
        })
        .collect()
}

fn draw_detail(
    world: &WorldState,
    eliminated: &BTreeMap<PlayerId, (u64, PlayerResult)>,
    teams: &TeamAssignment,
    draw_teams: &BTreeSet<PlayerId>,
    reason: Reason,
) -> BTreeMap<PlayerId, PlayerResult> {
    world
        .players
        .keys()
        .map(|&seat| {
            let result = if let Some((_, r)) = eliminated.get(&seat) {
                *r
            } else if draw_teams.contains(&teams.team_of(seat)) {
                PlayerResult { verdict: Verdict::Draw, reason }
            } else {
                PlayerResult { verdict: Verdict::Lose, reason }
            };
            (seat, result)
        })
        .collect()
}
