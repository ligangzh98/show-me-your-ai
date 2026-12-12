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

/// 规约 M0-REGRESSION 7（M0 硬顶）：单 tick 单席位超 256 条 → 第 257 条
/// `Err(OverCap)` 丢弃记空操作；其余席位不受影响；模拟与「从未收到第 257 条」一致。
#[test]
fn test_command_cap_per_tick_drops_excess() {
    let cfg = EngineConfig::default(); // cmd_cap_per_tick = 256
    let mut e = engine_with(cfg);
    for seq in 1..=256 {
        e.submit(cmd(0, seq, (0, 0))).expect("前 256 条应入队");
    }
    let extra = cmd(0, 257, (9, 9));
    assert_eq!(e.submit(extra.clone()), Err(SubmitError::OverCap), "第 257 条必须被拒");
    // 上限是「每 tick 每席位」：其它席位不受影响
    let other = cmd(1, 1, (1, 1));
    assert_eq!(e.submit(other.clone()), Ok(()));

    e.step();
    let rec = &e.applied_log()[0];
    assert_eq!(rec.applied.iter().filter(|c| c.player == 0).count(), 256);
    assert!(!rec.applied.contains(&extra), "被拒指令不得生效");
    assert_eq!(rec.applied.last(), Some(&other), "其它席位指令照常生效");
    assert_eq!(
        rec.no_ops,
        vec![NoOpRecord { player: 0, seq: 257, reason: DropReason::OverCap }],
        "超限必须记空操作"
    );

    // 「模拟不受影响」：生效序列与世界与「从未收到第 257 条」完全一致
    // （no_ops 是丢弃审计记录，e 有而 b 无——这正是「丢弃记空操作」本身）
    let mut b = engine_with(cfg);
    for seq in 1..=256 {
        b.submit(cmd(0, seq, (0, 0))).unwrap();
    }
    b.submit(cmd(1, 1, (1, 1))).unwrap();
    b.step();
    assert_eq!(e.applied_log()[0].applied, b.applied_log()[0].applied);
    assert!(b.applied_log()[0].no_ops.is_empty());
    assert_eq!(e.state_hash(), b.state_hash());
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
