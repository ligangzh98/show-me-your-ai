//! N 席逐 tick 淘汰 + 队伍胜负（`verdict::update`）。

use std::collections::{BTreeMap, BTreeSet};

use engine::verdict::update;
use engine::{
    DeployState, Entity, EntityId, Fixed, MoveIntegrator, Outcome, PlayerId, PlayerResult,
    PlayerState, Reason, RngState, TeamAssignment, Verdict, WorldState, COORD_SCALE,
};
use engine::{ItemId, MapState};

const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");

fn rules() -> engine::Ruleset {
    engine::Ruleset::from_toml(FIRST_TOML).expect("first.toml 应可加载")
}

const MCV: ItemId = 1;
const CONYARD: ItemId = 2;
const INFANTRY: ItemId = 8;

fn ent(id: EntityId, owner: PlayerId, kind: ItemId, gx: i64, gy: i64, deploy: Option<DeployState>) -> Entity {
    Entity {
        id,
        owner,
        kind,
        pos_x: Fixed(gx * COORD_SCALE),
        pos_y: Fixed(gy * COORD_SCALE),
        hp: 1_000,
        move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
        order: None,
        move_target: None,
        attack_target: None,
        attack_cooldown: 0,
        auto_attack: false,
        repairing: false,
        deploy,
        miner: None,
    }
}

fn mcv(id: EntityId, owner: PlayerId, gx: i64, gy: i64) -> Entity {
    ent(id, owner, MCV, gx, gy, Some(DeployState::McvMobile))
}
fn conyard(id: EntityId, owner: PlayerId, gx: i64, gy: i64) -> Entity {
    ent(id, owner, CONYARD, gx, gy, Some(DeployState::BuildingComplete { from_item: CONYARD }))
}
fn infantry(id: EntityId, owner: PlayerId, gx: i64, gy: i64) -> Entity {
    ent(id, owner, INFANTRY, gx, gy, None)
}

/// `seats` 席世界（资金完全相同，避免意外分数差）。
fn world(tick: u64, seats: u8, entities: Vec<Entity>) -> WorldState {
    let players = (0..seats).map(|p| (p, PlayerState { funds: 1_000 })).collect();
    WorldState {
        tick,
        rng: RngState(0),
        players,
        queues: BTreeMap::new(),
        entities: entities.into_iter().map(|e| (e.id, e)).collect(),
        map: MapState { w: 32, h: 32, cells: vec![1; 32 * 32], ore_amounts: BTreeMap::new() },
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 100,
    }
}

fn run(
    w: &mut WorldState,
    teams: &TeamAssignment,
    eliminated: &mut BTreeMap<PlayerId, (u64, PlayerResult)>,
    timeout: u64,
) -> Option<engine::EndState> {
    let rules = rules();
    update(w, &rules, &BTreeSet::new(), &BTreeSet::new(), timeout, teams, eliminated)
}

#[test]
fn test_three_teams_eliminate_until_one_remains() {
    // 3 队：seat1 无建造手段 → 出局但继续；seat2 再出局 → seat0 胜。
    let mut w = world(10, 3, vec![mcv(1, 0, 2, 2), mcv(3, 2, 8, 8)]);
    let teams = TeamAssignment::ffa(3);
    let mut out = BTreeMap::new();

    assert!(run(&mut w, &teams, &mut out, u64::MAX).is_none(), "还有 2 队存活，不得终局");
    assert_eq!(out[&1].1, PlayerResult { verdict: Verdict::Lose, reason: Reason::Rout });

    // seat2 的 MCV 被击毁（测试里直接移除实体，等同 rout）。
    w.entities.remove(&3);
    let end = run(&mut w, &teams, &mut out, u64::MAX).expect("只剩 seat0 必须终局");
    assert_eq!(end.outcome, Outcome::Winner(0));
    assert_eq!(end.detail[&0].verdict, Verdict::Win);
    assert_eq!(end.detail[&1].verdict, Verdict::Lose);
    assert_eq!(end.detail[&2].verdict, Verdict::Lose);
    assert_eq!(end.detail[&0].reason, Reason::Rout);
}

#[test]
fn test_partial_team_elimination_keeps_team_alive() {
    // teams [0,1,1]：seat1 出局后队友 seat2 仍有基地 → 不终局。
    let mut w = world(10, 3, vec![mcv(1, 0, 2, 2), mcv(3, 2, 8, 8)]);
    let teams = TeamAssignment::new(vec![0, 1, 1]).expect("队伍");
    let mut out = BTreeMap::new();

    assert!(run(&mut w, &teams, &mut out, u64::MAX).is_none(), "AI 队仍有 seat2，继续");
    assert_eq!(out[&1].1.verdict, Verdict::Lose);

    // seat0 掉基地 → team0 出局，team1（seat2）胜。
    w.entities.remove(&1);
    let end = run(&mut w, &teams, &mut out, u64::MAX).expect("只剩 team1");
    assert_eq!(end.outcome, Outcome::Winner(2));
    assert_eq!(end.detail[&2].verdict, Verdict::Win);
    assert_eq!(end.detail[&0].verdict, Verdict::Lose);
    assert_eq!(end.detail[&1].verdict, Verdict::Lose);
}

#[test]
fn test_simultaneous_final_seats_draw() {
    // 最后两席同 tick 全灭 → 无胜者，本批 draw；更早出局者保持 lose。
    let mut w = world(10, 3, vec![]);
    let teams = TeamAssignment::new(vec![0, 1, 2]).expect("队伍");
    let mut out = BTreeMap::new();
    out.insert(1, (5u64, PlayerResult { verdict: Verdict::Lose, reason: Reason::Resign }));

    let end = run(&mut w, &teams, &mut out, u64::MAX).expect("全灭必须终局");
    assert_eq!(end.outcome, Outcome::Draw);
    assert_eq!(end.detail[&0].verdict, Verdict::Draw);
    assert_eq!(end.detail[&2].verdict, Verdict::Draw);
    assert_eq!(end.detail[&1].verdict, Verdict::Lose, "更早出局者保持 lose");
}

#[test]
fn test_timeout_after_earlier_elimination() {
    // seat1 先出局；tick 到上限时存活 seat0/seat2 按队伍总分裁决。
    let mut w = world(5, 3, vec![conyard(1, 0, 2, 2), mcv(3, 2, 8, 8)]);
    let teams = TeamAssignment::ffa(3);
    let mut out = BTreeMap::new();
    assert!(run(&mut w, &teams, &mut out, 100).is_none(), "未到上限");

    w.tick = 100;
    let end = run(&mut w, &teams, &mut out, 100).expect("到期必须计分终局");
    assert_eq!(end.outcome, Outcome::Winner(0), "seat0 有建造厂，分高");
    assert_eq!(end.detail[&0].reason, Reason::Timeout);
    assert_eq!(end.detail[&2].reason, Reason::Timeout);
    assert_eq!(end.detail[&2].verdict, Verdict::Lose);
    assert_eq!(end.detail[&1].reason, Reason::Rout, "已出局席位保留自己的败因");
    assert_eq!(end.detail[&1].verdict, Verdict::Lose);
}

#[test]
fn test_elimination_destroys_seat_entities_when_match_continues() {
    // seat1 出局且还有 ≥2 队 → 销毁其残军；其他席位的引用不悬空。
    let mut w = world(10, 3, vec![mcv(1, 0, 2, 2), infantry(4, 1, 3, 3), mcv(3, 2, 8, 8)]);
    w.entities.get_mut(&4).unwrap().attack_target = Some(1);
    let teams = TeamAssignment::ffa(3);
    let mut out = BTreeMap::new();
    assert!(run(&mut w, &teams, &mut out, u64::MAX).is_none(), "对局继续");
    assert!(w.entities.values().all(|e| e.owner != 1), "出局席位的实体必须销毁");
}

#[test]
fn test_terminal_elimination_keeps_entities() {
    // 2 席 1v1：出局即终局，不销毁实体（旧终局世界状态不变）。
    let mut w = world(10, 2, vec![mcv(1, 0, 2, 2), infantry(4, 1, 3, 3)]);
    let teams = TeamAssignment::ffa(2);
    let mut out = BTreeMap::new();
    let end = run(&mut w, &teams, &mut out, u64::MAX).expect("终局");
    assert_eq!(end.outcome, Outcome::Winner(0));
    assert!(w.entities.contains_key(&4), "终局 tick 不销毁实体");
}

#[test]
fn test_winner_reason_is_last_elimination() {
    // seat1 同时 rout + disconnect → 优先级 disconnect；胜方 reason 取它。
    let mut w = world(10, 2, vec![mcv(1, 0, 2, 2)]);
    let teams = TeamAssignment::ffa(2);
    let mut out = BTreeMap::new();
    let mut disconnected = BTreeSet::new();
    disconnected.insert(1);
    let end = update(
        &mut w,
        &rules(),
        &BTreeSet::new(),
        &disconnected,
        u64::MAX,
        &teams,
        &mut out,
    )
    .expect("终局");
    assert_eq!(end.outcome, Outcome::Winner(0));
    assert_eq!(end.detail[&0].reason, Reason::Disconnect);
    assert_eq!(end.detail[&1].reason, Reason::Disconnect);
}
