//! Task 4/6 集成：tick 循环与指令入队（排序 / 上限 / 宽限）+ 会话边界
//!（角色权限 / 宽限按角色 / 观察背压）。
//!
//! 覆盖：规约 M0-REGRESSION 5/7 + Review Focus 1/2/5（慢消费者背压、旁观/越权、
//! 宽限与日志归属）+ 全局约束（N=1 下 tick 生效、同 seq 丢弃记空操作、步进后
//! 溢出旗标为 false）+ 决议 1（宽限按角色区分）。
//! 时间一律走 `inject_now` 注入逻辑时钟——测试不碰墙钟（规约硬规则）。

use std::collections::{BTreeMap, VecDeque};

use engine::{
    take_overflow_event, CommandKind, DropReason, EconomySummary, Engine, EngineConfig, Entity,
    EntityId, Fixed, GridPos, ItemCategory, ItemId, MapState, MoveIntegrator, NoOpRecord, ObsQueue,
    Observation, PlayerCommand, PlayerId, PlayerState, PowerState, QueueEntry, Role, RngState,
    Ruleset, Session, SubmitError, WorldState, BOT_PLAYER_GRACE_MS, COORD_SCALE,
    HUMAN_PLAYER_GRACE_MS, OBS_QUEUE_CAP,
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
    Engine::new(
        cfg,
        0xDEAD_BEEF_CAFE_F00D,
        MapState { cells: vec![0; 16], ore_amounts: std::collections::BTreeMap::new() },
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

/// 观察帧夹具（空壳字段；观察内容语义属 Task 15 过滤管线）。
fn obs(tick: u64) -> Observation {
    Observation {
        tick,
        you: 0,
        entities: vec![],
        economy: EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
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
    // 伪造会话（与挂载会话不符，如偷宽限）一律拒
    let forged = Session { role: Role::Player, slot: 0, grace_ms: 0 };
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
/// 帧数 = 溢出数；队列保持 FIFO 留最旧帧（丢新帧）；消费者追上后恢复收帧。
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
    assert_eq!(overflowed, 1000 - OBS_QUEUE_CAP as u64, "返回 false 帧数 = 溢出数");
    assert_eq!(q.len(), OBS_QUEUE_CAP);

    // 丢新帧语义：队列留下的是最早的 OBS_QUEUE_CAP 帧（FIFO）
    for t in 0..OBS_QUEUE_CAP as u64 {
        assert_eq!(q.pop().map(|o| o.tick), Some(t), "队列保持 FIFO，留最旧帧");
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
        map: MapState { cells: Vec::new(), ore_amounts: BTreeMap::new() },
        pending_placement: Vec::new(),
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
    // 席位 0：电厂（+100 供电、0 需求）→ 充足档；席位 1：只有精炼（-50 耗电）
    // → 断电走规则表地板（low_power_floor_permille = 250，数据钉死）。
    let players = BTreeMap::from([
        (0, PlayerState { funds: 10_000 }),
        (1, PlayerState { funds: 10_000 }),
    ]);
    let entities = vec![ent(1, 0, POWER_PLANT, 0, 0), ent(2, 1, REFINERY, 4, 0)];
    // total = 700_000 = VEHICLE cost 700 × 1000‰（production 契约换算），3 tick 不完成。
    let entry = QueueEntry { item: VEHICLE, progress: 0, total: 700_000 };
    let queues = BTreeMap::from([
        ((0, ItemCategory::Vehicle), VecDeque::from([entry])),
        ((1, ItemCategory::Vehicle), VecDeque::from([entry])),
    ]);
    let mut e = Engine::new_with_world(EngineConfig::default(), seeded_world(players, entities, queues), rules())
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
            (1, PowerState { supply: 0, demand: 50 }),
        ])),
        "⓪ 按席位结算：A 的电厂不给 B 供电"
    );
    let progress = |player: PlayerId| e.world().queues[&(player, ItemCategory::Vehicle)][0].progress;
    assert_eq!(progress(0), 3 * 1000, "充足档 1000‰/tick × 3 tick");
    assert_eq!(progress(1), 3 * 250, "断电走地板 250‰/tick × 3 tick（含建筑/单位同罚口径）");
    assert_eq!(progress(0) - progress(1), 2250, "进度差 = 两席位 ⓪ 因子差逐 tick 累积（队列真消费 ⓪ 结算值）");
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
        VecDeque::from([QueueEntry { item: VEHICLE, progress: 699_000, total: 700_000 }]),
    )]);
    let mut e = Engine::new_with_world(EngineConfig::default(), seeded_world(players, entities, queues), rules)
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
