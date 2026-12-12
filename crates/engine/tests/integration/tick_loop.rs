//! Task 4 集成：tick 循环与指令入队（排序 / 上限 / 宽限）。
//!
//! 覆盖：规约 M0-REGRESSION 5/7 + Review Focus 5（宽限与日志归属）+
//! 全局约束（N=1 下 tick 生效、同 seq 丢弃记空操作、步进后溢出旗标为 false）。
//! 时间一律走 `inject_now` 注入逻辑时钟——测试不碰墙钟（规约硬规则）。

use engine::{
    take_overflow_event, CommandKind, DropReason, Engine, EngineConfig, GridPos, MapState,
    NoOpRecord, PlayerCommand, Ruleset, SubmitError,
};

/// 构造席位指令。`tick` 为客户端对齐提示字段，入队判定不读它
/// （设计：迟到以引擎入队时刻判定，不以客户端本地墙钟为准）。
fn cmd(player: u8, seq: u64, to: (i32, i32)) -> PlayerCommand {
    PlayerCommand {
        player,
        seq,
        tick: 0,
        kind: CommandKind::Move { to: GridPos { x: to.0, y: to.1 } },
    }
}

fn engine_with(cfg: EngineConfig) -> Engine {
    Engine::new(cfg, 0xDEAD_BEEF_CAFE_F00D, MapState { cells: vec![0; 16] }, Ruleset::default())
        .expect("构造引擎不应失败")
}

fn engine() -> Engine {
    engine_with(EngineConfig::default())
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
    for c in &shuffled {
        a.submit(c.clone()).expect("同 tick 未超上限的指令都应入队");
    }
    a.step();

    let mut b = engine();
    for c in &ordered {
        b.submit(c.clone()).expect("按序到达同样应入队");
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
        for &s in order {
            e.submit(cmd(0, s, ((s % 16) as i32, (s / 16) as i32)))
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
    for s in 1..=2048u64 {
        f.submit(cmd(0, s, (0, 0))).expect("≤ 硬护栏 2048 条应入队");
    }
    assert_eq!(
        f.submit(cmd(0, 2049, (0, 0))),
        Err(SubmitError::OverCap),
        "第 2049 条必须被硬内存护栏拒收"
    );

    // 上限是「每 tick 每席位」：席位 0 超限不影响席位 1（席位 1 指令照常生效）
    let mut g = engine_with(cfg);
    for s in 1..=257 {
        g.submit(cmd(0, s, (0, 0))).unwrap();
    }
    let other = cmd(1, 1, (1, 1));
    g.submit(other.clone()).unwrap();
    g.step();
    let rec = &g.applied_log()[0];
    assert_eq!(rec.applied.iter().filter(|c| c.player == 0).map(|c| c.seq).collect::<Vec<_>>(), minimal);
    assert_eq!(rec.applied.last(), Some(&other), "其它席位指令照常生效");
}

/// Review Focus 5：迟到判定以引擎入队时刻相对当前逻辑 tick 截止计。
/// 截止后 5ms（< 10ms 宽限）→ 归入当前 tick（生效 tick = 当前逻辑 tick）；
/// 截止后 20ms（> 宽限）→ `Err(TooLate)` 空操作，模拟不受影响。
#[test]
fn test_grace_window_command_attributed_to_current_tick() {
    // 默认 20 Hz → 50ms/tick；tick 0 截止 = 50ms；宽限 grace_ms = 10ms
    let cfg = EngineConfig::default();

    // 截止后 5ms 到达（宽限内）→ 记入当前 tick（tick 0）
    let mut e = engine_with(cfg);
    e.inject_now(50 + 5);
    let late = cmd(0, 1, (1, 0));
    assert_eq!(e.submit(late.clone()), Ok(()), "宽限内到达必须收下");
    e.step();
    let rec = &e.applied_log()[0];
    assert_eq!(rec.tick, 0, "宽限内指令记入当前 tick（生效 tick），不记到达墙钟");
    assert_eq!(rec.applied, vec![late]);
    assert!(rec.no_ops.is_empty());

    // 宽限边界：恰在截止 + grace_ms 到达仍算宽限内（≤ 口径）
    let mut e = engine_with(cfg);
    e.inject_now(50 + 10);
    assert_eq!(e.submit(cmd(0, 1, (1, 0))), Ok(()), "恰在宽限末端到达应收下");

    // 截止后 20ms 到达（宽限外）→ 空操作
    let mut e2 = engine_with(cfg);
    e2.inject_now(50 + 20);
    let too_late = cmd(0, 1, (1, 0));
    assert_eq!(e2.submit(too_late.clone()), Err(SubmitError::TooLate), "宽限外必须判 TooLate");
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
    let first = cmd(0, 1, (1, 0));
    e.submit(first.clone()).unwrap();
    assert!(e.applied_log().is_empty(), "submit 不得立即生效");

    e.step();
    assert_eq!(e.applied_log().len(), 1);
    assert_eq!(e.applied_log()[0].applied, vec![first], "下一 step 才生效");

    // step 之后收集的指令归下一 tick 的批次
    let second = cmd(0, 2, (2, 0));
    e.submit(second.clone()).unwrap();
    e.step();
    assert_eq!(e.applied_log().len(), 2);
    assert_eq!(e.applied_log()[1].tick, 1);
    assert_eq!(e.applied_log()[1].applied, vec![second], "第二批次挂 tick 1");
}

/// 全局约束：同 tick 批次内 (player, seq) 重复 → 后到者丢弃记空操作，先到者生效。
#[test]
fn test_duplicate_seq_dropped_noop() {
    let mut e = engine();
    let first = cmd(0, 7, (1, 0));
    e.submit(first.clone()).unwrap();
    let dup = cmd(0, 7, (9, 9)); // 同 (tick, player, seq)，后到
    assert_eq!(e.submit(dup.clone()), Err(SubmitError::DuplicateSeq));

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
    a.submit(cmd(0, 5, (1, 0))).unwrap();
    a.step();
    assert_eq!(a.applied_log()[0].applied, vec![cmd(0, 5, (1, 0))], "seq=5 在 tick 0 生效");

    let resend = cmd(0, 5, (1, 0)); // 同 seq 同 payload 的重传
    assert_eq!(
        a.submit(resend.clone()),
        Err(SubmitError::DuplicateSeq),
        "跨 tick 重发同 seq 必须幂等丢弃（水位只前进）"
    );
    a.submit(cmd(0, 6, (2, 0))).unwrap();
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
    b.submit(cmd(0, 5, (1, 0))).unwrap();
    b.step();
    b.submit(cmd(0, 6, (2, 0))).unwrap();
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
    e.submit(cmd(0, 1, (1, 0))).unwrap();
    e.step();
    assert!(!take_overflow_event(), "步进后溢出事件旗标必须为 false");
}

/// 配置默认值为协议常量：20 Hz、10ms 宽限、256 条/tick/席位、软超时 24000 tick。
#[test]
fn test_engine_config_defaults() {
    let cfg = EngineConfig::default();
    assert_eq!(
        (cfg.tick_hz, cfg.grace_ms, cfg.cmd_cap_per_tick, cfg.soft_timeout_ticks),
        (20, 10, 256, 24_000)
    );
}
