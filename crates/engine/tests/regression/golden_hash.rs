//! 性能优化的等价护栏：固定场景逐 tick 状态哈希的累积摘要。
//! 改动若改变了任何一个 tick 的哈希，摘要就会变化。
//! 只在"有意改变世界演进"的版本批次里更新常量，并在 commit message 写明原因。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use engine::{
    load_data, Engine, EngineConfig, Entity, EntityId, Fixed, GridPos, ItemId, MapData, MapState,
    MoveIntegrator, PlayerCommand, PlayerId, PlayerState, Ruleset, RngState, Role, Session,
    TeamAssignment, WorldState, COORD_SCALE,
};
use official::{AiLevel, BotItem, BotRules, OfficialBot};

const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");
const MCV: ItemId = 1;
const INFANTRY: ItemId = 8;

/// (场景名, 期望摘要 hex)。首次录制：先把期望值写成 "", 跑测试打印实际值，人工确认后回填。
const GOLDEN: &[(&str, &str)] = &[
    // 2026-12-16：工作/休息窗口改为平滑 build_speed_permille（弱档默认 600‰）。
    ("duel_64_official_weak_vs_weak_seed1_3000", "0ae73cea04edb589f951721aaf844c1b97753fc5d7d01f224f8cdc3447c90e2f"),
    ("duel_64_official_master_vs_weak_seed2_3000", "c3149cb9b7ad7039022f7d0690d5f3396608344d6a0bd54a5c544767c7e8d3bd"),
    ("field_96_official_medium_vs_medium_seed3_3000", "e42da5d921900cc1f5ab82d3eb8b9e08336e84d83cb8be6fa28a760154671899"),
    ("arena_128_5p_official_ffa_seed4_2000", "50958c0ae2b327592f845506b784892695b3288fc1374ce9023eb1d6733f4869"),
    ("synthetic_250_units_5_seats_1000", "71d92757fb5507bae1351bd8407fc4476f48aa77f87ceb1f3bb5250a6ed138d3"),
];

fn hex(bytes: [u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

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

/// 内存内驱动官方 Bot（与 `tcp_host`/内存连接同口径：观察 → 指令 → submit → step），
/// 每 tick 把 `state_hash()` 喂进 blake3 hasher，返回最终摘要。
fn run_official(
    map_name: &str,
    seed: u64,
    levels: &[AiLevel],
    ticks: u64,
) -> [u8; 32] {
    let (map, rules) = load_data(&map_path(map_name)).expect("装载数据表");
    let map_w = map.w;
    let map_h = map.h;
    let walk = map.walk.clone();
    let build = map.build.clone();
    let seats = levels.len();
    let teams = TeamAssignment::ffa(seats);
    let mut engine =
        Engine::new_with_teams(EngineConfig::default(), seed, map, rules.clone(), teams)
            .expect("构造引擎");
    let bot_rules = bot_rules_from_engine(&rules);
    let sessions: Vec<Session> =
        (0..seats).map(|s| Session::bot_player(s as PlayerId)).collect();
    for s in &sessions {
        engine.attach_session(s.clone());
    }
    let mut bots: Vec<OfficialBot> = (0..seats)
        .map(|s| {
            OfficialBot::with_level_map_and_rules(s as PlayerId, levels[s], map_w, map_h, bot_rules.clone())
                .with_map_layers(walk.clone(), build.clone())
        })
        .collect();
    let mut hasher = blake3::Hasher::new();
    let mut ore_cache: Vec<protocol::OreCellView> = Vec::new();
    let tick_len = 1000 / u64::from(EngineConfig::default().tick_hz);
    for t in 0..ticks {
        engine.inject_now(t * tick_len);
        for (slot, bot) in bots.iter_mut().enumerate() {
            let mut obs = engine.observation(slot as PlayerId, Role::Player);
            // 与 bot_sdk::Connection 同口径：PF5 空 ore 帧沿用上次全量缓存。
            if obs.ore_tick == obs.tick || !obs.ore.is_empty() {
                ore_cache = obs.ore.clone();
            } else if !ore_cache.is_empty() {
                obs.ore = ore_cache.clone();
            }
            let cmds = bot.on_observation(&obs);
            for cmd in cmds {
                engine
                    .submit(&sessions[slot], cmd)
                    .expect("Bot 合法指令应可提交");
            }
        }
        engine.step();
        hasher.update(&engine.state_hash());
    }
    *hasher.finalize().as_bytes()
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

fn world(seats: u8, entities: Vec<Entity>) -> WorldState {
    WorldState {
        tick: 0,
        rng: RngState(0),
        players: (0..seats).map(|p| (p, PlayerState { funds: 10_000 })).collect(),
        queues: BTreeMap::new(),
        entities: entities.into_iter().map(|e| (e.id, e)).collect(),
        map: MapState::new(32, 32, vec![1; 32 * 32], BTreeMap::new()),
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 100,
    }
}

/// 复用 `tests/integration/multi_seat.rs::test_perf_five_seats_250_units` 的构造：
/// 5 席 × 50 步兵 + 1 MCV，128×128 开阔图，每 250 tick 全体重下发 Move 强制 A*。
fn run_synthetic() -> [u8; 32] {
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
    let mut w = world(seats, entities);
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
    let mut hasher = blake3::Hasher::new();
    for t in 0..1000u64 {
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
                        kind: engine::CommandKind::Move {
                            units: units[seat as usize].clone(),
                            to,
                        },
                    },
                )
                .expect("Move 入队");
            }
        }
        e.step();
        hasher.update(&e.state_hash());
    }
    *hasher.finalize().as_bytes()
}

fn run_scenario(name: &str) -> [u8; 32] {
    match name {
        "duel_64_official_weak_vs_weak_seed1_3000" => {
            run_official("duel_64.toml", 1, &[AiLevel::Weak, AiLevel::Weak], 3000)
        }
        "duel_64_official_master_vs_weak_seed2_3000" => {
            run_official("duel_64.toml", 2, &[AiLevel::Master, AiLevel::Weak], 3000)
        }
        "field_96_official_medium_vs_medium_seed3_3000" => {
            run_official("field_96.toml", 3, &[AiLevel::Medium, AiLevel::Medium], 3000)
        }
        "arena_128_5p_official_ffa_seed4_2000" => run_official(
            "arena_128_5p.toml",
            4,
            &[AiLevel::Medium; 5],
            2000,
        ),
        "synthetic_250_units_5_seats_1000" => run_synthetic(),
        other => panic!("未知场景 {other}"),
    }
}

#[test]
fn golden_hashes_unchanged() {
    for (name, want) in GOLDEN {
        let got = hex(run_scenario(name));
        if want.is_empty() {
            println!("RECORD {name} = {got}");
            continue;
        }
        assert_eq!(&got, want, "场景 {name} 的逐 tick 哈希发生变化");
    }
    assert!(GOLDEN.iter().all(|(_, w)| !w.is_empty()), "存在未录制的金标准");
}
