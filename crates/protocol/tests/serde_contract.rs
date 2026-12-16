//! 规约 M0-PROTO 1/3/5：整数 JSON 契约测试。
//!
//! 线格式：NDJSON（每行一个 JSON 对象、UTF-8）。
//! 契约：世界量一律整数，反序列化拒绝一切浮点 JSON number（含 `1.5` 与 `1.0`）；
//! 整数满足 `|v| <= 2^53`（Python/JS 双精度安全），超界序列化报错。
//! 边界口径（controller 裁定）：`2^53` 通过、`2^53 + 1` 报错。

use protocol::types::{
    CommandKind, ConstructionView, EconomySummary, EndStateView, EntityView, Fixed, GridPos, Handshake,
    Observation, OreCellView, OutcomeView, PlayerCommand, PlayerResultView, ProductionCategory,
    QueueItemView, ReasonView, Role, VerdictView,
};

/// 2^53：世界量整数允许的最大绝对值。
const MAX_SAFE: i64 = 1 << 53;

// 规约 M0-PROTO 1/3/5
#[test]
fn test_json_reject_float_values() {
    // --- Observation：顶层 / 嵌套世界量出现浮点一律 Err（1.5 与 1.0 各覆盖一次）---
    let obs_tick_1_5 = r#"{"tick":1.5,"you":0,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0}}"#;
    assert!(
        serde_json::from_str::<Observation>(obs_tick_1_5).is_err(),
        "Observation.tick=1.5 必须被拒绝"
    );

    let obs_tick_1_0 = r#"{"tick":1.0,"you":0,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0}}"#;
    assert!(
        serde_json::from_str::<Observation>(obs_tick_1_0).is_err(),
        "Observation.tick=1.0（数学上为整数）也必须被拒绝"
    );

    let obs_hp = r#"{"tick":1,"you":0,"entities":[{"id":1,"owner":0,"kind":3,"pos_x":0,"pos_y":0,"hp":1.5}],"economy":{"funds":0,"power_supply":0,"power_demand":0}}"#;
    assert!(
        serde_json::from_str::<Observation>(obs_hp).is_err(),
        "EntityView.hp=1.5 必须被拒绝"
    );

    let obs_funds = r#"{"tick":1,"you":0,"entities":[],"economy":{"funds":1.0,"power_supply":0,"power_demand":0}}"#;
    assert!(
        serde_json::from_str::<Observation>(obs_funds).is_err(),
        "EconomySummary.funds=1.0 必须被拒绝"
    );

    // --- PlayerCommand：顶层 seq 与指令负载内的浮点一律 Err ---
    let cmd_seq_1_5 = r#"{"player":0,"seq":1.5,"tick":1,"kind":"Stop"}"#;
    assert!(
        serde_json::from_str::<PlayerCommand>(cmd_seq_1_5).is_err(),
        "PlayerCommand.seq=1.5 必须被拒绝"
    );

    let cmd_seq_1_0 = r#"{"player":0,"seq":1.0,"tick":1,"kind":"Stop"}"#;
    assert!(
        serde_json::from_str::<PlayerCommand>(cmd_seq_1_0).is_err(),
        "PlayerCommand.seq=1.0 必须被拒绝"
    );

    let cmd_move = r#"{"player":0,"seq":1,"tick":1,"kind":{"Move":{"units":[7],"to":{"x":1.5,"y":2}}}}"#;
    assert!(
        serde_json::from_str::<PlayerCommand>(cmd_move).is_err(),
        "CommandKind::Move.to.x=1.5 必须被拒绝"
    );

    // 选择集 `units` 元素同样走严格整数通道：浮点元素一律拒绝。
    let cmd_units_float =
        r#"{"player":0,"seq":1,"tick":1,"kind":{"Move":{"units":[1.5],"to":{"x":1,"y":2}}}}"#;
    assert!(
        serde_json::from_str::<PlayerCommand>(cmd_units_float).is_err(),
        "CommandKind::Move.units 元素=1.5 必须被拒绝"
    );

    let cmd_deploy_float = r#"{"player":0,"seq":1,"tick":1,"kind":{"Deploy":{"unit":1.0}}}"#;
    assert!(
        serde_json::from_str::<PlayerCommand>(cmd_deploy_float).is_err(),
        "CommandKind::Deploy.unit=1.0 必须被拒绝"
    );

    let cmd_train = r#"{"player":0,"seq":1,"tick":1,"kind":{"Train":{"item":1.0}}}"#;
    assert!(
        serde_json::from_str::<PlayerCommand>(cmd_train).is_err(),
        "CommandKind::Train.item=1.0 必须被拒绝"
    );

    // --- Handshake：数值字段出现浮点同规 ---
    let hs = r#"{"engine_version":"0.1.0","ruleset_hash":"abc","map_hash":"def","coord_scale":1.5,"hp_scale":256,"money_scale":1,"tick_hz":20,"slot":0,"role":"Player"}"#;
    assert!(
        serde_json::from_str::<Handshake>(hs).is_err(),
        "Handshake.coord_scale=1.5 必须被拒绝"
    );
}

#[test]
fn test_message_roundtrip_all_core_types() {
    // 每个消息类型 serde_json::to_string → from_str == 原值；
    // 顺带验证 NDJSON 契约：单条消息序列化后单行（一行一个 JSON 对象）。
    fn roundtrip<T>(value: &T)
    where
        T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        let line = serde_json::to_string(value).expect("序列化失败");
        assert!(
            !line.contains('\n'),
            "NDJSON 契约：单条消息必须单行，实际输出含换行"
        );
        let back: T = serde_json::from_str(&line).expect("反序列化失败");
        assert_eq!(&back, value, "roundtrip 不一致");
    }

    roundtrip(&Fixed(1234));
    roundtrip(&Fixed(-1));
    roundtrip(&GridPos { x: -3, y: 7 });
    roundtrip(&Role::Player);
    roundtrip(&Role::Spectator);

    // CommandKind 全部变体（含实体寻址选择集 units / Deploy.unit / Mine.target 格）
    let kinds = [
        CommandKind::Move {
            units: vec![3, 7],
            to: GridPos { x: -2, y: 3 },
        },
        CommandKind::Move {
            units: vec![],
            to: GridPos { x: -2, y: 3 },
        },
        CommandKind::Attack {
            units: vec![5],
            target: 7,
        },
        CommandKind::Stop {
            units: vec![9],
        },
        CommandKind::Deploy {
            unit: 4,
        },
        CommandKind::CancelDeploy {
            unit: 4,
        },
        CommandKind::Build { item: 2 },
        CommandKind::Place {
            item: 3,
            at: GridPos { x: 1, y: 2 },
        },
        CommandKind::Train { item: 4 },
        CommandKind::SetRally {
            at: GridPos { x: 0, y: 0 },
        },
        CommandKind::Mine {
            units: vec![11],
            target: Some(GridPos { x: 6, y: -1 }),
        },
        CommandKind::Mine {
            units: vec![],
            target: None,
        },
        CommandKind::SetPrimaryProducer { building: 3 },
        CommandKind::Repair { building: 3, on: true },
        CommandKind::Sell { building: 3 },
        CommandKind::SetSpeed { permille: 2000 },
        CommandKind::Resign,
    ];
    for kind in &kinds {
        roundtrip(kind);
    }

    // 契约钉死：Mine 空目标——缺键与显式 null 都是 None，且可 round-trip。
    // `units` 缺键 = 空选择集（跨语言对手写 JSON 友好）。
    let mine_missing: CommandKind =
        serde_json::from_str(r#"{"Mine":{}}"#).expect("Mine 缺 target/units 键应解析为 None + 空选择集");
    assert_eq!(mine_missing, CommandKind::Mine { units: vec![], target: None });
    roundtrip(&mine_missing);
    let mine_null: CommandKind = serde_json::from_str(r#"{"Mine":{"units":[2],"target":null}}"#)
        .expect("Mine 显式 null 应解析为 None");
    assert_eq!(mine_null, CommandKind::Mine { units: vec![2], target: None });
    roundtrip(&mine_null);

    // 契约钉死：单位类指令 `units` 缺键 = 空选择集（空选择集 = 无操作）。
    let stop_missing: CommandKind =
        serde_json::from_str(r#"{"Stop":{}}"#).expect("Stop 缺 units 键应解析为空选择集");
    assert_eq!(stop_missing, CommandKind::Stop { units: vec![] });
    roundtrip(&stop_missing);
    let move_missing: CommandKind = serde_json::from_str(r#"{"Move":{"to":{"x":1,"y":2}}}"#)
        .expect("Move 缺 units 键应解析为空选择集");
    assert_eq!(move_missing, CommandKind::Move { units: vec![], to: GridPos { x: 1, y: 2 } });
    roundtrip(&move_missing);

    // 选择集元素同样受 ±2^53 世界量边界（序列化报错）。
    let big = CommandKind::Stop { units: vec![MAX_SAFE as u64 + 1] };
    assert!(serde_json::to_string(&big).is_err(), "units 元素 2^53+1 序列化必须报错");
    let big_deploy = CommandKind::Deploy { unit: MAX_SAFE as u64 + 1 };
    assert!(serde_json::to_string(&big_deploy).is_err(), "Deploy.unit 2^53+1 序列化必须报错");

    let cmd = PlayerCommand {
        player: 1,
        seq: 42,
        tick: 100,
        kind: CommandKind::Resign,
    };
    roundtrip(&cmd);

    // Handshake 含 UTF-8 字符串，验证 UTF-8 线格式
    let hs = Handshake {
        engine_version: "引擎-0.1.0".to_string(),
        ruleset_hash: "deadbeef".to_string(),
        map_hash: "cafebabe".to_string(),
        coord_scale: 1024,
        hp_scale: 256,
        money_scale: 1,
        tick_hz: 20,
        teams: vec![],
        slot: 1,
        role: Role::Player,
    };
    roundtrip(&hs);

    let obs = Observation {
        tick: 9,
        you: 0,
        entities: vec![EntityView {
            id: 1,
            owner: 1,
            kind: 3,
            pos_x: -1024,
            pos_y: 2048,
            hp: 100,
            repairing: false,
            primary: false,
            constructing: Some(ConstructionView { progress: 3, total: 100 }),
            turret: Some(5),
            attack_target: Some(7),
            attack_cooldown: 12,
        }],
        economy: EconomySummary {
            funds: 5000,
            power_supply: 100,
            power_demand: 40,
        },
        production: vec![],
        pending_placement: vec![],
        ore: vec![OreCellView { x: 3, y: 4, amount: 500 }],
        ore_tick: 0,
        spectator_economy: Some(vec![
            (0, EconomySummary { funds: 5000, power_supply: 100, power_demand: 40 }),
            (1, EconomySummary { funds: 700, power_supply: 0, power_demand: 0 }),
        ]),
        end_state: None,
        delta: None,
        allies: vec![],
        alive_players: vec![],
        eliminated: vec![],
    };
    roundtrip(&obs);
}

#[test]
fn test_protocol_ints_within_53_bits() {
    fn eco(funds: i64) -> EconomySummary {
        EconomySummary {
            funds,
            power_supply: 0,
            power_demand: 0,
        }
    }

    // i64 世界量边界：|v| <= 2^53 通过，超出报错（断言用 2^53-1 通过、2^53+1 报错）
    assert!(
        serde_json::to_string(&eco(MAX_SAFE - 1)).is_ok(),
        "funds=2^53-1 序列化必须通过"
    );
    assert!(
        serde_json::to_string(&eco(MAX_SAFE)).is_ok(),
        "funds=2^53 序列化必须通过（|v| <= 2^53）"
    );
    assert!(
        serde_json::to_string(&eco(MAX_SAFE + 1)).is_err(),
        "funds=2^53+1 序列化必须报错"
    );
    assert!(
        serde_json::to_string(&eco(-MAX_SAFE)).is_ok(),
        "funds=-2^53 序列化必须通过"
    );
    assert!(
        serde_json::to_string(&eco(-(MAX_SAFE + 1))).is_err(),
        "funds=-(2^53+1) 序列化必须报错"
    );

    // u64 世界量（EntityView.id / PlayerCommand.seq）同界
    let view = |id: u64| EntityView {
        id,
        owner: 0,
        kind: 0,
        pos_x: 0,
        pos_y: 0,
        hp: 0,
        repairing: false,
        primary: false,
        constructing: None,
        turret: None,
        attack_target: None,
        attack_cooldown: 0,
    };
    assert!(
        serde_json::to_string(&view(MAX_SAFE as u64)).is_ok(),
        "id=2^53 序列化必须通过"
    );
    assert!(
        serde_json::to_string(&view(MAX_SAFE as u64 + 1)).is_err(),
        "id=2^53+1 序列化必须报错"
    );

    let cmd = |seq: u64| PlayerCommand {
        player: 0,
        seq,
        tick: 0,
        kind: CommandKind::Stop { units: vec![] },
    };
    assert!(
        serde_json::to_string(&cmd(MAX_SAFE as u64 + 1)).is_err(),
        "seq=2^53+1 序列化必须报错"
    );

    // 边界值 roundtrip 正常
    let line = serde_json::to_string(&eco(MAX_SAFE)).expect("边界值序列化失败");
    let back: EconomySummary = serde_json::from_str(&line).expect("边界值反序列化失败");
    assert_eq!(back, eco(MAX_SAFE), "边界值 roundtrip 不一致");

    // 契约对称：超界整数同样不允许经反序列化进入世界量（|v| <= 2^53 必须满足）
    let too_big = r#"{"tick":1,"you":0,"entities":[],"economy":{"funds":9007199254740993,"power_supply":0,"power_demand":0}}"#;
    assert!(
        serde_json::from_str::<Observation>(too_big).is_err(),
        "反序列化 2^53+1 也必须报错（|v| <= 2^53 契约）"
    );
}

/// Task 22 协议补全：己方生产队列 + 完成未放置 + 终局帧视图的线格式契约。
///
/// - 新字段全部走严格整数通道（`progress`/`total` 浮点/超界即拒）；
/// - `production` 按类别/条目/进度/总量序列化，`pending_placement` 为条目数组；
/// - 终局帧 `end_state` 携带 outcome + 每席位 result，round-trip 逐字段一致；
/// - `end_state` 缺省不序列化（旧线格式兼容）；`production`/`pending_placement`
///   缺键反序列化为空（旧宿主兼容）。
#[test]
fn test_observation_production_and_end_frame_contract() {
    let obs = Observation {
        tick: 42,
        you: 0,
        entities: vec![],
        economy: EconomySummary { funds: 10_000, power_supply: 100, power_demand: 50 },
        production: vec![
            QueueItemView {
                item: 3,
                category: ProductionCategory::Building,
                progress: 600_000,
                total: 1_200_000,
            },
            QueueItemView {
                item: 9,
                category: ProductionCategory::Vehicle,
                progress: 0,
                total: 1_400_000,
            },
        ],
        pending_placement: vec![4, 3],
        ore: vec![OreCellView { x: 6, y: 7, amount: 250 }],
        ore_tick: 0,
        spectator_economy: None,
        end_state: Some(EndStateView {
            outcome: OutcomeView::Winner(0),
            detail: vec![
                (0, PlayerResultView { verdict: VerdictView::Win, reason: ReasonView::Rout }),
                (1, PlayerResultView { verdict: VerdictView::Lose, reason: ReasonView::Rout }),
            ],
        }),
        delta: None,
        allies: vec![],
        alive_players: vec![],
        eliminated: vec![],
    };

    let line = serde_json::to_string(&obs).expect("序列化不应失败");
    assert!(!line.contains("\"delta\""), "v1 增量字段恒 None、不序列化: {line}");
    assert!(!line.contains('\n'), "NDJSON 单行契约");
    let back: Observation = serde_json::from_str(&line).expect("反序列化不应失败");
    assert_eq!(back, obs, "roundtrip 逐字段一致");
    assert!(line.contains("\"production\""), "生产队列键必须序列化: {line}");
    assert!(line.contains("\"pending_placement\":[4,3]"), "待放置完成序: {line}");
    assert!(line.contains("\"end_state\""), "终局帧键必须序列化: {line}");
    assert!(line.contains("\"category\":\"building\""), "类别线格式小写: {line}");
    assert_eq!(
        serde_json::to_string(&ProductionCategory::Defense).expect("序列化防御类别"),
        "\"defense\"",
        "防御建筑独立队列类别线格式 = defense"
    );
    assert!(line.contains("\"verdict\":\"win\""), "结果线格式小写: {line}");
    assert!(line.contains("\"reason\":\"rout\""), "原因线格式小写: {line}");

    // 严格整数：生产进度/总量同样禁浮点（1.0 也不行）。
    for bad in [
        r#"{"tick":1,"you":0,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0},"production":[{"item":3,"category":"building","progress":1.0,"total":2}],"pending_placement":[]}"#,
        r#"{"tick":1,"you":0,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0},"production":[{"item":3,"category":"building","progress":1,"total":1.5}],"pending_placement":[]}"#,
        r#"{"tick":1,"you":0,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0},"production":[],"pending_placement":[1.0]}"#,
    ] {
        assert!(serde_json::from_str::<Observation>(bad).is_err(), "浮点必须拒绝: {bad}");
    }

    // 旧宿主兼容：新字段缺键 = 空 / None（不误判为错误）。
    let old = r#"{"tick":1,"you":0,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0}}"#;
    let old_back: Observation = serde_json::from_str(old).expect("旧线格式应可解析");
    assert!(old_back.production.is_empty());
    assert!(old_back.pending_placement.is_empty());
    assert!(old_back.end_state.is_none());
    // 未终局不序列化 end_state（`None` 不出现该键）。
    let no_end = Observation { end_state: None, ..old_back };
    let no_end_line = serde_json::to_string(&no_end).expect("序列化不应失败");
    assert!(!no_end_line.contains("end_state"), "未终局不序列化终局帧: {no_end_line}");

    // 平局终局帧：outcome = "draw"。
    let draw = EndStateView {
        outcome: OutcomeView::Draw,
        detail: vec![
            (0, PlayerResultView { verdict: VerdictView::Draw, reason: ReasonView::Resign }),
            (1, PlayerResultView { verdict: VerdictView::Draw, reason: ReasonView::Disconnect }),
        ],
    };
    let draw_line = serde_json::to_string(&draw).expect("序列化不应失败");
    assert!(draw_line.contains("\"outcome\":\"draw\""), "平局线格式: {draw_line}");
    let draw_back: EndStateView = serde_json::from_str(&draw_line).expect("反序列化不应失败");
    assert_eq!(draw_back, draw);
}

/// 多席位上限。
#[test]
fn test_max_seats_is_five() {
    assert_eq!(protocol::MAX_SEATS, 5);
}

/// 观察面三个新字段：宿主总是序列化（空数组也出现），避免「缺字段=已出局」歧义。
#[test]
fn test_observation_new_fields_always_serialized() {
    let obs = Observation {
        tick: 1,
        you: 0,
        entities: vec![],
        economy: EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
        production: vec![],
        pending_placement: vec![],
        ore: vec![],
        ore_tick: 0,
        spectator_economy: None,
        end_state: None,
        delta: None,
        allies: vec![],
        alive_players: vec![],
        eliminated: vec![],
    };
    let v: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&obs).expect("序列化")).expect("解析");
    for key in ["allies", "alive_players", "eliminated"] {
        assert!(v.get(key).is_some(), "{key} 必须恒序列化");
    }
}

/// PF5：`Observation.ore_tick` 走严格整数编码契约（整数序列化、浮点/超界拒绝、缺键默认 0）。
#[test]
fn test_observation_ore_tick_contract() {
    let obs = Observation {
        tick: 40,
        you: 0,
        entities: vec![],
        economy: EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
        production: vec![],
        pending_placement: vec![],
        ore: vec![],
        ore_tick: 40,
        spectator_economy: None,
        end_state: None,
        delta: None,
        allies: vec![],
        alive_players: vec![],
        eliminated: vec![],
    };
    let line = serde_json::to_string(&obs).expect("序列化");
    assert!(line.contains("\"ore_tick\":40"), "ore_tick 必须整数键：{line}");
    let back: Observation = serde_json::from_str(&line).expect("反序列化");
    assert_eq!(back, obs);

    let base = r#"{"tick":1,"you":0,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0},"ore_tick":"#;
    for bad in [
        format!("{base}1.0}}"),
        format!("{base}1.5}}"),
        format!("{base}9007199254740993}}"),
        format!("{base}-1}}"),
    ] {
        assert!(
            serde_json::from_str::<Observation>(&bad).is_err(),
            "ore_tick 非法值必须拒绝: {bad}"
        );
    }
    // 旧宿主缺键默认 0。
    let old = r#"{"tick":7,"you":0,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0}}"#;
    let old_back: Observation = serde_json::from_str(old).expect("旧线格式应可解析");
    assert_eq!(old_back.ore_tick, 0, "缺键 ore_tick 默认 0");
}
