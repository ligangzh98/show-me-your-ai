//! Task 4/6 集成：tick 循环与指令入队（排序 / 上限 / 宽限）+ 会话边界
//!（角色权限 / 宽限按角色 / 观察背压）。
//!
//! 覆盖：规约 M0-REGRESSION 5/7 + Review Focus 1/2/5（慢消费者背压、旁观/越权、
//! 宽限与日志归属）+ 全局约束（N=1 下 tick 生效、同 seq 丢弃记空操作、步进后
//! 溢出旗标为 false）+ 决议 1（宽限按角色区分）。
//! 时间一律走 `inject_now` 注入逻辑时钟——测试不碰墙钟（规约硬规则）。

use std::collections::{BTreeMap, VecDeque};

use bot_sdk::connect_memory;
use engine::{
    take_overflow_event, CommandKind, ConstructionView, DeployState, DropReason, EconomySummary,
    Engine,
    EngineConfig, Entity, EntityId, Fixed, GridPos, ItemCategory, ItemId, MapData, MapState,
    MoveIntegrator, NoOpRecord, ObsQueue, Observation, PlayerCommand, PlayerId, PlayerState,
    PowerState, QueueEntry, Role, RngState, Ruleset, Session, SubmitError, WorldState,
    BOT_PLAYER_GRACE_MS, COORD_SCALE, HUMAN_PLAYER_GRACE_MS, OBS_QUEUE_CAP,
};

/// 构造席位指令。`tick` 为客户端对齐提示字段，入队判定不读它
/// （设计：迟到以引擎入队时刻判定，不以客户端本地墙钟为准）。
/// 空选择集（`units: []`）= 无世界效果——本文件入队/上限/宽限用例只关心账本语义。
fn cmd(player: u8, seq: u64, to: (i32, i32)) -> PlayerCommand {
    PlayerCommand {
        player,
        seq,
        tick: 0,
        kind: CommandKind::Move { units: Vec::new(), to: GridPos { x: to.0, y: to.1 } },
    }
}

/// 游戏速度（`SetSpeed`）是**宿主 pacing 参数**：引擎侧必须无世界效果
/// （只占 seq/日志位），否则「调速度」会污染确定性世界状态。
#[test]
fn test_set_speed_is_world_noop() {
    // 对照：同一 seed 两局，一局发 SetSpeed、一局不发 → 逐 tick 状态哈希必须全等。
    let mut with = engine();
    let mut without = engine();
    let s = seat(&mut with, 0);
    let _ = seat(&mut without, 0);

    with.submit(
        &s,
        PlayerCommand {
            player: 0,
            seq: 1,
            tick: 0,
            kind: CommandKind::SetSpeed { permille: 3000 },
        },
    )
    .expect("SetSpeed 是合法指令（不违规）");

    for _ in 0..5 {
        with.step();
        without.step();
        assert_eq!(with.state_hash(), without.state_hash(), "速度指令不得改世界状态");
    }
    assert_eq!(with.world().entities.len(), without.world().entities.len());
}

/// 4×4 全可走可建小图（无矿/无初始实体）：入队/上限/宽限用例的地形真源
/// （`Engine::new`/`new_with_world` 必填 [`MapData`]，`validate_map` 把关）。
fn small_map() -> MapData {
    MapData {
        w: 4,
        h: 4,
        walk: vec![1; 16],
        build: vec![1; 16],
        ore: vec![0; 16],
        ore_regen_per_tick: 0,
        initial: Vec::new(),
    }
}

fn engine_with(cfg: EngineConfig) -> Engine {
    Engine::new(
        cfg,
        0xDEAD_BEEF_CAFE_F00D,
        small_map(),
        Ruleset::default(),
    )
        .expect("构造引擎不应失败")
}

fn engine() -> Engine {
    engine_with(EngineConfig::default())
}

/// 挂载人类席位会话（宽限 10ms）并返回之——`submit` 必须携带挂载会话
///（未挂载 / 越权一律 `WrongRole`，见 `test_spectator_command_rejected`）。
fn seat(e: &mut Engine, slot: u8) -> Session {
    let s = Session::human_player(slot);
    e.attach_session(s.clone());
    s
}

/// 观察帧夹具（背压队列测试用；观察内容语义属 Task 18 过滤管线）。
fn obs(tick: u64) -> Observation {
    Observation {
        tick,
        you: 0,
        entities: vec![],
        economy: EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
        production: vec![],
        pending_placement: vec![],
        ore: vec![],
        ore_tick: tick,
        spectator_economy: None,
        end_state: None,
        delta: None,
        allies: vec![],
        alive_players: vec![],
        eliminated: vec![],
    }
}

/// 规约 M0-REGRESSION 5：同一 tick 多条指令乱序到达 → 引擎按 (player_id, seq) 重排；
/// 乱序到达与按序到达两次运行的应用序列、世界哈希完全一致——绝不依赖网络到达顺序。
#[test]
fn test_same_tick_multi_command_stable_sort() {
    // 乱序到达（玩家 0/1 交错、seq 递增被打乱）
    let shuffled = vec![
        cmd(0, 3, (3, 0)),
        cmd(1, 1, (1, 1)),
        cmd(0, 1, (1, 0)),
        cmd(1, 2, (2, 1)),
        cmd(0, 2, (2, 0)),
    ];
    let mut ordered = shuffled.clone();
    ordered.sort_by_key(|c| (c.player, c.seq));

    let mut a = engine();
    let (a0, a1) = (seat(&mut a, 0), seat(&mut a, 1));
    for c in &shuffled {
        let s = if c.player == 0 { &a0 } else { &a1 };
        a.submit(s, c.clone()).expect("同 tick 未超上限的指令都应入队");
    }
    a.step();

    let mut b = engine();
    let (b0, b1) = (seat(&mut b, 0), seat(&mut b, 1));
    for c in &ordered {
        let s = if c.player == 0 { &b0 } else { &b1 };
        b.submit(s, c.clone()).expect("按序到达同样应入队");
    }
    b.step();

    // 应用序列恒为 (player_id, seq) 升序，与到达顺序无关
    assert_eq!(a.applied_log()[0].tick, 0, "记录挂生效 tick");
    assert_eq!(a.applied_log()[0].applied, ordered, "乱序到达必须按 (player, seq) 重排");
    assert_eq!(b.applied_log()[0].applied, ordered, "按序到达必须同序列");
    assert!(a.applied_log()[0].no_ops.is_empty(), "未超上限不得有空操作");

    // 世界哈希一致（Task 9+ 指令有世界效果后此断言成为实质回归；此处同时锁应用序列）
    assert_eq!(a.state_hash(), b.state_hash(), "到达顺序不同必须同哈希");
}

/// 规约 M0-REGRESSION 7 + 评审裁定（修法 a：规范序丢弃）：单 tick 单席位 257 条
/// 各自合法的指令，**生效集恒为最小 256 条**（按 `seq` 规范序裁决，与到达序无关），
/// 超出的 1 条（更大 `seq`）记空操作（`OverCap`）；两种到达序的生效集、世界哈希
/// 完全一致。硬内存护栏另测：第 2049 条 `Err(OverCap)` 先到先拒（违约洪泛豁免）。
#[test]
fn test_command_cap_per_tick_drops_excess() {
    let cfg = EngineConfig::default(); // cmd_cap_per_tick = 256
    // 两种到达序（都≠规范序，且「先到的 256 条」互不相同、都不等于最小 256 条）
    let mut order_a: Vec<u64> = (1..=257).collect();
    order_a.rotate_left(137);
    let order_b: Vec<u64> = (1..=257).rev().collect(); // 最大 seq 最先到

    let mut runs = Vec::new();
    for order in [&order_a, &order_b] {
        let mut e = engine_with(cfg);
        let s0 = seat(&mut e, 0);
        for &s in order {
            e.submit(&s0, cmd(0, s, ((s % 16) as i32, (s / 16) as i32)))
                .expect("未超硬护栏的指令都应入队（生效上限在 step 按规范序裁决）");
        }
        e.step();
        e.step(); // 第二次 step 无新批次——生效集仍恒为最小 256 条
        runs.push(e);
    }

    let minimal: Vec<u64> = (1..=256).collect();
    for e in &runs {
        let rec = &e.applied_log()[0];
        let seqs: Vec<u64> = rec.applied.iter().map(|c| c.seq).collect();
        assert_eq!(seqs, minimal, "生效集必须恒为最小 256 条（规范序丢弃，与到达序无关）");
        assert_eq!(
            rec.no_ops,
            vec![NoOpRecord { player: 0, seq: 257, reason: DropReason::OverCap }],
            "超出的 1 条（更大 seq）必须记空操作"
        );
        assert!(
            e.applied_log()[1].applied.is_empty() && e.applied_log()[1].no_ops.is_empty(),
            "第二次 step 无新批次，生效集仍为最小 256 条"
        );
    }
    assert_eq!(runs[0].applied_log()[0].applied, runs[1].applied_log()[0].applied, "两种到达序必须同生效集");
    assert_eq!(runs[0].state_hash(), runs[1].state_hash(), "到达序不同必须同哈希");

    // 硬内存护栏（ADMIT_HARD_CAP = 2048 条/tick/席位，先到先拒）：
    // 第 2049 条被拒收——`Err(OverCap)` 语义 = 硬护栏拒收（违约洪泛，以权威日志为准）
    let mut f = engine_with(cfg);
    let fs = seat(&mut f, 0);
    for s in 1..=2048u64 {
        f.submit(&fs, cmd(0, s, (0, 0))).expect("≤ 硬护栏 2048 条应入队");
    }
    assert_eq!(
        f.submit(&fs, cmd(0, 2049, (0, 0))),
        Err(SubmitError::OverCap),
        "第 2049 条必须被硬内存护栏拒收"
    );

    // 上限是「每 tick 每席位」：席位 0 超限不影响席位 1（席位 1 指令照常生效）
    let mut g = engine_with(cfg);
    let (g0, g1) = (seat(&mut g, 0), seat(&mut g, 1));
    for s in 1..=257 {
        g.submit(&g0, cmd(0, s, (0, 0))).unwrap();
    }
    let other = cmd(1, 1, (1, 1));
    g.submit(&g1, other.clone()).unwrap();
    g.step();
    let rec = &g.applied_log()[0];
    assert_eq!(rec.applied.iter().filter(|c| c.player == 0).map(|c| c.seq).collect::<Vec<_>>(), minimal);
    assert_eq!(rec.applied.last(), Some(&other), "其它席位指令照常生效");
}

// ===========================================================================
// E11（审查 B17）：drain 阶段空操作记录纳入统一每 tick 上限
// ===========================================================================

/// 单 tick 提交 2048 条：超出 cmd_cap 的 1792 条 drain 期丢弃，
/// 日志只记 NO_OP_RECORD_CAP 条，其余计入 no_ops_truncated。
#[test]
fn test_drain_no_ops_are_capped() {
    let cap = engine::intake::NO_OP_RECORD_CAP;
    let mut e = engine_with(EngineConfig::default());
    let s0 = seat(&mut e, 0);
    for s in 1..=2048u64 {
        e.submit(&s0, cmd(0, s, (0, 0))).expect("≤ 硬护栏 2048 条应入队");
    }
    e.step();
    let rec = &e.applied_log()[0];
    assert_eq!(rec.applied.len(), 256, "生效上限 256");
    assert!(rec.no_ops.len() <= cap, "drain 空操作记录受上限约束");
    assert_eq!(rec.no_ops.len(), cap, "恰好记满上限");
    let dropped = 2048 - 256;
    assert_eq!(
        e.no_ops_truncated(),
        dropped as u64 - rec.no_ops.len() as u64,
        "截断计数 = 总丢弃 − 记录数"
    );
}

/// submit 期与 drain 期空操作共享同一每 tick 上限，drain 类在前。
#[test]
fn test_no_op_cap_shared_by_submit_and_drain() {
    let cap = engine::intake::NO_OP_RECORD_CAP;
    // ① 未满上限：drain 50 条在前，submit 10 条在后，两类都记录。
    let cfg = EngineConfig { cmd_cap_per_tick: 250, ..EngineConfig::default() };
    let mut e = engine_with(cfg);
    let s0 = seat(&mut e, 0);
    for s in 1..=300u64 {
        e.submit(&s0, cmd(0, s, (0, 0))).unwrap();
    }
    for s in 1..=10u64 {
        assert_eq!(e.submit(&s0, cmd(0, s, (0, 0))), Err(SubmitError::DuplicateSeq));
    }
    e.step();
    let rec = &e.applied_log()[0];
    assert_eq!(rec.applied.len(), 250);
    assert_eq!(rec.no_ops.len(), 60, "drain 50 + submit 10");
    assert!(rec.no_ops.len() <= cap);
    assert!(
        rec.no_ops[..50].iter().all(|n| n.reason == DropReason::OverCap),
        "drain 类在前"
    );
    assert!(
        rec.no_ops[50..].iter().all(|n| n.reason == DropReason::DuplicateSeq),
        "submit 类在后"
    );
    assert_eq!(e.no_ops_truncated(), 0);

    // ② 超过上限：drain 290 条 + submit 10 条 → 合计只记 cap 条，截断差额累加。
    let cfg2 = EngineConfig { cmd_cap_per_tick: 10, ..EngineConfig::default() };
    let mut e2 = engine_with(cfg2);
    let s = seat(&mut e2, 0);
    for seq in 1..=300u64 {
        e2.submit(&s, cmd(0, seq, (0, 0))).unwrap();
    }
    for seq in 1..=10u64 {
        assert_eq!(e2.submit(&s, cmd(0, seq, (0, 0))), Err(SubmitError::DuplicateSeq));
    }
    e2.step();
    let rec2 = &e2.applied_log()[0];
    assert_eq!(rec2.applied.len(), 10);
    assert_eq!(rec2.no_ops.len(), cap, "两类合计 ≤ 上限（恰好占满）");
    assert!(rec2.no_ops.iter().all(|n| n.reason == DropReason::OverCap), "drain 类占满，submit 全部截断");
    assert_eq!(
        e2.no_ops_truncated(),
        (290 - cap as u64) + 10,
        "截断计数 = drain 超出部分 + submit 超出剩余额度部分"
    );
}

/// Review Focus 5：迟到判定以引擎入队时刻相对当前逻辑 tick 截止计。
/// 人类席位宽限 10ms（决议 1：按角色取值）：截止后 5ms（< 10ms 宽限）→ 归入
/// 当前 tick（生效 tick = 当前逻辑 tick）；截止后 20ms（> 宽限）→ `Err(TooLate)`
/// 空操作，模拟不受影响。
#[test]
fn test_grace_window_command_attributed_to_current_tick() {
    // 默认 20 Hz → 50ms/tick；tick 0 截止 = 50ms；人类席位宽限 = 10ms
    let cfg = EngineConfig::default();

    // 截止后 5ms 到达（宽限内）→ 记入当前 tick（tick 0）
    let mut e = engine_with(cfg);
    let s0 = seat(&mut e, 0);
    e.inject_now(50 + 5);
    let late = cmd(0, 1, (1, 0));
    assert_eq!(e.submit(&s0, late.clone()), Ok(()), "宽限内到达必须收下");
    e.step();
    let rec = &e.applied_log()[0];
    assert_eq!(rec.tick, 0, "宽限内指令记入当前 tick（生效 tick），不记到达墙钟");
    assert_eq!(rec.applied, vec![late]);
    assert!(rec.no_ops.is_empty());

    // 宽限边界：恰在截止 + 人类宽限 10ms 到达仍算宽限内（≤ 口径）
    let mut e = engine_with(cfg);
    let s0 = seat(&mut e, 0);
    e.inject_now(50 + 10);
    assert_eq!(e.submit(&s0, cmd(0, 1, (1, 0))), Ok(()), "恰在宽限末端到达应收下");

    // 截止后 20ms 到达（宽限外）→ 空操作
    let mut e2 = engine_with(cfg);
    let s0 = seat(&mut e2, 0);
    e2.inject_now(50 + 20);
    let too_late = cmd(0, 1, (1, 0));
    assert_eq!(e2.submit(&s0, too_late.clone()), Err(SubmitError::TooLate), "宽限外必须判 TooLate");
    e2.step();
    let rec2 = &e2.applied_log()[0];
    assert!(rec2.applied.is_empty(), "宽限外指令不得生效");
    assert_eq!(
        rec2.no_ops,
        vec![NoOpRecord { player: 0, seq: 1, reason: DropReason::TooLate }],
        "宽限外必须记空操作"
    );
}

/// 全局约束 N=1：本 tick 收集的指令下 tick 生效——`submit` 不即时生效，
/// 在下一次 `step()` 的指令应用阶段按序生效并归档到该 tick。
#[test]
fn test_commands_apply_at_next_step_not_immediately() {
    let mut e = engine();
    let s0 = seat(&mut e, 0);
    let first = cmd(0, 1, (1, 0));
    e.submit(&s0, first.clone()).unwrap();
    assert!(e.applied_log().is_empty(), "submit 不得立即生效");

    e.step();
    assert_eq!(e.applied_log().len(), 1);
    assert_eq!(e.applied_log()[0].applied, vec![first], "下一 step 才生效");

    // step 之后收集的指令归下一 tick 的批次
    let second = cmd(0, 2, (2, 0));
    e.submit(&s0, second.clone()).unwrap();
    e.step();
    assert_eq!(e.applied_log().len(), 2);
    assert_eq!(e.applied_log()[1].tick, 1);
    assert_eq!(e.applied_log()[1].applied, vec![second], "第二批次挂 tick 1");
}

/// 全局约束：同 tick 批次内 (player, seq) 重复 → 后到者丢弃记空操作，先到者生效。
#[test]
fn test_duplicate_seq_dropped_noop() {
    let mut e = engine();
    let s0 = seat(&mut e, 0);
    let first = cmd(0, 7, (1, 0));
    e.submit(&s0, first.clone()).unwrap();
    let dup = cmd(0, 7, (9, 9)); // 同 (tick, player, seq)，后到
    assert_eq!(e.submit(&s0, dup.clone()), Err(SubmitError::DuplicateSeq));

    e.step();
    let rec = &e.applied_log()[0];
    assert_eq!(rec.applied, vec![first], "先到者生效");
    assert_eq!(
        rec.no_ops,
        vec![NoOpRecord { player: 0, seq: 7, reason: DropReason::DuplicateSeq }],
        "后到的同 seq 必须记空操作"
    );
}

/// 评审裁定（Finding 2）：per-seat `seq` 水位——跨 tick 重传（同 seq，甚至同 payload）
/// 幂等丢弃记空操作，世界不受影响；`seq=6` 正常生效；有/无重传两跑 `state_hash` 相等。
#[test]
fn test_resend_across_ticks_is_idempotent() {
    // 跑 A：tick 0 提交 seq=5；tick 1 网络重传 seq=5（同 payload）+ 提交 seq=6
    let mut a = engine();
    let a0 = seat(&mut a, 0);
    a.submit(&a0, cmd(0, 5, (1, 0))).unwrap();
    a.step();
    assert_eq!(a.applied_log()[0].applied, vec![cmd(0, 5, (1, 0))], "seq=5 在 tick 0 生效");

    let resend = cmd(0, 5, (1, 0)); // 同 seq 同 payload 的重传
    assert_eq!(
        a.submit(&a0, resend.clone()),
        Err(SubmitError::DuplicateSeq),
        "跨 tick 重发同 seq 必须幂等丢弃（水位只前进）"
    );
    a.submit(&a0, cmd(0, 6, (2, 0))).unwrap();
    a.step();

    let rec1 = &a.applied_log()[1];
    assert_eq!(rec1.tick, 1);
    assert_eq!(rec1.applied, vec![cmd(0, 6, (2, 0))], "seq=6 正常生效");
    assert_eq!(
        rec1.no_ops,
        vec![NoOpRecord { player: 0, seq: 5, reason: DropReason::DuplicateSeq }],
        "跨 tick 重发必须丢弃记空操作"
    );

    // 跑 B：同样输入但没有重传 → 生效集与世界完全一致（重传不改变模拟）
    let mut b = engine();
    let b0 = seat(&mut b, 0);
    b.submit(&b0, cmd(0, 5, (1, 0))).unwrap();
    b.step();
    b.submit(&b0, cmd(0, 6, (2, 0))).unwrap();
    b.step();
    assert!(b.applied_log()[1].no_ops.is_empty(), "无重传跑没有空操作");
    assert_eq!(a.applied_log()[1].applied, b.applied_log()[1].applied, "生效集一致");
    assert_eq!(a.state_hash(), b.state_hash(), "重传不得改变世界状态（两跑同哈希）");
}

/// Task 2 移交语义（决议 1）：step() 结束时执行算术的同一线程上，
/// 溢出事件旗标必须为 false（step 内 take 清旗标 + debug 断言）。
#[test]
fn test_step_leaves_overflow_flag_clean() {
    let _ = take_overflow_event(); // 清残留，保证断言起点干净
    let mut e = engine();
    let s0 = seat(&mut e, 0);
    e.submit(&s0, cmd(0, 1, (1, 0))).unwrap();
    e.step();
    assert!(!take_overflow_event(), "步进后溢出事件旗标必须为 false");
}

/// 配置默认值为协议常量：20 Hz、256 条/tick/席位、软超时 24000 tick。
/// 宽限不入引擎配置——按席位角色取值（决议 1，见 `engine::session`）。
#[test]
fn test_engine_config_defaults() {
    let cfg = EngineConfig::default();
    assert_eq!((cfg.tick_hz, cfg.cmd_cap_per_tick, cfg.soft_timeout_ticks), (20, 256, 24_000));
    assert_eq!(
        (HUMAN_PLAYER_GRACE_MS, BOT_PLAYER_GRACE_MS),
        (10, 0),
        "宽限按角色：human Player 10ms、Bot Player 0ms（设计明文「Bot 无额外宽限」）"
    );
}

// ---------------------------------------------------------------------------
// Task 6：会话边界（角色权限 / 宽限按角色 / 观察背压）——Review Focus 1/2 + 决议 1
// ---------------------------------------------------------------------------

/// Review Focus 2（权限）：旁观发指令一律拒、A 席位冒用 B 的 `player` 字段一律拒
/// （B 挂载与否都拒）、未挂载 Session 的 slot 提交一律拒、伪造会话（与挂载会话
/// 不符，如偷宽限）一律拒；越权一律不入世界、不记空操作（`Err(WrongRole)` 即
/// 协议违规信号，不污染权威账本）。合法席位不受影响。
#[test]
fn test_spectator_command_rejected() {
    let mut e = engine();
    let a = seat(&mut e, 0); // A = slot 0（人类参赛）
    let spec = Session::spectator(1);
    e.attach_session(spec.clone());

    // Spectator submit 一律拒
    assert_eq!(e.submit(&spec, cmd(1, 1, (0, 0))), Err(SubmitError::WrongRole), "旁观发指令一律拒");
    // A 席位冒用 B 的 player 字段一律拒（B 未挂载也拒）
    assert_eq!(e.submit(&a, cmd(2, 1, (0, 0))), Err(SubmitError::WrongRole), "A 冒用未挂载 B 一律拒");
    // B 已挂载也拒——冒用判定与 B 是否在线无关
    e.attach_session(Session::bot_player(2));
    assert_eq!(e.submit(&a, cmd(2, 1, (0, 0))), Err(SubmitError::WrongRole), "A 冒用已挂载 B 一律拒");
    // 未挂载 Session 的 slot 提交一律拒
    assert_eq!(
        e.submit(&Session::human_player(3), cmd(3, 1, (0, 0))),
        Err(SubmitError::WrongRole),
        "未挂载 Session 的 slot 提交一律拒"
    );
    // 伪造会话（与挂载会话不符，如偷宽限）一律拒；`obs_queue` 是传输句柄、
    // 不参与身份相等，伪造判定由 role/slot/grace 决定。
    let forged = Session {
        role: Role::Player,
        slot: 0,
        grace_ms: 0,
        is_human: false, // H5：Session 新增 is_human 字段（伪造会话非真人）
        obs_queue: std::sync::Arc::new(ObsQueue::new()),
    };
    assert_eq!(e.submit(&forged, cmd(0, 1, (0, 0))), Err(SubmitError::WrongRole), "伪造会话一律拒");

    // 越权一律不入世界、不记空操作
    e.step();
    let rec = &e.applied_log()[0];
    assert!(rec.applied.is_empty() && rec.no_ops.is_empty(), "越权提交不得进权威账本");

    // 合法席位照常生效（规则对人手与 Bot 同构）
    assert_eq!(e.submit(&a, cmd(0, 1, (0, 0))), Ok(()), "合法席位照常收下");
    e.step();
    assert_eq!(e.applied_log()[1].applied, vec![cmd(0, 1, (0, 0))]);
}

/// 决议 1（宽限按角色区分，设计明文「Bot 无额外宽限」）：human Player 10ms、
/// Bot Player 0ms。Bot 席位截止后 +1ms 即 TooLate；人类席位 +5ms 归当前 tick。
#[test]
fn test_role_grace_bot_vs_human() {
    // 20 Hz → 50ms/tick；tick 0 截止 = 50ms
    let mut e = engine();
    let bot = Session::bot_player(0);
    let human = Session::human_player(1);
    e.attach_session(bot.clone());
    e.attach_session(human.clone());

    // Bot：截止后 +1ms 即 TooLate（宽限 0，无额外宽限）
    e.inject_now(50 + 1);
    assert_eq!(e.submit(&bot, cmd(0, 1, (0, 0))), Err(SubmitError::TooLate), "Bot 席位截止后 +1ms 必须 TooLate");
    // 人类：截止后 +5ms 仍在 10ms 宽限内 → 归当前 tick
    e.inject_now(50 + 5);
    assert_eq!(e.submit(&human, cmd(1, 1, (0, 0))), Ok(()), "人类席位 +5ms 归当前 tick（10ms 宽限内）");

    e.step();
    let rec = &e.applied_log()[0];
    assert_eq!(rec.tick, 0, "人类宽限内指令记入当前 tick（生效 tick）");
    assert_eq!(rec.applied, vec![cmd(1, 1, (0, 0))]);
    assert_eq!(
        rec.no_ops,
        vec![NoOpRecord { player: 0, seq: 1, reason: DropReason::TooLate }],
        "Bot 迟到记空操作"
    );
}

/// Review Focus 1（慢消费者背压）：不消费观察队列跑 1000 tick——`step` 全部推进
/// （模拟永不阻塞/死锁，按步数断言、不碰墙钟），入队帧数 = 容量、返回 false
/// 帧数 = 淘汰次数；满则淘汰最旧帧（留最新帧）；消费者追上后恢复收帧。
#[test]
fn test_slow_consumer_never_blocks_tick() {
    let mut e = engine();
    let s0 = seat(&mut e, 0);
    let q = ObsQueue::new();
    let mut accepted = 0u64;
    let mut overflowed = 0u64;
    for t in 0..1000u64 {
        e.step();
        if e.push_observation(&q, obs(t)) {
            accepted += 1;
        } else {
            overflowed += 1;
        }
    }
    assert_eq!(e.world().tick, 1000, "1000 tick 全部完成——模拟绝不因慢消费者阻塞/死锁");
    assert_eq!(accepted, OBS_QUEUE_CAP as u64, "有界队列只收满容量");
    // H6：队列满时淘汰最旧帧并返回 false，返回 false 计淘汰次数
    assert_eq!(overflowed, 1000 - OBS_QUEUE_CAP as u64, "返回 false 次数 = 淘汰次数");
    assert_eq!(q.len(), OBS_QUEUE_CAP);

    // H6：满则淘汰最旧帧（帧为全量快照，最新帧价值最高）
    for t in (1000 - OBS_QUEUE_CAP as u64)..1000 {
        assert_eq!(q.pop().map(|o| o.tick), Some(t), "队列保留最新 OBS_QUEUE_CAP 帧");
    }
    assert_eq!(q.pop(), None, "队列已空");

    // 消费者追上 → 恢复收帧（背压是流量控制，不是单向死亡）
    assert!(e.push_observation(&q, obs(1000)), "消费者追上后必须恢复收帧");
    // 慢消费者不挡指令路径：模拟照常收指令
    assert_eq!(e.submit(&s0, cmd(0, 1, (1, 0))), Ok(()));
    e.step();
    assert_eq!(e.world().tick, 1001, "模拟继续推进");
}

// ---------------------------------------------------------------------------
// Task 18 fix：观察背压接线（宿主侧有界发送缓冲）——真实链路生产/消费对账
// ---------------------------------------------------------------------------

/// 宿主生产帧（run_headless 生产者同序：`build_observation` → `push_observation`
/// 到该席位队列）；返回 false = 满则淘汰最旧帧（H6 语义）。
fn push_frame(e: &Engine, s: &Session) -> bool {
    let frame = e.observation(s.slot, s.role.clone());
    e.push_observation(&s.obs_queue, frame)
}

/// 宿主路径（run_headless 生产者等价装配）**不消费**跑 N tick：每席位入队帧数
/// == [`OBS_QUEUE_CAP`]、淘汰次数逐一对账（`push_observation` 返回 false = 淘汰最旧帧）、
/// 模拟正常完成（绝不因慢消费者阻塞——背压淘汰旧帧、tick 不等）。
#[test]
fn test_host_push_backpressure_drops_and_never_blocks() {
    const TICKS: u64 = 10;
    let mut e = engine();
    let s0 = seat(&mut e, 0);
    let s1 = seat(&mut e, 1);

    // 开局首帧 + 每 tick `step()` 后推帧（run_headless 生产者同序）；消费者停摆不取。
    let mut accepted = 0u64;
    let mut dropped = 0u64;
    for s in [&s0, &s1] {
        if push_frame(&e, s) {
            accepted += 1;
        } else {
            dropped += 1;
        }
    }
    for _ in 0..TICKS {
        e.step();
        for s in [&s0, &s1] {
            if push_frame(&e, s) {
                accepted += 1;
            } else {
                dropped += 1;
            }
        }
    }

    // 各席位入队帧数 == 容量（有界发送缓冲）。
    assert_eq!(s0.obs_queue.len(), OBS_QUEUE_CAP, "席位 0 入队帧数 = 容量");
    assert_eq!(s1.obs_queue.len(), OBS_QUEUE_CAP, "席位 1 入队帧数 = 容量");
    // H6：返回值语义改为「未发生淘汰」，false 计淘汰次数（每席位推 TICKS+1 帧、
    // 留 CAP 容量、淘汰 (TICKS+1) - CAP 次）。
    assert_eq!(accepted, 2 * OBS_QUEUE_CAP as u64, "只收满容量");
    assert_eq!(
        dropped,
        2 * (TICKS + 1 - OBS_QUEUE_CAP as u64),
        "淘汰次数 = 推帧数 - 容量（满则淘汰最旧帧）"
    );
    // 模拟正常完成：不被慢消费者阻塞。
    assert_eq!(e.world().tick, TICKS, "N tick 全部完成");
    let _ = e.state_hash();
}

/// 内存连接出队宿主推送帧（Task 18 真链路消费端）：`recv_obs` 按 FIFO 取到宿主
/// 推的帧、队列空返回「暂无帧」、消费后可续取。
#[test]
fn test_memory_connection_dequeues_host_frames() {
    let mut e = engine();
    let s0 = seat(&mut e, 0);
    let q = s0.obs_queue.clone();
    let mut conn = connect_memory(&mut e, s0).expect("内存连接不应失败");

    // 宿主按序推 3 帧（帧 tick 100/101/102）。
    for tick in [100, 101, 102] {
        assert!(e.push_observation(&q, obs(tick)), "空队列必须收帧");
    }
    // recv_obs 按 FIFO 出队。
    for tick in [100, 101, 102] {
        let got = conn.recv_obs().expect("recv_obs 不应失败").expect("当帧应已入队");
        assert_eq!(got.tick, tick, "FIFO 按序出队");
    }
    // 队列空 = 暂无帧（非错误：宿主丢帧/未推时调用方按 tick 重试）。
    assert!(conn.recv_obs().expect("recv_obs 不应失败").is_none(), "队列空返回暂无帧");
    // 消费后可续取（背压是流量控制，不是单向死亡）。
    assert!(e.push_observation(&q, obs(103)), "消费后恢复收帧");
    assert_eq!(conn.recv_obs().expect("recv_obs 不应失败").expect("续帧应已入队").tick, 103);
}

// ---------------------------------------------------------------------------
// Task 12：引擎接线（⓪ 电力结算 → ① 指令应用 → ② 模拟步进；brief 测试交付物补齐）
// ---------------------------------------------------------------------------

/// 真数据表（测试即校验仓库内数据文件可加载且自洽；与 `data/factions/first.toml` 一致）。
const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");

/// 条目 ID 口径（`data/factions/first.toml`）。
const POWER_PLANT: ItemId = 3;
const REFINERY: ItemId = 4;
const VEHICLE: ItemId = 9;

fn rules() -> Ruleset {
    Ruleset::from_toml(FIRST_TOML).expect("data/factions/first.toml 应加载")
}

/// 实体构造（`pos` = 占地矩形左上角格；「其它」类实体：`deploy`/`miner` 均 `None`）。
fn ent(id: EntityId, owner: PlayerId, kind: ItemId, gx: i64, gy: i64) -> Entity {
    Entity {
        id,
        owner,
        kind,
        pos_x: Fixed(gx * COORD_SCALE),
        pos_y: Fixed(gy * COORD_SCALE),
        hp: 500,
        move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
        order: None,
        move_target: None,
        attack_target: None,
        attack_cooldown: 0,
        auto_attack: false,
        repairing: false,
        deploy: None,
        miner: None,
    }
}

/// 预置世界（`tick` 0、RNG 播 0、id 水位 = 实体数 + 1）：`Engine::new_with_world`
/// 缝合——宿主地图初始实体 / 测试夹具入口。
fn seeded_world(
    players: BTreeMap<PlayerId, PlayerState>,
    entities: Vec<Entity>,
    queues: BTreeMap<(PlayerId, ItemCategory), VecDeque<QueueEntry>>,
) -> WorldState {
    let mut ents = BTreeMap::new();
    for e in entities {
        ents.insert(e.id, e);
    }
    WorldState {
        tick: 0,
        rng: RngState(0),
        players,
        queues,
        entities: ents,
        map: MapState::new(0, 0, Vec::new(), BTreeMap::new()),
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 0,
    }
}

/// Task 12 引擎接线（brief 测试交付物）：`Engine::step` ② 的 `tick_production`
/// 消费 **⓪ 结算值**调制队列进度——两席位不同 power 桌面（席位 0 电厂充足档
/// 1000‰/tick、席位 1 只有精炼断电走地板 250‰/tick）同条目同 total，穿过
/// `Engine::step` 跑 3 tick，进度按各自 ⓪ 因子逐 tick 推进、进度差逐 tick 累积；
/// ⓪ 结算值逐 tick 经 [`Engine::power`] 可观察（`power` 字段构造 + 缓存接线同测）。
#[test]
fn test_step_wires_tick_production_with_power() {
    // 席位 0：电厂（+100 供电、0 需求）→ 充足档；席位 1：只有精炼（-60 耗电）
    // → 断电走规则表地板（low_power_floor_permille = 250，数据钉死）。
    let players = BTreeMap::from([
        (0, PlayerState { funds: 10_000 }),
        (1, PlayerState { funds: 10_000 }),
    ]);
    let entities = vec![ent(1, 0, POWER_PLANT, 0, 0), ent(2, 1, REFINERY, 4, 0)];
    // total = 700_000 = VEHICLE cost 700 × 1000‰（production 契约换算），3 tick 不完成。
    let entry = QueueEntry { item: VEHICLE, progress: 0, total: 700_000, paid: 0 };
    let queues = BTreeMap::from([
        ((0, ItemCategory::Vehicle), VecDeque::from([entry])),
        ((1, ItemCategory::Vehicle), VecDeque::from([entry])),
    ]);
    let mut e = Engine::new_with_world(EngineConfig::default(), seeded_world(players, entities, queues), small_map(), rules())
        .expect("构造引擎不应失败");
    assert_eq!(e.power(), None, "构造后 power 字段为 None（未经历 ⓪ 结算）");

    for _ in 0..3 {
        e.step(); // ⓪ 结算 → ② 队列推进（消费 ⓪ 因子）
    }
    assert_eq!(e.world().tick, 3, "3 tick 全部推进");
    assert_eq!(
        e.power(),
        Some(BTreeMap::from([
            (0, PowerState { supply: 100, demand: 0 }),
            (1, PowerState { supply: 0, demand: 60 }),
        ])),
        "⓪ 按席位结算：A 的电厂不给 B 供电"
    );
    let progress = |player: PlayerId| e.world().queues[&(player, ItemCategory::Vehicle)][0].progress;
    assert_eq!(progress(0), 3 * 4000, "充足档 4000‰/tick（全局速率 4×）× 3 tick");
    assert_eq!(
        progress(1),
        3 * 1000,
        "断电走地板 250‰ × 全局 4× = 1000‰/tick × 3 tick（含建筑/单位同罚口径）"
    );
    assert_eq!(progress(0) - progress(1), 9000, "进度差 = 两席位 ⓪ 因子差逐 tick 累积（队列真消费 ⓪ 结算值）");
}

/// Task 12 时序钉（brief 测试交付物，堵永真断言的坑）：**⓪ 先于 ①② 是结构性
/// 事实**——本 tick ② 完成出兵的实体（施工完成口径；`Place` 生效点同在 ⓪ 之后的
/// ①，Task 13 接线后天然同口径）出现在 ⓪ 已定格**之后** → 本 tick 结算**不追补**
/// 其供给、**下一 tick** 的 ⓪ 才计入。断言全程穿过 `Engine::step` 逐 tick 读
/// [`Engine::power`]，不许对不可变快照重断言。
#[test]
fn test_built_entity_counts_power_from_next_tick() {
    // 测试本地规则表：给可产出单位条目挂正供电（「⓪ 之后出现的实体何时计入」
    // 只看实体出现时点，与条目类别无关）。
    let mut rules = rules();
    rules.items.get_mut(&VEHICLE).expect("vehicle 条目应存在").power = 100;

    // 起点：已建电厂（+100，tick 开始时实体集合成员）+ 差 1 tick 进度的载具队列
    //（⓪ 全速 1000‰/tick → ② 首 tick 完成出兵建实体）。
    let players = BTreeMap::from([(0, PlayerState { funds: 10_000 })]);
    let entities = vec![ent(1, 0, POWER_PLANT, 0, 0)];
    let queues = BTreeMap::from([(
        (0, ItemCategory::Vehicle),
        VecDeque::from([QueueEntry { item: VEHICLE, progress: 699_000, total: 700_000, paid: 0 }]),
    )]);
    let mut e = Engine::new_with_world(EngineConfig::default(), seeded_world(players, entities, queues), small_map(), rules)
        .expect("构造引擎不应失败");

    // tick 0：⓪ 结算（只有已建电厂）→ ② 队列完成出兵（+100 供电实体出现）。
    e.step();
    assert_eq!(e.world().entities.len(), 2, "② 完成出兵（非永真前提：实体确实出现）");
    assert_eq!(
        e.power(),
        Some(BTreeMap::from([(0, PowerState { supply: 100, demand: 0 })])),
        "本 tick ⓪ 已定格在出兵之前——完成实体的供给不追补"
    );

    // tick 1：⓪ 结算含新实体。
    e.step();
    assert_eq!(
        e.power(),
        Some(BTreeMap::from([(0, PowerState { supply: 200, demand: 0 })])),
        "下一 tick 的 ⓪ 才计入供给（100 电厂 + 100 完成实体）"
    );
}

// ---------------------------------------------------------------------------
// Task 13：M1 经济闭环集成（apply_command 真派发；必办项①②③ + Place 时序姊妹钉）
// ---------------------------------------------------------------------------

/// 真地图（测试即校验仓库内数据文件可加载且自洽）。
const DUEL_64_TOML: &str = include_str!("../../../../data/maps/duel_64.toml");

/// 条目 ID 口径（`data/factions/first.toml`）。
const MCV: ItemId = 1;
const CONYARD: ItemId = 2;
const MINER: ItemId = 5;
const WAR_FACTORY: ItemId = 7;

/// duel_64 坐标口径（见 `data/maps/duel_64.toml`）：
/// - 席位 0 基地：MCV 锚点 (12, 29)，建造厂 3×2 占地 (12..14, 29..30) 可建；
/// - 电厂放置位 (16, 29)（2×2）、精炼放置位 (18, 29)（3×2），均全可建、互不重叠；
/// - 最近矿格 (9, 29)（距基地锚点 3 格）。
fn duel_map() -> MapData {
    MapData::from_toml(DUEL_64_TOML).expect("data/maps/duel_64.toml 应可加载")
}

/// 全实体能力不变量（必办项③红线）：`miner: Some ⟺ mine_ore`、`deploy: Some ⟺ 建造手段类`。
fn assert_capability_invariants(e: &Engine) {
    let rules = e.rules();
    for ent in e.world().entities.values() {
        let def = &rules.items[&ent.kind];
        assert_eq!(
            ent.miner.is_some(),
            def.mine_ore.is_some(),
            "miner: Some ⟺ mine_ore（实体 {}）",
            ent.id
        );
        assert_eq!(
            ent.deploy.is_some(),
            def.build_method().is_some(),
            "deploy: Some ⟺ 建造手段类（实体 {}）",
            ent.id
        );
    }
}

/// Task 12 时序钉的姊妹用例（**Place 路线**，决议 6）：`Place` 在 ① 指令应用相位
/// 生效、电力在 ⓪ 相位结算——放置生效的建筑本 tick 结算**不追补**其供给、
/// **下一 tick** 的 ⓪ 才计入（相位序天然保证，无需额外时序处理）。
/// 断言全程穿过 `Engine::step` 逐 tick 读 [`Engine::power`]，不许对快照重断言。
#[test]
fn test_place_counts_power_from_next_tick() {
    // 起点：已建电厂（+100，tick 开始时实体集合成员）+ 完成未放置的电厂。
    let players = BTreeMap::from([(0, PlayerState { funds: 10_000 })]);
    let entities = vec![ent(1, 0, POWER_PLANT, 12, 29)];
    let mut world = seeded_world(players, entities, BTreeMap::new());
    world.pending_placement = vec![(0, POWER_PLANT)];
    let mut e = Engine::new_with_world(EngineConfig::default(), world, duel_map(), rules())
        .expect("构造引擎不应失败");
    let s0 = seat(&mut e, 0);
    e.submit(
        &s0,
        PlayerCommand {
            player: 0,
            seq: 1,
            tick: 0,
            kind: CommandKind::Place { item: POWER_PLANT, at: GridPos { x: 6, y: 20 } },
        },
    )
    .expect("Place 应入队");

    // tick 0：⓪ 结算（只有已建电厂）→ ① Place 生效（实体出现，非永真前提）。
    e.step();
    assert_eq!(e.world().entities.len(), 2, "① Place 必须真建实体（非永真前提）");
    assert!(e.world().pending_placement.is_empty(), "放置即完成（消耗完成未放置条目）");
    assert_eq!(
        e.power(),
        Some(BTreeMap::from([(0, PowerState { supply: 100, demand: 0 })])),
        "本 tick ⓪ 已定格在 Place 之前——放置建筑供给不追补"
    );

    // tick 1：⓪ 结算含放置建筑。
    e.step();
    assert_eq!(
        e.power(),
        Some(BTreeMap::from([(0, PowerState { supply: 200, demand: 0 })])),
        "下一 tick 的 ⓪ 才计入供给（Place 路线与出兵路线同口径）"
    );
}

/// 必办项①（实体寻址派发）：`Deploy`/`CancelDeploy` 经 `apply_command` 真派发可达、
/// 转移表两条边生效（部署身份翻转 / 取消带血回退）；**归属过滤**——越权实体 id
/// 静默跳过（绝不冒充他人单位操作）。
#[test]
fn test_dispatch_deploy_cancel_and_ownership_filter() {
    let mut e = Engine::new(EngineConfig::default(), 0xA11_CE00, duel_map(), rules())
        .expect("构造引擎不应失败");
    let s0 = seat(&mut e, 0);

    // 越权：席位 0 对席位 1 的 MCV（id 1）发 Deploy → 世界不变（归属过滤）。
    e.submit(
        &s0,
        PlayerCommand { player: 0, seq: 1, tick: 0, kind: CommandKind::Deploy { unit: 1 } },
    )
    .expect("越权指令仍入队（应用阶段过滤，语义拒绝不改世界）");
    e.step();
    let foe = &e.world().entities[&1];
    assert_eq!(
        (foe.kind, foe.deploy),
        (MCV, Some(DeployState::McvMobile)),
        "越权部署必须无效（归属过滤静默跳过）"
    );

    // 部署边：自己的 MCV（id 0）→ 建造厂（在建），kind 原子翻转。
    e.submit(
        &s0,
        PlayerCommand { player: 0, seq: 2, tick: 0, kind: CommandKind::Deploy { unit: 0 } },
    )
    .expect("Deploy 应入队");
    e.step();
    let mine = &e.world().entities[&0];
    assert_eq!(mine.kind, CONYARD, "Deploy 派发到部署状态机（身份翻转）");
    // E6：BuildingUnderConstruction 增 orig（duel_64 席位 0 MCV 初始 (12,29)，未偏移）。
    assert_eq!(
        mine.deploy,
        Some(DeployState::BuildingUnderConstruction { progress: 1, from_item: MCV, orig: GridPos { x: 12, y: 29 } }),
        "原子归类「建造厂（在建）」，from_item 记来源 MCV（② 同 tick 施工 +1）"
    );

    // 取消边：带血回退 MCV、实体不销毁（取消 ≠ 击毁）。
    e.submit(
        &s0,
        PlayerCommand { player: 0, seq: 3, tick: 0, kind: CommandKind::CancelDeploy { unit: 0 } },
    )
    .expect("CancelDeploy 应入队");
    e.step();
    let mine = &e.world().entities[&0];
    assert_eq!(
        (mine.kind, mine.deploy),
        (MCV, Some(DeployState::McvMobile)),
        "CancelDeploy 派发可达：回退可机动 MCV（带当前血量）"
    );
    assert!(e.world().entities.contains_key(&0), "取消不销毁实体");
    assert_capability_invariants(&e);
}

/// 裁定（施工驱动 + 生产前置）穿 `Engine::step`：部署后 ② 每 tick 施工 +1、
/// **恰 `build_time` tick** 转「建造厂（完成）」；**在建期间 Build 语义失败拒绝**
///（不入队不扣资金——含「完成当 tick 的 ① 仍见在建」边界，① 先于 ②），
/// `applied` 留痕 = 语义空转（裁定：注入世界的指令、非成功断言）；完成后 Build
/// 放行；完成当 tick 电力**不追补**、下一 tick 的 ⓪ 才计入（既有口径不回归）。
#[test]
fn test_deploy_construction_progress_and_build_gate() {
    // 测试本地规则表：建造厂条目挂正供电（完成供给的观察面；真实表该值为 0）。
    let mut rules = rules();
    rules.items.get_mut(&CONYARD).expect("建造厂条目应存在").power = 100;
    let build_time = rules.items[&CONYARD].build_time;
    assert_eq!(build_time, 100, "first.toml 建造厂施工时长钉死 100 tick");

    let mut e = Engine::new(EngineConfig::default(), 0xC0_01_7E, duel_map(), rules)
        .expect("构造引擎不应失败");
    let s0 = seat(&mut e, 0);

    // 部署 → 在建（② 同 tick 施工 +1）。
    e.submit(&s0, PlayerCommand { player: 0, seq: 1, tick: 0, kind: CommandKind::Deploy { unit: 0 } })
        .expect("Deploy 应入队");
    e.step();
    // E6：BuildingUnderConstruction 增 orig。
    assert_eq!(
        e.world().entities[&0].deploy,
        Some(DeployState::BuildingUnderConstruction { progress: 1, from_item: MCV, orig: GridPos { x: 12, y: 29 } })
    );
    // 观察面（客户端据此禁产/画进度）：在建实体带 `constructing = 1/build_time`。
    let obs = e.observation(0, Role::Player);
    let cy = obs.entities.iter().find(|e| e.id == 0).expect("建造厂实体应可见");
    assert_eq!(
        cy.constructing,
        Some(ConstructionView { progress: 1, total: build_time }),
        "在建进度必须下发到观察面（否则客户端无法禁产，点击会被引擎静默拒）"
    );

    // 在建期间 Build 语义失败拒绝（applied 留痕、不入队不扣资金）。
    let funds0 = e.world().players[&0].funds;
    e.submit(
        &s0,
        PlayerCommand { player: 0, seq: 2, tick: 0, kind: CommandKind::Build { item: POWER_PLANT } },
    )
    .expect("Build 应入队（入队不等于有世界效果）");
    e.step();
    assert_eq!(e.applied_log()[1].applied.len(), 1, "语义空转仍记 applied（非成功断言）");
    assert!(e.world().queues.is_empty(), "在建期间 Build 不入队");
    assert_eq!(e.world().players[&0].funds, funds0, "在建期间 Build 不扣资金");

    // 逐 tick 前进到边界前（进度 = 步数；第 99 步后 progress 99 仍在建）。
    for _ in 0..97 {
        e.step();
    }
    // E6：BuildingUnderConstruction 增 orig。
    assert_eq!(
        e.world().entities[&0].deploy,
        Some(DeployState::BuildingUnderConstruction { progress: 99, from_item: MCV, orig: GridPos { x: 12, y: 29 } }),
        "边界前（恰差 1 tick）必须仍在建"
    );

    // 完成当 tick 的 ① 仍见在建（① 先于 ②）：Build 同 tick 仍拒。
    e.submit(
        &s0,
        PlayerCommand { player: 0, seq: 3, tick: 0, kind: CommandKind::Build { item: POWER_PLANT } },
    )
    .expect("Build 应入队");
    e.step(); // 第 100 步：① 拒 Build → ② 施工 100 → 转「完成」
    assert!(e.world().queues.is_empty(), "完成当 tick 的 ① 仍见在建（① 先于 ②）：Build 仍拒");
    assert_eq!(e.world().players[&0].funds, funds0, "同上：不扣资金");
    assert_eq!(
        e.world().entities[&0].deploy,
        Some(DeployState::BuildingComplete { from_item: MCV }),
        "恰 build_time tick 后转「建造厂（完成）」"
    );
    let obs = e.observation(0, Role::Player);
    assert!(
        obs.entities.iter().all(|e| e.constructing.is_none()),
        "完成后观察面不再带在建进度"
    );
    assert_eq!(
        e.power(),
        Some(BTreeMap::from([
            (0, PowerState { supply: 0, demand: 0 }),
            (1, PowerState { supply: 0, demand: 0 }),
        ])),
        "完成当 tick 电力不追补（⓪ 已定格在完成之前）"
    );

    // 下一 tick ⓪ 计入完成建造厂的供给。
    e.step();
    assert_eq!(
        e.power(),
        Some(BTreeMap::from([
            (0, PowerState { supply: 100, demand: 0 }),
            (1, PowerState { supply: 0, demand: 0 }),
        ])),
        "下一 tick 的 ⓪ 才计入完成建造厂供给（不回归既有口径）"
    );

    // 完成后 Build 放行（渐进扣款：第 1 tick 付 4 = 600 × 4000 / 600000）。
    e.submit(
        &s0,
        PlayerCommand { player: 0, seq: 4, tick: 0, kind: CommandKind::Build { item: POWER_PLANT } },
    )
    .expect("Build 应入队");
    e.step();
    assert_eq!(e.world().players[&0].funds, funds0 - 4, "完成后 Build 放行（渐进扣款，首 tick 付 4）");
    assert_eq!(
        e.world().queues[&(0, ItemCategory::Building)][0].item,
        POWER_PLANT,
        "完成后 Build 真入队"
    );
}

/// **M1 验收闸（成功标准 1 上半程）**：基地车部署 → 等施工完成 → 造电厂/精炼/
/// 车厂 → 出矿车 → 采矿 → 资金上涨，全链穿 `Engine::step`（⓪ 电力 → ① 指令
/// 应用 → ② 模拟步进）。同时钉死必办项③：地图初始实体与出兵创建的 `Entity`
/// 一律走 `initial_miner_state`/`initial_deploy_state` 建不变量
///（`miner: Some ⟺ mine_ore`）。车厂一步是生产前置（裁定）的必然要求：
/// 训载具（矿车）须有已完成车厂。
#[test]
fn test_mcv_deploy_mine_ore_refinery_economic_loop() {
    // 本用例只验证经济闭环；电力平衡（一座电厂不够全基地）由数据表 + 生产用例覆盖。
    // 这里把电厂供给调到 200，保证精炼 60 + 车厂 60 = 120 仍在充足档。
    let mut rules = rules();
    rules.items.get_mut(&POWER_PLANT).expect("电厂条目应存在").power = 200;
    let mut e = Engine::new(EngineConfig::default(), 0xDECAF00D, duel_map(), rules.clone())
        .expect("构造引擎不应失败");

    // ⓪ 开局（地图初始实体 materialize + 席位按数据表开局资金建立）。
    assert_eq!(e.world().entities.len(), 2, "两席位各 1 MCV（duel_64 initial）");
    let mcv = &e.world().entities[&0];
    assert_eq!((mcv.owner, mcv.kind), (0, MCV));
    assert_eq!(mcv.deploy, Some(DeployState::McvMobile), "MCV 初值走 initial_deploy_state");
    assert_eq!(mcv.miner, None, "MCV 无 mine_ore → miner None（不变量）");
    assert_eq!(
        e.world().players[&0].funds,
        rules.starting_funds,
        "席位资金 = 数据表开局资金（starting_funds）"
    );
    assert_capability_invariants(&e);

    let s0 = seat(&mut e, 0);

    // ① 部署：MCV（id 0）→ 建造厂（在建）。
    e.submit(&s0, PlayerCommand { player: 0, seq: 1, tick: 0, kind: CommandKind::Deploy { unit: 0 } })
        .expect("Deploy 应入队");
    e.step();
    let cy = &e.world().entities[&0];
    assert_eq!(cy.kind, CONYARD, "部署 = 身份翻转");
    assert_eq!(
        cy.deploy,
        Some(DeployState::BuildingUnderConstruction { progress: 1, from_item: MCV, orig: GridPos { x: 12, y: 29 } }),
        "原子归类「建造厂（在建）」（② 同 tick 施工 +1），from_item 记来源 MCV"
    );

    // ①′ 等施工完成（裁定：部署后变为建造厂（完成），才能展开建造）。
    for _ in 0..99 {
        e.step(); // 施工 2..100 → 第 100 tick 转「完成」
    }
    assert_eq!(
        e.world().entities[&0].deploy,
        Some(DeployState::BuildingComplete { from_item: MCV }),
        "恰 build_time（100）tick 后转「建造厂（完成）」"
    );

    // ② 造电厂（⓪ 电力闭环）：Build 入队（席位 × 类别）→ **渐进扣款**（随进度）→
    //    全速 cost/4 tick 完成 → 完成未放置（pending_placement）。
    e.submit(
        &s0,
        PlayerCommand { player: 0, seq: 2, tick: 0, kind: CommandKind::Build { item: POWER_PLANT } },
    )
    .expect("Build 应入队");
    e.step(); // 生产 tick 1/150（全局速率 4×；① 入队同 tick ② 即推进）
    assert_eq!(
        e.world().players[&0].funds,
        rules.starting_funds - 4,
        "建造按进度扣款（首 tick 付 4 = 600 × 4000 / 600000）"
    );
    for _ in 0..148 {
        e.step(); // 生产 tick 2..149
    }
    assert_eq!(
        e.world().queues[&(0, ItemCategory::Building)][0].progress,
        596_000,
        "全速 4000‰/tick（无需求 = 充足档；全局速率 4×）"
    );
    assert!(e.world().pending_placement.is_empty(), "未完成不得进完成未放置");
    e.step(); // 生产 tick 150 → 完成
    assert_eq!(e.world().pending_placement, vec![(0, POWER_PLANT)], "建筑走「完成未放置」");
    e.submit(
        &s0,
        PlayerCommand {
            player: 0,
            seq: 3,
            tick: 0,
            kind: CommandKind::Place { item: POWER_PLANT, at: GridPos { x: 16, y: 29 } },
        },
    )
    .expect("Place 应入队");
    e.step();
    assert_eq!(e.world().entities[&2].kind, POWER_PLANT, "放置电厂（id 2）");

    // ③ 造精炼：Build → 全速（电厂 +100 供电）500 tick → 完成未放置 → 放置 (18, 29)。
    e.submit(
        &s0,
        PlayerCommand { player: 0, seq: 4, tick: 0, kind: CommandKind::Build { item: REFINERY } },
    )
    .expect("Build 应入队");
    e.step(); // 生产 tick 1/500（电厂 +100 供电 → 充足档，全局速率 4×）
    assert_eq!(
        e.world().players[&0].funds,
        rules.starting_funds - 600 - 4,
        "电厂已按进度付清 600 + 精炼首 tick 付 4"
    );
    for _ in 0..498 {
        e.step(); // 生产 tick 2..499
    }
    assert_eq!(
        e.world().queues[&(0, ItemCategory::Building)][0].progress,
        1_996_000,
        "全速 4000‰/tick（电厂充足档，队列真消费 ⓪ 结算值）"
    );
    assert!(e.world().pending_placement.is_empty(), "未完成不得进完成未放置");
    e.step(); // 生产 tick 500 → 完成
    assert!(
        e.world().queues.get(&(0, ItemCategory::Building)).is_none(),
        "队列清空即移除键（键存在 ⟺ 队列非空）"
    );
    assert_eq!(e.world().pending_placement, vec![(0, REFINERY)], "精炼进完成未放置");
    e.submit(
        &s0,
        PlayerCommand {
            player: 0,
            seq: 5,
            tick: 0,
            kind: CommandKind::Place { item: REFINERY, at: GridPos { x: 18, y: 29 } },
        },
    )
    .expect("Place 应入队");
    e.step();
    let refinery = &e.world().entities[&3];
    assert_eq!((refinery.owner, refinery.kind), (0, REFINERY), "放置创建实体（id 3）");
    assert_eq!(refinery.deploy, None, "普通建筑无部署链");
    assert!(e.world().pending_placement.is_empty());

    // ④ 造车厂（生产前置：训载具须有**已完成**车厂——裁定）→ 放置 (22, 29)。
    e.submit(
        &s0,
        PlayerCommand { player: 0, seq: 6, tick: 0, kind: CommandKind::Build { item: WAR_FACTORY } },
    )
    .expect("Build 应入队");
    e.step(); // 生产 tick 1/500
    assert_eq!(
        e.world().players[&0].funds,
        rules.starting_funds - 600 - 2_000 - 4,
        "已付：电厂 600 + 精炼 2000 + 车厂首 tick 4"
    );
    for _ in 0..498 {
        e.step(); // 生产 tick 2..499
    }
    assert!(e.world().pending_placement.is_empty(), "未完成不得进完成未放置");
    e.step(); // 生产 tick 500 → 完成
    assert_eq!(e.world().pending_placement, vec![(0, WAR_FACTORY)], "车厂进完成未放置");
    e.submit(
        &s0,
        PlayerCommand {
            player: 0,
            seq: 7,
            tick: 0,
            kind: CommandKind::Place { item: WAR_FACTORY, at: GridPos { x: 22, y: 29 } },
        },
    )
    .expect("Place 应入队");
    e.step();
    assert_eq!(e.world().entities[&4].kind, WAR_FACTORY, "放置车厂（id 4）");
    assert_eq!(
        e.power(),
        Some(BTreeMap::from([
            (0, PowerState { supply: 200, demand: 60 }),
            (1, PowerState { supply: 0, demand: 0 }),
        ])),
        "放置当 tick ⓪ 已定格：车厂需求自下一 tick 计入（本 tick 仍只有精炼 60）"
    );

    // ⑤ 出矿车：Train 入队（载具队列）→ cost/4 tick → 出兵创建实体（id 5）。
    e.submit(
        &s0,
        PlayerCommand { player: 0, seq: 8, tick: 0, kind: CommandKind::Train { item: MINER } },
    )
    .expect("Train 应入队");
    e.step(); // 生产 tick 1/350（供 200 ≥ 需 120 → 充足档，全局速率 4×）
    assert_eq!(
        e.power(),
        Some(BTreeMap::from([
            (0, PowerState { supply: 200, demand: 120 }),
            (1, PowerState { supply: 0, demand: 0 }),
        ])),
        "下一 tick ⓪ 计入车厂需求（精炼 60 + 车厂 60）"
    );
    assert_eq!(
        e.world().players[&0].funds,
        rules.starting_funds - 600 - 2_000 - 2_000 - 4,
        "已付：600+2000+2000 付清 + 矿车首 tick 4"
    );
    for _ in 0..348 {
        e.step(); // 生产 tick 2..349
    }
    assert_eq!(e.world().entities.len(), 5, "未完成不得出兵（非永真前提）");
    e.step(); // 生产 tick 350 → 出兵
    assert_eq!(e.world().entities.len(), 6, "出兵创建实体（席位最小 id 锚点出兵）");
    let miner = &e.world().entities[&5];
    assert_eq!((miner.owner, miner.kind), (0, MINER));
    assert!(miner.miner.is_some(), "出兵走 initial_miner_state 建不变量（必办项③）");
    assert_capability_invariants(&e);

    // ⑥ 采矿闭环：自动寻矿 → 真实行程 → 采集 → 返精炼卸货 → 资金上涨（矿脉储量递减）。
    //    矿车 8 tick/格：基地→矿 13 格 + 采集 60 tick（capacity 300 / 每 tick 5）
    //    + 回精炼 9 格 ≈ 236 tick/车；跑 1600 tick 足够 ≥3 车满载入账。
    let cap = i64::from(
        rules.items[&MINER].mine_ore.expect("矿车能力在数据表").capacity,
    );
    let funds_before = e.world().players[&0].funds;
    let ore_before: u64 = e.world().map.ore_amounts.values().map(|&a| u64::from(a)).sum();
    for _ in 0..1_600 {
        e.step();
    }
    let funds_after = e.world().players[&0].funds;
    let mined = funds_after - funds_before;
    assert!(mined >= 3 * cap, "采矿卸货入账：资金必须上涨（至少 3 车满载，实际 {mined}）");
    assert_eq!(mined % cap, 0, "卸货按满载整车入账（capacity = {cap} 整数倍，实际 {mined}）");
    let ore_after: u64 = e.world().map.ore_amounts.values().map(|&a| u64::from(a)).sum();
    assert!(ore_after < ore_before, "矿脉储量必须递减（采集真发生）");
    assert_capability_invariants(&e);
}

// ===========================================================================
// PF5：观察帧矿量每 20 tick 全量一次（Q10）
// ===========================================================================

fn ore_map_engine() -> Engine {
    let mut map = small_map();
    map.ore[0] = 500;
    Engine::new(EngineConfig::default(), 7, map, Ruleset::default()).expect("构造引擎")
}

/// 连续 40 tick 的观察中恰好 2 帧 `ore` 非空（tick 0 与 20），`ore_tick` 始终指向最近全量 tick。
#[test]
fn test_ore_sent_every_20_ticks() {
    let mut e = ore_map_engine();
    let mut non_empty = 0usize;
    for t in 0..40u64 {
        let obs = e.observation(0, Role::Player);
        assert_eq!(obs.tick, t, "观察 tick = 世界 tick");
        assert_eq!(obs.ore_tick, t - t % 20, "tick {t} ore_tick 指向最近全量 tick");
        if obs.ore.is_empty() {
            assert_eq!(t % 20 != 0, true, "非全量帧 tick {t} 必须空 ore");
        } else {
            non_empty += 1;
            assert_eq!(t % 20, 0, "只有全量 tick 带 ore（实际 tick {t}）");
            assert_eq!(obs.ore.len(), 1, "全量帧带全部矿格");
            assert_eq!(obs.ore[0].amount, 500);
        }
        e.step();
    }
    assert_eq!(non_empty, 2, "连续 40 tick 恰好 2 帧 ore 非空");
}

/// 首帧（tick 0）与新接入旁观者首帧（任意 tick）`ore` 必非空。
#[test]
fn test_ore_full_on_first_frame_and_after_reconnect() {
    let mut e = ore_map_engine();
    let first = e.observation(0, Role::Player);
    assert_eq!(first.tick, 0);
    assert_eq!(first.ore_tick, 0);
    assert!(!first.ore.is_empty(), "首帧必须带全量矿量");
    for _ in 0..7 {
        e.step();
    }
    assert_eq!(e.world().tick, 7);
    let regular = e.observation(9, Role::Spectator);
    assert!(regular.ore.is_empty(), "非全量 tick 常规帧 ore 为空");
    assert_eq!(regular.ore_tick, 0, "最近全量 tick = 0");
    let fresh = e.observation_full_ore(9, Role::Spectator);
    assert_eq!(fresh.tick, 7);
    assert_eq!(fresh.ore_tick, 7, "新接入首帧强制全量，ore_tick = 当前 tick");
    assert!(!fresh.ore.is_empty(), "旁观新接入首帧 ore 非空");
}
