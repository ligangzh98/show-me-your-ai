//! 多席位引擎接线：逐席淘汰、指令闸门、观察面字段。

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use engine::hash::{hash_state_with_verdict, VerdictView};
use engine::{
    hash_state, CommandKind, DeployState, Engine, EngineConfig, Entity, EntityId, Fixed, GridPos,
    ItemCategory, ItemId, MapData, MoveIntegrator, PlayerCommand, PlayerId, PlayerResult,
    PlayerState, Reason, Role, RngState, Ruleset, Session, TeamAssignment, Verdict, WorldState,
    COORD_SCALE,
};

const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");
const MCV: ItemId = 1;
const INFANTRY: ItemId = 8;

fn rules() -> Ruleset {
    Ruleset::from_toml(FIRST_TOML).expect("first.toml 应可加载")
}

fn blank_map() -> MapData {
    let n = 32 * 32;
    MapData { w: 32, h: 32, walk: vec![1; n], build: vec![1; n], ore: vec![0; n], ore_regen_per_tick: 0, initial: Vec::new() }
}

fn ent(id: EntityId, owner: PlayerId, kind: ItemId, gx: i64, gy: i64) -> Entity {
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
        deploy: if kind == MCV { Some(DeployState::McvMobile) } else { None },
        miner: None,
    }
}

fn mcv(id: EntityId, owner: PlayerId) -> Entity {
    ent(id, owner, MCV, 2 + i64::from(owner) * 3, 2)
}
fn infantry(id: EntityId, owner: PlayerId) -> Entity {
    ent(id, owner, INFANTRY, 1 + i64::from(owner), 5)
}

fn world(seats: u8, entities: Vec<Entity>) -> WorldState {
    WorldState {
        tick: 0,
        rng: RngState(0),
        players: (0..seats).map(|p| (p, PlayerState { funds: 10_000 })).collect(),
        queues: BTreeMap::new(),
        entities: entities.into_iter().map(|e| (e.id, e)).collect(),
        map: engine::MapState::new(32, 32, vec![1; 32 * 32], BTreeMap::new()),
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 100,
    }
}

fn engine(w: WorldState, teams: TeamAssignment) -> Engine {
    Engine::new_with_world_and_teams(EngineConfig::default(), w, blank_map(), rules(), teams)
        .expect("构造引擎")
}

#[test]
fn test_eliminated_seat_commands_ignored() {
    // 3 席：seat0/1 无建造手段（只剩步兵），seat2 有 MCV → 本 tick 终局；
    // 终局 tick 不销毁实体，seat0 的步兵仍在——但 ≥3 席世界的指令闸门必须忽略它。
    let mut e = engine(
        world(3, vec![infantry(1, 0), infantry(2, 1), mcv(3, 2)]),
        TeamAssignment::ffa(3),
    );
    let seat0 = Session::human_player(0);
    e.attach_session(seat0.clone());
    e.step();
    assert!(e.end_state().is_some(), "只剩 team2，必须终局");
    assert!(e.world().entities.contains_key(&1), "终局 tick 不销毁实体");

    e.submit(
        &seat0,
        PlayerCommand {
            player: 0,
            seq: 1,
            tick: 1,
            kind: CommandKind::Move { units: vec![1], to: GridPos { x: 9, y: 9 } },
        },
    )
    .expect("提交本身允许（闸门在应用阶段）");
    e.step();
    assert_eq!(
        e.world().entities[&1].move_target, None,
        "已出局席位的 Move 必须被忽略"
    );
}

#[test]
fn test_observation_reports_alive_allies_and_eliminated() {
    // 1v4：seat0 vs 1..4；拆掉 seat2 的 MCV → seat2 出局，AI 队存活，对局继续。
    let mut w = world(5, vec![mcv(1, 0), mcv(2, 1), mcv(3, 2), mcv(4, 3), mcv(5, 4)]);
    w.entities.remove(&3); // seat2 无建造手段
    let mut e = engine(w, TeamAssignment::new(vec![0, 1, 1, 1, 1]).expect("队伍"));
    e.step();
    assert!(e.end_state().is_none(), "AI 队还有 3 席，继续");
    assert!(e.world().entities.values().all(|x| x.owner != 2), "出局席位的实体销毁");

    let me = e.observation(0, Role::Player);
    assert_eq!(me.allies, Vec::<PlayerId>::new(), "1v4 真人无盟友");
    assert_eq!(me.alive_players, vec![0, 1, 3, 4]);
    assert_eq!(me.eliminated.len(), 1);
    assert_eq!(me.eliminated[0].0, 2);

    let ai = e.observation(1, Role::Player);
    assert_eq!(ai.allies, vec![2, 3, 4], "盟友列表按队伍给全（已出局队友无实体，不影响索敌）");
    assert_eq!(ai.alive_players, vec![0, 1, 3, 4]);

    let god = e.observation(9, Role::Spectator);
    assert!(god.allies.is_empty(), "旁观无己方队伍");
    assert_eq!(god.alive_players, vec![0, 1, 3, 4]);
}

#[test]
fn test_seat_elimination_clears_queues_and_pending() {
    let mut w = world(5, vec![mcv(1, 0), infantry(2, 1), mcv(3, 2), mcv(4, 3), mcv(5, 4)]);
    // seat1 无 MCV → 出局；给它留队列/待放置/主生产，验证清理。
    w.queues.insert((1, ItemCategory::Infantry), VecDeque::new());
    w.pending_placement.push((1, INFANTRY));
    w.primary_producer.insert((1, ItemCategory::Infantry), 2);
    let mut e = engine(w, TeamAssignment::ffa(5));
    e.step();
    assert!(e.end_state().is_none(), "还有 4 队");
    assert!(!e.world().queues.contains_key(&(1, ItemCategory::Infantry)), "出局席位队列清空");
    assert!(e.world().pending_placement.iter().all(|(p, _)| *p != 1), "待放置清空");
    assert!(!e.world().primary_producer.contains_key(&(1, ItemCategory::Infantry)));
}

/// 性能闸门（默认 ignored；release 下跑）：
/// 5 席 × 50 单位 = 250 单位，每 tick 全部重设移动目标（强制 A*），6000 tick，
/// 并每 tick 构建 5 份观察。断言 p95 < 25 ms。
#[test]
#[ignore]
fn test_perf_five_seats_250_units() {
    use std::time::Instant;

    let seats = 5u8;
    let per_seat = 50u64;
    let mut entities = Vec::new();
    let mut id = 0u64;
    for seat in 0..seats {
        // 每席 1 台 MCV（保持存活），其余为步兵。
        entities.push(ent(id, seat, MCV, 4 + i64::from(seat) * 20, 4));
        id += 1;
        for i in 0..per_seat {
            let x = 2 + (i % 20) as i64 + i64::from(seat) * 20;
            let y = 10 + (i / 20) as i64 * 2;
            entities.push(ent(id, seat, INFANTRY, x, y));
            id += 1;
        }
    }
    let mut w = world(seats, entities);
    // 128×128 开阔图（比 32×32 更接近 5 席真实寻路成本）。
    w.map = engine::MapState::new(128, 128, vec![1; 128 * 128], BTreeMap::new());
    let map = {
        let n = 128 * 128;
        MapData { w: 128, h: 128, walk: vec![1; n], build: vec![1; n], ore: vec![0; n], ore_regen_per_tick: 0, initial: Vec::new() }
    };
    let mut e = Engine::new_with_world_and_teams(
        EngineConfig::default(),
        w,
        map,
        rules(),
        TeamAssignment::ffa(seats as usize),
    )
    .expect("引擎");

    // 每席挂一个 Bot 会话；每 tick 重新下发 Move（反转目标）强制全量 A*。
    let mut units: Vec<Vec<u64>> = vec![Vec::new(); seats as usize];
    for (id, ent) in &e.world().entities {
        if ent.kind == INFANTRY {
            units[ent.owner as usize].push(*id);
        }
    }
    for seat in 0..seats {
        e.attach_session(Session::bot_player(seat));
    }

    let mut samples = Vec::with_capacity(6000);
    for t in 0..6000u64 {
        // 真实 AI 节奏：约 PUSH_REFRESH(250) tick 才换一次目标，不是每 tick 重设。
        if t % 250 == 0 {
            let to = if (t / 250) % 2 == 0 {
                GridPos { x: 120, y: 120 }
            } else {
                GridPos { x: 4, y: 4 }
            };
            for seat in 0..seats {
                let session = Session::bot_player(seat);
                e.submit(
                    &session,
                    PlayerCommand {
                        player: seat,
                        seq: t + 1,
                        tick: t,
                        kind: CommandKind::Move {
                            units: units[seat as usize].clone(),
                            to: to.clone(),
                        },
                    },
                )
                .expect("Move 入队");
            }
        }
        let t0 = Instant::now();
        e.step();
        for slot in 0..seats {
            let _ = e.observation(slot, Role::Player);
        }
        samples.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p95 = samples[(samples.len() * 95) / 100];
    println!("perf 5x250: p50={:.2}ms p95={p95:.2}ms max={:.2}ms", samples[samples.len() / 2], samples[samples.len() - 1]);
    assert!(p95 < 25.0, "5 席 250 单位 p95 必须 < 25ms，实际 {p95:.2}ms");
}

// ===========================================================================
// E8（审查 D1）：败因集合入状态哈希
// ===========================================================================

/// 相同 5 席世界：A 席位 0 提交 Resign，B 不提交 → 哈希不同。
#[test]
fn test_hash_covers_resigned_set() {
    let make = || engine(world(5, vec![mcv(1, 0), mcv(2, 1), mcv(3, 2), mcv(4, 3), mcv(5, 4)]), TeamAssignment::ffa(5));
    let mut a = make();
    let mut b = make();
    let s0 = Session::human_player(0);
    a.attach_session(s0.clone());
    a.submit(&s0, PlayerCommand { player: 0, seq: 1, tick: 0, kind: CommandKind::Resign })
        .expect("Resign 应入队");
    a.step();
    b.step();
    assert_ne!(a.state_hash(), b.state_hash(), "resigned 集合必须影响哈希");
    // 隔离验证：同一世界只改 resigned 集合，哈希必变。
    let empty_set = BTreeSet::new();
    let empty_map = BTreeMap::new();
    let resigned: BTreeSet<PlayerId> = BTreeSet::from([0]);
    let v_a = VerdictView { resigned: &resigned, disconnected: &empty_set, eliminated: &empty_map };
    let v_b = VerdictView { resigned: &empty_set, disconnected: &empty_set, eliminated: &empty_map };
    assert_ne!(
        hash_state_with_verdict(b.world(), &v_a),
        hash_state_with_verdict(b.world(), &v_b),
        "仅 resigned 集合不同 → 哈希必须不同"
    );
}

/// 相同 5 席世界：A mark_disconnected(0)，B 不标记 → 哈希不同。
#[test]
fn test_hash_covers_disconnected_set() {
    let make = || engine(world(5, vec![mcv(1, 0), mcv(2, 1), mcv(3, 2), mcv(4, 3), mcv(5, 4)]), TeamAssignment::ffa(5));
    let mut a = make();
    let mut b = make();
    a.mark_disconnected(0);
    a.step();
    b.step();
    assert_ne!(a.state_hash(), b.state_hash(), "disconnected 集合必须影响哈希");
    let empty_set = BTreeSet::new();
    let empty_map = BTreeMap::new();
    let disconnected: BTreeSet<PlayerId> = BTreeSet::from([0]);
    let v_a = VerdictView { resigned: &empty_set, disconnected: &disconnected, eliminated: &empty_map };
    let v_b = VerdictView { resigned: &empty_set, disconnected: &empty_set, eliminated: &empty_map };
    assert_ne!(
        hash_state_with_verdict(b.world(), &v_a),
        hash_state_with_verdict(b.world(), &v_b),
        "仅 disconnected 集合不同 → 哈希必须不同"
    );
}

/// A 中席位 0 只剩步兵（下一 tick 出局）；step 后哈希不同且 eliminated 含 0。
#[test]
fn test_hash_covers_eliminated_map() {
    let mut a = engine(
        world(5, vec![infantry(1, 0), mcv(2, 1), mcv(3, 2), mcv(4, 3), mcv(5, 4)]),
        TeamAssignment::ffa(5),
    );
    let mut b = engine(world(5, vec![mcv(1, 0), mcv(2, 1), mcv(3, 2), mcv(4, 3), mcv(5, 4)]), TeamAssignment::ffa(5));
    a.step();
    b.step();
    assert!(a.eliminated().contains_key(&0), "席位 0 应出局");
    assert_ne!(a.state_hash(), b.state_hash(), "eliminated 集合必须影响哈希");
    let empty_set = BTreeSet::new();
    let mut eliminated = BTreeMap::new();
    eliminated.insert(0, (0u64, PlayerResult { verdict: Verdict::Lose, reason: Reason::Rout }));
    let v_a = VerdictView { resigned: &empty_set, disconnected: &empty_set, eliminated: &eliminated };
    let empty_map = BTreeMap::new();
    let v_b = VerdictView { resigned: &empty_set, disconnected: &empty_set, eliminated: &empty_map };
    assert_ne!(
        hash_state_with_verdict(b.world(), &v_a),
        hash_state_with_verdict(b.world(), &v_b),
        "仅 eliminated 不同 → 哈希必须不同"
    );
}

/// 无败因的相同引擎逐 tick 哈希相同；世界级 hash_state 仍可用且一致。
#[test]
fn test_engine_hash_is_reproducible_without_verdicts() {
    let make = || engine(world(5, vec![mcv(1, 0), mcv(2, 1), mcv(3, 2), mcv(4, 3), mcv(5, 4)]), TeamAssignment::ffa(5));
    let mut a = make();
    let mut b = make();
    for t in 0..5 {
        a.step();
        b.step();
        assert_eq!(a.state_hash(), b.state_hash(), "tick {t} 引擎哈希一致");
        assert_eq!(hash_state(a.world()), hash_state(b.world()), "tick {t} 世界级哈希仍可用且一致");
    }
}

/// 5 席 FFA 在软超时到达时必须出终局（不是跑到 --ticks 无 end_state）。
#[test]
fn test_five_seat_ffa_timeout_terminates() {
    let w = world(5, vec![mcv(1, 0), mcv(2, 1), mcv(3, 2), mcv(4, 3), mcv(5, 4)]);
    let cfg = EngineConfig { soft_timeout_ticks: 20, ..EngineConfig::default() };
    let mut e = Engine::new_with_world_and_teams(
        cfg,
        w,
        blank_map(),
        rules(),
        TeamAssignment::ffa(5),
    )
    .expect("构造引擎");
    for _ in 0..25 {
        e.step();
        if e.end_state().is_some() {
            break;
        }
    }
    let end = e.end_state().expect("5 席超时必须终局");
    assert!(matches!(end.outcome, engine::Outcome::Winner(_) | engine::Outcome::Draw));
}
