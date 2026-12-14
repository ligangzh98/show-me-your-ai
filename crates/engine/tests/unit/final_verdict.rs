//! 规约 M2-UNIT final_verdict 1/10 + 附录用例 3/4/5：终局裁决（唯一权威规则集）
//!——设计「### 终局裁决（唯一权威）」小节决策表的穷举测试。
//!
//! 覆盖的核心规则（与设计一字不改地对齐）：
//!
//! - **唯一评估点**：每 tick 模拟步进**结束后**的稳定状态。所有败因在此**齐套**
//!   后一次性裁决，**不存在任何抢跑于稳定评估点的终局**——rout（tick 中间击毁
//!   建造厂）与 resign/disconnect 同场生效，谁也不抢跑。
//! - **裁决顺序**：① 双方各有席位败因（不论类别）→ **一律平局**（跨类不适用
//!   任何优先级）；② 只有一方有败因 → 该方负（双方同类双败也是平局，归 ①）；
//!   ③ reason 优先级 `resign > disconnect > rout > timeout` **只做 reason 细分
//!   与败因标注**，不产生跨类胜负裁决。
//! - **timeout**：仅当该评估点**无任何席位败因**且到达上限时走计分（存活建造厂
//!   数 > 陆军总价值 > 剩余资金，字典序）；不进败因集合、不参与双败平局凑数
//!   ——**不存在「A rout + B timeout → 平局」路径**（一方 rout 的评估点，
//!   timeout 根本不被评估）。
//! - **防刷底线**（自动成立）：崩溃/投降**永远不能赢**，最多在对手同 tick 恰有
//!   败因时捞到平局。
//! - **引擎崩溃 = 全局故障**：不属任何席位 disconnect，不生成席位 result/reason
//!   （`evaluate` 是**纯席位语义**——没有引擎故障输入通道，`EndState::detail`
//!   只含对局席位）。
//!
//! 纪律：测试禁 `HashMap`/墙钟——容器一律 `BTreeMap`/`BTreeSet`，时间只用逻辑量
//!（tick / `EngineConfig::soft_timeout_ticks`），断开/投降一律走引擎入口或
//! `evaluate` 参数，不模拟「实时落 tick」（设计 by-design 只承诺回放层一致）。

use std::collections::{BTreeMap, BTreeSet};

use engine::{
    evaluate, game_meta, replay, timeout_score, CommandKind, CommandLog, DeployState, EndState,
    Engine, EngineConfig, Entity, EntityId, Fixed, GridPos, InitialEntity, ItemId, LogError,
    MapData, MapState, MoveIntegrator, Outcome, PlayerCommand, PlayerId, PlayerResult, PlayerState,
    Reason, RngState, Ruleset, Session, Verdict, WorldState, COORD_SCALE,
};

/// 真数据表（测试即校验仓库内数据文件可加载且自洽）。
const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");

/// 条目 ID 口径（与 `data/factions/first.toml` 一致）。
const MCV: ItemId = 1;
const CONYARD: ItemId = 2;
const INFANTRY: ItemId = 8;
const VEHICLE: ItemId = 9;

fn rules() -> Ruleset {
    Ruleset::from_toml(FIRST_TOML).expect("data/factions/first.toml 应可加载")
}

/// 全可走/可建的小地图（引擎构造必填地形真源）。
fn blank_map(w: u32, h: u32) -> MapData {
    let n = (w * h) as usize;
    MapData { w, h, walk: vec![1; n], build: vec![1; n], ore: vec![0; n], ore_regen_per_tick: 0, initial: Vec::new() }
}

/// 双 MCV 开局 16×16 图（日志/回放用例：双方都有建造手段、无 rout 干扰；
/// `Engine::new`/`replay` 的 `MapData` 真源）。
fn duel_map() -> MapData {
    let mut m = blank_map(16, 16);
    m.initial = vec![
        InitialEntity { owner: 0, item: MCV, at: GridPos { x: 2, y: 2 } },
        InitialEntity { owner: 1, item: MCV, at: GridPos { x: 8, y: 8 } },
    ];
    m
}

/// 实体构造（`pos` = 占地矩形左上角格；部署态显式传入）。
fn ent(
    id: EntityId,
    owner: PlayerId,
    kind: ItemId,
    gx: i64,
    gy: i64,
    hp: i64,
    deploy: Option<DeployState>,
) -> Entity {
    Entity {
        id,
        owner,
        kind,
        pos_x: Fixed(gx * COORD_SCALE),
        pos_y: Fixed(gy * COORD_SCALE),
        hp,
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

/// 可机动基地车（建造手段）。
fn mcv(id: EntityId, owner: PlayerId, gx: i64, gy: i64) -> Entity {
    ent(id, owner, MCV, gx, gy, 1_000, Some(DeployState::McvMobile))
}

/// 完成建造厂（建造手段）。
fn conyard(id: EntityId, owner: PlayerId, gx: i64, gy: i64, hp: i64) -> Entity {
    ent(id, owner, CONYARD, gx, gy, hp, Some(DeployState::BuildingComplete { from_item: CONYARD }))
}

/// 步兵（非建造手段；可带交战目标——tick 中间击杀建造厂的驱动源）。
fn infantry(id: EntityId, owner: PlayerId, gx: i64, gy: i64, target: Option<EntityId>) -> Entity {
    let mut e = ent(id, owner, INFANTRY, gx, gy, 125, None);
    e.attack_target = target;
    e
}

/// 战车（射程 5；用于「互灭但互相够不着」的终局夹具）。
fn vehicle(id: EntityId, owner: PlayerId, gx: i64, gy: i64, target: Option<EntityId>) -> Entity {
    let mut e = ent(id, owner, VEHICLE, gx, gy, 300, None);
    e.attack_target = target;
    e
}

/// 双席位世界（tick 与资金显式可控；`players` 恰两席 = 1v1 不变量）。
fn world(tick: u64, entities: Vec<Entity>, funds: (i64, i64)) -> WorldState {
    let mut ents = BTreeMap::new();
    for e in entities {
        ents.insert(e.id, e);
    }
    WorldState {
        tick,
        rng: RngState(0),
        players: BTreeMap::from([
            (0, PlayerState { funds: funds.0 }),
            (1, PlayerState { funds: funds.1 }),
        ]),
        queues: BTreeMap::new(),
        entities: ents,
        map: MapState { w: 0, h: 0, cells: Vec::new(), ore_amounts: BTreeMap::new() },
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 0,
    }
}

/// 引擎装配（软超时上限显式可控；超时无关用例传 `u64::MAX` 让 timeout 永不触发）。
fn engine_with_timeout(w: WorldState, soft_timeout_ticks: u64) -> Engine {
    Engine::new_with_world(
        EngineConfig { soft_timeout_ticks, ..EngineConfig::default() },
        w,
        blank_map(16, 16),
        rules(),
    )
    .expect("构造引擎不应失败")
}

/// 纯裁决入口（无引擎、无离场集合、给定软超时上限）。
fn eval(w: &WorldState, resigned: &[PlayerId], disconnected: &[PlayerId], limit: u64) -> Option<EndState> {
    evaluate(
        w,
        &rules(),
        &resigned.iter().copied().collect::<BTreeSet<_>>(),
        &disconnected.iter().copied().collect::<BTreeSet<_>>(),
        limit,
    )
}

// ===========================================================================
// 唯一评估点（禁止抢跑）
// ===========================================================================

/// 规约 M2-UNIT final_verdict 1/10：tick 中间把建造厂击毁，本 tick 中间不产生
/// 终局；必须等到 tick 结束评估点才判定 rout（唯一评估点，禁止抢跑）。
#[test]
fn test_rout_does_not_trigger_mid_tick_only_post_tick_evaluation() {
    // 半段 ①：rout 条件在构造时已经成立（A 无任何建造手段），但评估点未到——
    // 引擎构造/中途绝不裁决，`end_state` 必须是 None。
    let w = world(0, vec![infantry(1, 0, 2, 2, None), mcv(2, 1, 8, 8)], (0, 0));
    let mut e = engine_with_timeout(w, u64::MAX);
    assert!(
        e.end_state().is_none(),
        "rout 条件成立也不得在评估点之外裁决（构造点不是评估点）"
    );
    e.step(); // ③ tick 末唯一评估点
    let end = e.end_state().expect("tick 末评估点应判定 rout 终局");
    assert_eq!(end.outcome, Outcome::Winner(1), "A 被击溃 → A 负、B 胜");
    assert_eq!(end.detail[&0], PlayerResult { verdict: Verdict::Lose, reason: Reason::Rout });
    assert_eq!(end.detail[&1], PlayerResult { verdict: Verdict::Win, reason: Reason::Rout });

    // 半段 ②：建造厂在 ② 模拟步进（交战结算）中被击毁——rout 诞生于 tick 中间，
    // 但终局只在 ③ 稳定评估点判定：步进前 end_state 为 None，步进后才有。
    let w = world(
        0,
        vec![
            conyard(1, 0, 5, 5, 1),                     // A 唯一建造手段，血量 1
            infantry(2, 1, 3, 5, Some(1)),              // B 步兵已锁定（② 开火击杀）
            mcv(3, 1, 12, 12),                          // B 自身建造手段无恙
        ],
        (0, 0),
    );
    let mut e = engine_with_timeout(w, u64::MAX);
    assert!(e.end_state().is_none(), "tick 中间（击杀发生前）不产生终局");
    e.step();
    assert!(
        e.world().entities.get(&1).is_none(),
        "前提：建造厂应已在本 tick ② 被击毁（rout 诞生于 tick 中间）"
    );
    let end = e.end_state().expect("tick 末评估点应判定 rout 终局");
    assert_eq!(end.outcome, Outcome::Winner(1));
    assert_eq!(end.detail[&0], PlayerResult { verdict: Verdict::Lose, reason: Reason::Rout });
}

// ===========================================================================
// 双败平局（跨类一律平局；reason 只细分）
// ===========================================================================

/// 规约 M2-UNIT final_verdict 2/10 + 附录用例 3：A rout + B resign 同一评估点
/// → 双方各有席位败因，一律平局（各自 reason = rout / resign）。
#[test]
fn test_same_tick_a_rout_b_resign_draw() {
    // A 无建造手段（rout 败因）；B 有 MCV 但同一 tick 提交 Resign（① 生效）。
    let w = world(0, vec![infantry(1, 0, 2, 2, None), mcv(2, 1, 8, 8)], (0, 0));
    let mut e = engine_with_timeout(w, u64::MAX);
    let s = Session::bot_player(1);
    e.attach_session(s.clone());
    e.submit(
        &s,
        PlayerCommand { player: 1, seq: 0, tick: 0, kind: CommandKind::Resign },
    )
    .expect("Resign 指令应入队");
    assert!(e.end_state().is_none(), "败因未齐套前（Resign 尚未生效的评估点）不裁决");

    e.step(); // ① Resign 置败因 → ③ 齐套一次性裁决
    let end = e.end_state().expect("同一评估点双败应终局");
    assert_eq!(end.outcome, Outcome::Draw, "双方各有席位败因（不论类别）一律平局");
    assert_eq!(end.detail[&0], PlayerResult { verdict: Verdict::Draw, reason: Reason::Rout });
    assert_eq!(end.detail[&1], PlayerResult { verdict: Verdict::Draw, reason: Reason::Resign });
}

/// 规约 M2-UNIT final_verdict 3/10 + 附录用例 4：A rout + B disconnect 同一评估点
/// → 双方各有席位败因，一律平局。
#[test]
fn test_same_tick_a_rout_b_disconnect_draw() {
    let w = world(0, vec![infantry(1, 0, 2, 2, None), mcv(2, 1, 8, 8)], (0, 0));
    let mut e = engine_with_timeout(w, u64::MAX);
    e.mark_disconnected(1); // 席位断开/崩溃上报（宿主/Session 入口）
    assert!(e.end_state().is_none(), "断开上报不是评估点，不得抢跑裁决");

    e.step();
    let end = e.end_state().expect("同一评估点双败应终局");
    assert_eq!(end.outcome, Outcome::Draw);
    assert_eq!(end.detail[&0], PlayerResult { verdict: Verdict::Draw, reason: Reason::Rout });
    assert_eq!(end.detail[&1], PlayerResult { verdict: Verdict::Draw, reason: Reason::Disconnect });
}

/// 规约 M2-UNIT final_verdict 4/10：双方建造厂同一 tick 互灭（双 rout）→ 平局
///（互灭与跨类双败同口径：双方 `draw` + 各自 reason）。
#[test]
fn test_both_side_rout_same_tick_draw() {
    // 双方各剩一座血量 1 的建造厂 + 一个远程单位，互相瞄准对方建造厂；两个
    // 单位彼此距离 6 > 各自射程（战车 5 / 步兵 4），不会先打对方（新语义：
    // 有序攻击优先打射程内的近敌）——同一 tick ② 互灭 → 同一评估点平局。
    let w = world(
        0,
        vec![
            conyard(1, 0, 2, 2, 1),
            vehicle(2, 0, 7, 2, Some(3)),
            conyard(3, 1, 10, 2, 1),
            infantry(4, 1, 1, 2, Some(1)),
        ],
        (0, 0),
    );
    let mut e = engine_with_timeout(w, u64::MAX);
    assert!(e.end_state().is_none(), "tick 中间不产生终局");
    e.step();
    assert!(
        e.world().entities.get(&1).is_none() && e.world().entities.get(&3).is_none(),
        "前提：双方建造厂应同 tick 互灭（残兵不否决 rout）"
    );
    let end = e.end_state().expect("双方 rout 齐套应终局");
    assert_eq!(end.outcome, Outcome::Draw, "互灭（双方 rout）→ 平局");
    assert_eq!(end.detail[&0], PlayerResult { verdict: Verdict::Draw, reason: Reason::Rout });
    assert_eq!(end.detail[&1], PlayerResult { verdict: Verdict::Draw, reason: Reason::Rout });
}

/// 规约 M2-UNIT final_verdict 5/10 + 附录用例 5：A resign + B disconnect 同一
/// 评估点 → 双方各有席位败因 → 平局（reason 优先级只做细分，不产生胜负）。
#[test]
fn test_a_resign_b_disconnect_same_tick_draw() {
    // 双方都仍有建造手段（无 rout），败因只来自离场类——跨类双败照样平局。
    let w = world(0, vec![mcv(1, 0, 2, 2), mcv(2, 1, 8, 8)], (0, 0));
    let mut e = engine_with_timeout(w, u64::MAX);
    let s = Session::bot_player(0);
    e.attach_session(s.clone());
    e.submit(
        &s,
        PlayerCommand { player: 0, seq: 0, tick: 0, kind: CommandKind::Resign },
    )
    .expect("Resign 指令应入队");
    e.mark_disconnected(1);

    e.step();
    let end = e.end_state().expect("同一评估点双败应终局");
    assert_eq!(end.outcome, Outcome::Draw, "跨类双败不适用任何优先级 → 平局");
    assert_eq!(end.detail[&0], PlayerResult { verdict: Verdict::Draw, reason: Reason::Resign });
    assert_eq!(end.detail[&1], PlayerResult { verdict: Verdict::Draw, reason: Reason::Disconnect });
}

// ===========================================================================
// timeout：仅无席位败因时计分；永不与 rout 凑平局
// ===========================================================================

/// 规约 M2-UNIT final_verdict 6/10：一方已经 rout，即使到达 tick 上限，
/// timeout 不触发、不被超时计分覆盖（rout 优先由超时前置条件天然保证）。
#[test]
fn test_timeout_only_when_no_side_defeat() {
    // A 已 rout（无任何建造手段），但陆军 + 资金计分全胜 B——计分不得翻盘
    // （禁止「逻辑上已被击溃、却因陆军价值在超时分上翻盘」）。
    let w = world(
        10,
        vec![
            infantry(1, 0, 2, 2, None),
            infantry(2, 0, 3, 2, None),
            infantry(3, 0, 4, 2, None),
            mcv(4, 1, 8, 8),
        ],
        (999_999, 1),
    );
    let end = eval(&w, &[], &[], 10).expect("rout 败因应在此评估点终局（与 tick 上限无关）");
    assert_eq!(end.outcome, Outcome::Winner(1), "rout 优先：A 已被击溃，计分不覆盖");
    assert_eq!(end.detail[&0], PlayerResult { verdict: Verdict::Lose, reason: Reason::Rout });
    assert_eq!(end.detail[&1], PlayerResult { verdict: Verdict::Win, reason: Reason::Rout });

    // 反向边界：无任何席位败因且**未**到上限 → 不裁决（timeout 未触发，对局继续）。
    let w = world(9, vec![mcv(1, 0, 2, 2), mcv(2, 1, 8, 8)], (0, 0));
    assert!(
        eval(&w, &[], &[], 10).is_none(),
        "无席位败因且未到软超时上限 → 不裁决（对局继续）"
    );
}

/// 规约 M2-UNIT final_verdict 7/10：双方都仍有建造手段、到达 tick 上限 →
/// 走超时计分（存活建造厂数 > 陆军总价值 > 剩余资金，字典序逐级比较）。
#[test]
fn test_timeout_no_defeat_sides_apply_score() {
    let r = rules();

    // 档 1（存活建造厂数）：A 2 座厂 vs B 1 座厂——B 陆军/资金全胜也翻不了档 1。
    let w = world(
        10,
        vec![
            conyard(1, 0, 2, 2, 1_500),
            conyard(2, 0, 6, 2, 1_500),
            conyard(3, 1, 10, 2, 1_500),
            infantry(4, 1, 12, 2, None),
            infantry(5, 1, 13, 2, None),
            infantry(6, 1, 14, 2, None),
            infantry(7, 1, 12, 3, None),
            infantry(8, 1, 13, 3, None),
        ],
        (0, 100_000),
    );
    assert_eq!(timeout_score(&w, &r, 0), (2, 0, 0), "A：2 座厂、无陆军、无资金");
    assert_eq!(timeout_score(&w, &r, 1), (1, 1_000, 100_000), "B：1 座厂、陆军 5×200、巨款");
    let end = eval(&w, &[], &[], 10).expect("双无败因 + 到上限 → 超时计分终局");
    assert_eq!(end.outcome, Outcome::Winner(0), "档 1（存活建造厂数）优先于陆军/资金");
    assert_eq!(end.detail[&0], PlayerResult { verdict: Verdict::Win, reason: Reason::Timeout });
    assert_eq!(end.detail[&1], PlayerResult { verdict: Verdict::Lose, reason: Reason::Timeout });

    // 档 2（陆军总价值）：厂同数，A 陆军 3×200 > B 200，B 巨款翻不了档 2。
    let w = world(
        10,
        vec![
            conyard(1, 0, 2, 2, 1_500),
            infantry(2, 0, 4, 2, None),
            infantry(3, 0, 5, 2, None),
            infantry(4, 0, 6, 2, None),
            conyard(5, 1, 10, 2, 1_500),
            infantry(6, 1, 12, 2, None),
        ],
        (0, 99_999),
    );
    assert_eq!(timeout_score(&w, &r, 0), (1, 600, 0));
    assert_eq!(timeout_score(&w, &r, 1), (1, 200, 99_999));
    let end = eval(&w, &[], &[], 10).expect("超时计分终局");
    assert_eq!(end.outcome, Outcome::Winner(0), "档 2（陆军总价值）优先于资金");

    // 档 3（剩余资金）：厂同数、陆军同值，资金多者胜。
    let w = world(
        10,
        vec![
            conyard(1, 0, 2, 2, 1_500),
            infantry(2, 0, 4, 2, None),
            conyard(3, 1, 10, 2, 1_500),
            infantry(4, 1, 12, 2, None),
        ],
        (5_000, 1),
    );
    let end = eval(&w, &[], &[], 10).expect("超时计分终局");
    assert_eq!(end.outcome, Outcome::Winner(0), "档 3（剩余资金）兜底");

    // 三项全同 → 平局（timeout 计分平局双方 `draw` + reason = timeout）。
    let w = world(
        10,
        vec![
            conyard(1, 0, 2, 2, 1_500),
            infantry(2, 0, 4, 2, None),
            conyard(3, 1, 10, 2, 1_500),
            infantry(4, 1, 12, 2, None),
        ],
        (7, 7),
    );
    let end = eval(&w, &[], &[], 10).expect("超时计分终局");
    assert_eq!(end.outcome, Outcome::Draw, "三项全同 → 计分平局");
    assert_eq!(end.detail[&0], PlayerResult { verdict: Verdict::Draw, reason: Reason::Timeout });
    assert_eq!(end.detail[&1], PlayerResult { verdict: Verdict::Draw, reason: Reason::Timeout });
}

/// 规约 M2-UNIT final_verdict 10/10：`timeout` 不进败因集合——不存在
/// 「A rout + B timeout → 平局」路径（一方 rout 的评估点 timeout 根本不被评估）。
#[test]
fn test_timeout_never_pairs_into_draw() {
    // tick 已到上限 + A rout：败因存在 → timeout 不评估，绝无平局路径。
    let w = world(10, vec![infantry(1, 0, 2, 2, None), mcv(2, 1, 8, 8)], (0, 0));
    let end = eval(&w, &[], &[], 10).expect("A rout 应终局");
    assert_ne!(end.outcome, Outcome::Draw, "A rout + B「timeout」绝不凑成平局");
    assert_eq!(end.outcome, Outcome::Winner(1));
    assert_eq!(end.detail[&0], PlayerResult { verdict: Verdict::Lose, reason: Reason::Rout });
    // B 的 reason 是终局缘由（对手 rout）——timeout 未被评估，任何席位都不许带
    // `Reason::Timeout`（否则等于「timeout 参与了败因配对」）。
    assert_eq!(end.detail[&1], PlayerResult { verdict: Verdict::Win, reason: Reason::Rout });
    for (_, r) in &end.detail {
        assert_ne!(r.reason, Reason::Timeout, "有席位败因的评估点 timeout 不被评估");
    }
}

// ===========================================================================
// reason 只细分不裁决；引擎崩溃 ≠ 席位 disconnect
// ===========================================================================

/// 规约 M2-UNIT final_verdict 8/10：同一席位同时拥有 `resign` + `rout`（乃至
/// `disconnect`）→ reason 取 `resign`（优先级只做标注），胜负裁决不受 reason
/// 优先级影响（同一方败因怎么组合都是该方负）。
#[test]
fn test_reason_priority_only_label_not_verdict() {
    // 同一席位多败因的三种组合：裁决恒为「A 负、B 胜」，只有 reason 标注在变。
    for (resign, disconnected) in [(true, false), (false, true), (true, true)] {
        let w = world(5, vec![infantry(1, 0, 2, 2, None), mcv(2, 1, 8, 8)], (0, 0));
        let a = if resign { vec![0] } else { Vec::new() };
        let d = if disconnected { vec![0] } else { Vec::new() };
        let end = eval(&w, &a, &d, u64::MAX).expect("A 有败因应终局");
        assert_eq!(end.outcome, Outcome::Winner(1), "裁决与 reason 优先级无关：A 有败因即 A 负");
        assert_eq!(end.detail[&0].verdict, Verdict::Lose);
        assert_eq!(end.detail[&1].verdict, Verdict::Win);
    }

    // reason 标注按优先级取首项：resign > disconnect > rout。
    let w = world(5, vec![infantry(1, 0, 2, 2, None), mcv(2, 1, 8, 8)], (0, 0));
    let end = eval(&w, &[0], &[0], u64::MAX).expect("A 有败因应终局");
    assert_eq!(end.detail[&0].reason, Reason::Resign, "同方多败因按 resign > disconnect > rout 取首项");
    // 只剩 rout + disconnect：取 disconnect。
    let w = world(5, vec![infantry(1, 0, 2, 2, None), mcv(2, 1, 8, 8)], (0, 0));
    let end = eval(&w, &[], &[0], u64::MAX).expect("A 有败因应终局");
    assert_eq!(end.detail[&0].reason, Reason::Disconnect, "disconnect > rout");

    // 跨席位：reason 高低不产生胜负——A rout + B resign 仍是平局（各自 reason）。
    let w = world(5, vec![infantry(1, 0, 2, 2, None), mcv(2, 1, 8, 8)], (0, 0));
    let end = eval(&w, &[1], &[], u64::MAX).expect("双方各有败因应终局");
    assert_eq!(end.outcome, Outcome::Draw, "跨类双败一律平局：B 的 resign 不「压过」A 的 rout");
    assert_eq!(end.detail[&0], PlayerResult { verdict: Verdict::Draw, reason: Reason::Rout });
    assert_eq!(end.detail[&1], PlayerResult { verdict: Verdict::Draw, reason: Reason::Resign });
}

/// 规约 M2-UNIT final_verdict 9/10：引擎崩溃是**全局故障**，不是任何席位的
/// `disconnect`——不生成席位 result/reason。`evaluate` 是纯席位语义：无引擎故障
/// 输入通道，非席位 id 的离场标记绝不产生席位结果，`EndState::detail` 只含对局席位。
#[test]
fn test_engine_crash_is_not_player_disconnect() {
    // 引擎/宿主崩溃伪 id（99 非对局席位）：无论记进哪个集合都不生成席位 result
    // ——两席均健康、未到上限 → 没有任何终局（对局语义里什么都没发生）。
    let w = world(5, vec![mcv(1, 0, 2, 2), mcv(2, 1, 8, 8)], (0, 0));
    let clean = eval(&w, &[], &[], 10);
    assert!(clean.is_none(), "引擎全局故障不生成任何席位 result（对局照常未终）");
    assert_eq!(
        eval(&w, &[], &[99], 10),
        clean,
        "非席位 id 的 disconnect 标记不改变裁决——evaluate 纯席位语义"
    );
    assert_eq!(
        eval(&w, &[99], &[99], 10),
        clean,
        "非席位 id 的 resign 标记同样不产生席位结果"
    );

    // 对局真终局时 detail 恰含两个对局席位——引擎故障绝不挂第三方合成条目。
    let w = world(5, vec![mcv(1, 0, 2, 2), mcv(2, 1, 8, 8)], (0, 0));
    let end = eval(&w, &[0], &[99], 10).expect("A resign 应终局");
    let keys: Vec<PlayerId> = end.detail.keys().copied().collect();
    assert_eq!(keys, vec![0, 1], "EndState::detail 只含对局席位（无引擎伪席位）");

    // 非 1v1 畸形世界（M0 单席位夹具同构）：防御性不裁决、不 panic——不生成
    // 任何席位 result（畸形世界/引擎故障都不是席位败因）。
    let mut one = world(5, vec![mcv(1, 0, 2, 2)], (0, 0));
    one.players.remove(&1);
    assert!(eval(&one, &[], &[0], 10).is_none(), "非 1v1 世界不裁决（不生成席位 result）");
}

// ===========================================================================
// 离场事件入指令日志（回放可见——控制器裁定补测）
// ===========================================================================

/// 设计硬规则「离场事件必须进指令日志/事件流，回放可见」「回放只重放日志」：
/// `mark_disconnected` 置败因集合**并**记入该 tick 的 [`engine::TickRecord`] 随
/// `append_tick` 落盘；回放读回事件重建 `disconnected` 集合 → **终局 `EndState`
/// 完全相等**（含 `reason=disconnect`）；无事件的局回放行为不变。
/// `disconnected` 是日志/事件流数据、**不入世界哈希**（逐 tick 哈希不变）。
#[test]
fn test_disconnect_event_recorded_and_replay_reproduces_endstate() {
    let r = rules();
    let map = duel_map();
    let cfg = EngineConfig::default();
    let seed = 7u64;
    let path = std::env::temp_dir()
        .join(format!("engine_final_verdict_disconnect_{}.jsonl", std::process::id()));
    let meta = game_meta(seed, &cfg, &map, &r, &engine::TeamAssignment::ffa(2));

    // 原局：tick 0-1 无事件；step 前上报 B 断开 → 事件归入 tick 2 账本、③ 齐套裁决。
    let mut e = Engine::new(cfg, seed, map.clone(), r.clone()).expect("构造引擎不应失败");
    let mut log = CommandLog::create(&path, &meta).expect("建日志");
    let mut hashes = Vec::new();
    for t in 0..5u64 {
        if t == 2 {
            e.mark_disconnected(1);
        }
        e.step();
        let rec = e.applied_log().last().expect("step() 必归档一条 TickRecord");
        assert_eq!(rec.tick, t);
        if t == 2 {
            assert_eq!(
                rec.disconnected,
                vec![1],
                "离场事件必须记入该 tick 的账本（随 append_tick 落盘）"
            );
        } else {
            assert!(rec.disconnected.is_empty(), "无离场的 tick 记空数组（常态）");
        }
        log.append_tick(rec).expect("落盘");
        hashes.push(e.state_hash());
    }
    let original = e.end_state().cloned().expect("B 断开应终局");
    assert_eq!(original.outcome, Outcome::Winner(0), "崩溃/投降永远不能赢——断开是败因");
    assert_eq!(
        original.detail[&1],
        PlayerResult { verdict: Verdict::Lose, reason: Reason::Disconnect },
        "原局终局 reason = disconnect"
    );
    drop(log);

    // 回放：读回离场事件重建败因集合 → 终局 EndState 完全相等（含 reason=disconnect）。
    let opened = CommandLog::open(&path, &meta).expect("日志应可加载");
    let out = replay(&opened, &cfg, &map, &r).expect("回放不应失败");
    assert_eq!(out.hashes, hashes, "disconnected 不入世界哈希——逐 tick 哈希不变");
    assert_eq!(
        out.end_state,
        Some(original),
        "回放重建 disconnected → 终局 EndState 完全相等（含 reason=disconnect）"
    );

    // 无事件的局回放行为不变：逐 tick 哈希一致、不生成终局。
    let mut e = Engine::new(cfg, seed, map.clone(), r.clone()).expect("构造引擎不应失败");
    let mut log = CommandLog::create(&path, &meta).expect("重建日志");
    let mut hashes = Vec::new();
    for _ in 0..5u64 {
        e.step();
        let rec = e.applied_log().last().expect("step() 必归档一条 TickRecord");
        assert!(rec.disconnected.is_empty(), "无事件局账本恒为空数组");
        log.append_tick(rec).expect("落盘");
        hashes.push(e.state_hash());
    }
    assert!(e.end_state().is_none(), "无败因、未到软超时 → 未终局");
    drop(log);
    let opened = CommandLog::open(&path, &meta).expect("日志应可加载");
    let out = replay(&opened, &cfg, &map, &r).expect("回放不应失败");
    assert_eq!(out.hashes, hashes, "无事件局回放行为不变（逐 tick 哈希一致）");
    assert!(out.end_state.is_none(), "无事件局回放不生成终局");
    let _ = std::fs::remove_file(&path);
}

/// 回放元数据门禁：构造引擎前逐项比对 `map_hash` / `ruleset_hash` /
/// `coord_scale` / `unit_table_version`——换地图/规则/换算口径回放一律拒绝
/// （[`LogError::VersionMismatch`]），绝不带病跑出假哈希。
#[test]
fn test_replay_rejects_map_rules_and_scale_mismatch() {
    let r = rules();
    let map = duel_map();
    let cfg = EngineConfig::default();
    let seed = 11u64;
    let meta = game_meta(seed, &cfg, &map, &r, &engine::TeamAssignment::ffa(2));
    let path = std::env::temp_dir().join(format!(
        "engine_final_verdict_replay_gate_{}.jsonl",
        std::process::id()
    ));
    let log = CommandLog::create(&path, &meta).expect("建日志");

    // 控制组：元数据一致的空日志可回放。
    replay(&log, &cfg, &map, &r).expect("同元数据空日志应可回放");

    // 换一张地图 → 拒绝。
    match replay(&log, &cfg, &blank_map(8, 8), &r) {
        Err(LogError::VersionMismatch) => {}
        other => panic!("换地图回放必须 VersionMismatch，得到 {other:?}"),
    }
    // 换规则集 → 拒绝。
    match replay(&log, &cfg, &map, &Ruleset::default()) {
        Err(LogError::VersionMismatch) => {}
        other => panic!("换规则集回放必须 VersionMismatch，得到 {other:?}"),
    }
    drop(log);

    // 队伍配置与地图席位数不符 → 拒绝（多席位回放的配置门禁）。
    {
        let mut bad_meta = meta.clone();
        bad_meta.teams = vec![0, 1, 1];
        let bad_path = std::env::temp_dir().join(format!(
            "engine_final_verdict_replay_gate_teams_{}.jsonl",
            std::process::id()
        ));
        let bad_log = CommandLog::create(&bad_path, &bad_meta).expect("建日志");
        match replay(&bad_log, &cfg, &map, &r) {
            Err(LogError::VersionMismatch) => {}
            other => panic!("队伍配置不符必须 VersionMismatch，得到 {other:?}"),
        }
        let _ = std::fs::remove_file(&bad_path);
    }

    // 换算口径不符（coord_scale / unit_table_version）→ 拒绝。
    for (name, mutate) in [
        ("coord_scale", (|m: &mut engine::LogMeta| m.coord_scale = 512) as fn(&mut engine::LogMeta)),
        ("unit_table_version", |m: &mut engine::LogMeta| m.unit_table_version = 99),
    ] {
        let mut bad_meta = meta.clone();
        mutate(&mut bad_meta);
        let bad_path = std::env::temp_dir().join(format!(
            "engine_final_verdict_replay_gate_{name}_{}.jsonl",
            std::process::id()
        ));
        let bad_log = CommandLog::create(&bad_path, &bad_meta).expect("建日志");
        match replay(&bad_log, &cfg, &map, &r) {
            Err(LogError::VersionMismatch) => {}
            other => panic!("{name} 不符必须 VersionMismatch，得到 {other:?}"),
        }
        let _ = std::fs::remove_file(&bad_path);
    }

    let _ = std::fs::remove_file(&path);
}
