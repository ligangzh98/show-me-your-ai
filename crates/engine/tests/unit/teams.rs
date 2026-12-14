//! 多席位队伍映射（`TeamAssignment`）与引擎构造校验。

use std::collections::BTreeMap;

use engine::{
    Engine, EngineConfig, InitError, MapData, MapState, PlayerState, RngState, Ruleset,
    TeamAssignment, TeamError, WorldState,
};

#[test]
fn test_ffa_is_seat_identity() {
    let t = TeamAssignment::ffa(5);
    assert_eq!(t.as_slice(), &[0, 1, 2, 3, 4]);
    assert!(!t.same_team(0, 1));
    assert!(t.same_team(2, 2));
    assert!(t.allies_of(0).is_empty());
}

#[test]
fn test_from_csv_normalizes_and_parses() {
    let t = TeamAssignment::from_csv("0,1,1,1,1").expect("合法 CSV");
    assert_eq!(t.as_slice(), &[0, 1, 1, 1, 1]);
    assert_eq!(t.allies_of(2), vec![1, 3, 4]);
    assert!(t.same_team(1, 4));

    // 非连续队伍号按首次出现重编号。
    let n = TeamAssignment::new(vec![2, 2, 5, 5, 5]).expect("重编号");
    assert_eq!(n.as_slice(), &[0, 0, 1, 1, 1]);

    assert!(TeamAssignment::from_csv("").is_err(), "空串必须拒绝");
    assert!(TeamAssignment::from_csv("0,1,").is_err(), "空元素必须拒绝");
    assert!(TeamAssignment::from_csv("0,x").is_err(), "非数字必须拒绝");
}

#[test]
fn test_rejects_more_than_max_seats() {
    assert_eq!(
        TeamAssignment::new(vec![0; 6]).unwrap_err(),
        TeamError::TooManySeats(6)
    );
}

#[test]
fn test_engine_rejects_teams_length_mismatch() {
    // M0 空图：0 个参赛席位；显式 2 个队伍 → 配置非法。
    let err = match Engine::new_with_teams(
        EngineConfig::default(),
        7,
        engine::m0_map(),
        engine::m0_rules(),
        TeamAssignment::new(vec![0, 1]).expect("构造映射"),
    ) {
        Err(e) => e,
        Ok(_) => panic!("队伍数与席位数不符必须拒绝开局"),
    };
    assert!(matches!(err, InitError::InvalidTeams(_)), "应为 InvalidTeams，得到 {err:?}");
}

#[test]
fn test_engine_rejects_single_team() {
    // 2 席但同队：没有任何对手，对局永远不会结束（超时也要求 ≥2 队）。
    let mut players = BTreeMap::new();
    players.insert(0, PlayerState { funds: 0 });
    players.insert(1, PlayerState { funds: 0 });
    let world = WorldState {
        tick: 0,
        rng: RngState(0),
        players,
        queues: BTreeMap::new(),
        entities: BTreeMap::new(),
        map: MapState { w: 8, h: 8, cells: vec![1; 64], ore_amounts: BTreeMap::new() },
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 0,
    };
    let map = MapData {
        w: 8,
        h: 8,
        walk: vec![1; 64],
        build: vec![1; 64],
        ore: vec![0; 64],
        ore_regen_per_tick: 0,
        initial: Vec::new(),
    };
    let err = match Engine::new_with_world_and_teams(
        EngineConfig::default(),
        world,
        map,
        Ruleset::default(),
        TeamAssignment::new(vec![0, 0]).expect("映射"),
    ) {
        Err(e) => e,
        Ok(_) => panic!("同队配置必须拒绝开局"),
    };
    assert_eq!(err, InitError::InvalidTeams(TeamError::SingleTeam));
}

#[test]
fn test_engine_default_is_ffa() {
    let e = Engine::new(EngineConfig::default(), 7, engine::m0_map(), engine::m0_rules())
        .expect("M0 构造");
    assert!(e.teams().is_empty(), "M0 无席位 → FFA 空映射");
}
