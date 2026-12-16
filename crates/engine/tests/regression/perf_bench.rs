//! 性能基准（默认 ignored；release 下跑）：
//! `cargo test --release -p engine --test regression_perf_bench -- --ignored --nocapture`
//! 复用 PF0 金标准场景，分别统计 step() 与 observation() 的 p50/p95/max。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use engine::{
    load_data, Engine, EngineConfig, Entity, EntityId, Fixed, GridPos, ItemId, MapData, MapState,
    MoveIntegrator, PlayerCommand, PlayerId, PlayerState, Ruleset, RngState, Role, Session,
    TeamAssignment, WorldState, COORD_SCALE,
};
use official::{AiLevel, BotItem, BotRules, OfficialBot};

const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");
const MCV: ItemId = 1;
const INFANTRY: ItemId = 8;

fn map_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/maps")
        .join(name)
}

fn bot_rules_from_engine(rules: &Ruleset) -> BotRules {
    let mut items = BTreeMap::new();
    for (&id, def) in &rules.items {
        let category = match def.category {
            engine::ItemCategory::Building => protocol::ProductionCategory::Building,
            engine::ItemCategory::Infantry => protocol::ProductionCategory::Infantry,
            engine::ItemCategory::Vehicle => protocol::ProductionCategory::Vehicle,
            engine::ItemCategory::Defense => protocol::ProductionCategory::Defense,
        };
        let (damage, range, cooldown_ticks) = match &def.weapon {
            Some(w) => (w.damage, w.range, w.cooldown_ticks),
            None => (0, 0, 0),
        };
        items.insert(
            id,
            BotItem {
                cost: def.cost,
                footprint: (def.footprint.0 as i32, def.footprint.1 as i32),
                power: def.power,
                is_unit: !matches!(category, protocol::ProductionCategory::Building | protocol::ProductionCategory::Defense),
                category,
                hp: def.hp,
                damage,
                range,
                cooldown_ticks,
                requires: def.requires,
            },
        );
    }
    BotRules {
        items,
        build_radius: rules.build_radius as i32,
        max_queue_per_category: rules.max_queue_per_category,
        production_rate_permille: rules.production_rate_permille,
    }
}

fn stats(mut v: Vec<f64>) -> (f64, f64, f64) {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let at = |q: f64| v[((v.len() as f64 - 1.0) * q).round() as usize];
    (at(0.50), at(0.95), *v.last().unwrap_or(&0.0))
}

fn report(name: &str, step: Vec<f64>, obs: Vec<f64>) {
    let (s50, s95, smax) = stats(step);
    let (o50, o95, omax) = stats(obs);
    println!(
        "{name}: step p50={s50:.3}ms p95={s95:.3}ms max={smax:.3}ms | observation p50={o50:.3}ms p95={o95:.3}ms max={omax:.3}ms"
    );
}

fn bench_official(map_name: &str, seed: u64, levels: &[AiLevel], ticks: u64) {
    let (map, rules) = load_data(&map_path(map_name)).expect("装载数据表");
    let map_w = map.w;
    let map_h = map.h;
    let walk = map.walk.clone();
    let build = map.build.clone();
    let seats = levels.len();
    let mut engine = Engine::new_with_teams(
        EngineConfig::default(),
        seed,
        map,
        rules.clone(),
        TeamAssignment::ffa(seats),
    )
    .expect("构造引擎");
    let bot_rules = bot_rules_from_engine(&rules);
    let sessions: Vec<Session> = (0..seats).map(|s| Session::bot_player(s as PlayerId)).collect();
    for s in &sessions {
        engine.attach_session(s.clone());
    }
    let mut bots: Vec<OfficialBot> = (0..seats)
        .map(|s| {
            OfficialBot::with_level_map_and_rules(s as PlayerId, levels[s], map_w, map_h, bot_rules.clone())
                .with_map_layers(walk.clone(), build.clone())
        })
        .collect();
    let mut step_ms = Vec::with_capacity(ticks as usize);
    let mut obs_ms = Vec::with_capacity(ticks as usize);
    let tick_len = 1000 / u64::from(EngineConfig::default().tick_hz);
    for t in 0..ticks {
        engine.inject_now(t * tick_len);
        let o0 = Instant::now();
        for (slot, bot) in bots.iter_mut().enumerate() {
            let obs = engine.observation(slot as PlayerId, Role::Player);
            for cmd in bot.on_observation(&obs) {
                let _ = engine.submit(&sessions[slot], cmd);
            }
        }
        obs_ms.push(o0.elapsed().as_secs_f64() * 1000.0);
        let s0 = Instant::now();
        engine.step();
        step_ms.push(s0.elapsed().as_secs_f64() * 1000.0);
    }
    report(&format!("{map_name}_{seed}_{ticks}"), step_ms, obs_ms);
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
        deploy: if kind == MCV { Some(engine::DeployState::McvMobile) } else { None },
        miner: None,
    }
}

fn bench_synthetic() {
    let seats = 5u8;
    let per_seat = 50u64;
    let mut entities = Vec::new();
    let mut id = 0u64;
    for seat in 0..seats {
        entities.push(ent(id, seat, MCV, 4 + i64::from(seat) * 20, 4));
        id += 1;
        for i in 0..per_seat {
            let x = 2 + (i % 20) as i64 + i64::from(seat) * 20;
            let y = 10 + (i / 20) as i64 * 2;
            entities.push(ent(id, seat, INFANTRY, x, y));
            id += 1;
        }
    }
    let mut w = WorldState {
        tick: 0,
        rng: RngState(0),
        players: (0..seats).map(|p| (p, PlayerState { funds: 10_000 })).collect(),
        queues: BTreeMap::new(),
        entities: entities.into_iter().map(|e| (e.id, e)).collect(),
        map: MapState::new(32, 32, vec![1; 32 * 32], BTreeMap::new()),
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 100,
    };
    w.map = MapState::new(128, 128, vec![1; 128 * 128], BTreeMap::new());
    let n = 128 * 128;
    let map = MapData {
        w: 128,
        h: 128,
        walk: vec![1; n],
        build: vec![1; n],
        ore: vec![0; n],
        ore_regen_per_tick: 0,
        initial: Vec::new(),
    };
    let rules = Ruleset::from_toml(FIRST_TOML).expect("first.toml 应可加载");
    let mut e = Engine::new_with_world_and_teams(
        EngineConfig::default(),
        w,
        map,
        rules,
        TeamAssignment::ffa(seats as usize),
    )
    .expect("引擎");
    let mut units: Vec<Vec<u64>> = vec![Vec::new(); seats as usize];
    for (id, ent) in &e.world().entities {
        if ent.kind == INFANTRY {
            units[ent.owner as usize].push(*id);
        }
    }
    for seat in 0..seats {
        e.attach_session(Session::bot_player(seat));
    }
    let ticks = 1000u64;
    let mut step_ms = Vec::with_capacity(ticks as usize);
    let mut obs_ms = Vec::with_capacity(ticks as usize);
    for t in 0..ticks {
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
                        kind: engine::CommandKind::Move { units: units[seat as usize].clone(), to },
                    },
                )
                .expect("Move 入队");
            }
        }
        let s0 = Instant::now();
        e.step();
        step_ms.push(s0.elapsed().as_secs_f64() * 1000.0);
        let o0 = Instant::now();
        for slot in 0..seats {
            let _ = e.observation(slot, Role::Player);
        }
        obs_ms.push(o0.elapsed().as_secs_f64() * 1000.0);
    }
    report("synthetic_250_units_5_seats", step_ms, obs_ms);
}

#[test]
#[ignore]
fn perf_bench_all_scenarios() {
    bench_official("duel_64.toml", 1, &[AiLevel::Weak, AiLevel::Weak], 3000);
    bench_official("duel_64.toml", 2, &[AiLevel::Master, AiLevel::Weak], 3000);
    bench_official("field_96.toml", 3, &[AiLevel::Medium, AiLevel::Medium], 3000);
    bench_official("arena_128_5p.toml", 4, &[AiLevel::Medium; 5], 2000);
    bench_synthetic();
}
