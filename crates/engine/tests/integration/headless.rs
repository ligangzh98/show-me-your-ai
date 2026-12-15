//! Task 7 集成：无头宿主装配 + 内存 echo Bot（**M0 验收闸**）。
//!
//! 覆盖：
//! - [`test_m0_headless_engine_echo`]（M0 闸）：headless 装配路径起 2 个内存
//!   echo Bot 跑 200 tick——同 seed 两跑逐 tick 哈希一致（三件套 ① 两跑一致）→
//!   日志落盘 → `replay` 逐 tick 哈希一致（三件套 ② 重放一致），且 echo 指令
//!   逐 tick 进日志（走通「收观察→发指令→进日志」链路，三件套 ③ 覆盖单测配套）。
//! - [`test_memory_connection_echo_chain`]：bot_sdk 内存连接（`connect_memory`）
//!   全链路——宿主推帧（`push_frame`：`build_observation` → `push_observation`
//!   入席位 [`ObsQueue`]）→ `recv_obs` **出队**观察帧（Task 18 fix：帧经宿主侧
//!   有界发送缓冲）→ echo `send` → `flush_to` 提交 → `step` → `append_tick`，
//!   日志账本每席位每 tick 恰一条指令，回放哈希逐 tick 一致。
//!
//! 全程逻辑时钟、内存接口；不碰墙钟、不起真实 TCP（真实 TCP 仅手动冒烟）。

use std::path::PathBuf;

use bot_sdk::{connect_memory, EchoBot};
use engine::{
    m0_map, m0_meta, m0_rules, replay, run_headless, CommandKind, CommandLog, Engine,
    EngineConfig, HeadlessBot, PlayerCommand, Session,
};

const SEED: u64 = 0xDEAD_BEEF_CAFE_F00D;

fn log_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("engine_headless_{name}_{}.jsonl", std::process::id()))
}

/// 两个内存 echo Bot 的席位装配（Bot 会话：宽限 0ms，见 `crate::session`）。
fn echo_seats() -> Vec<(Session, Box<dyn HeadlessBot>)> {
    vec![
        (Session::bot_player(0), Box::new(EchoBot::new(0))),
        (Session::bot_player(1), Box::new(EchoBot::new(1))),
    ]
}

/// 宿主生产帧（`run_headless` 生产者同序）：`Engine::observation`（过滤管线）
/// → `Engine::push_observation` 入该席位 [`ObsQueue`]（满则丢新帧、模拟永不阻塞）。
fn push_frame(engine: &Engine, s: &Session) -> bool {
    let frame = engine.observation(s.slot, s.role.clone());
    engine.push_observation(&s.obs_queue, frame)
}

/// **M0 验收闸**：headless 装配 2 个内存 echo Bot 跑 200 tick——
/// ① 同 seed 两跑逐 tick `state_hash` 全等；② 日志落盘且 `replay` 逐 tick
/// 哈希一致；③ echo 链路（收观察→发指令→进日志）逐 tick 可见：每 tick 每
/// 席位恰一条无害 `Stop` 进权威日志、无空操作。
#[test]
fn test_m0_headless_engine_echo() {
    let cfg = EngineConfig::default();
    let ticks: u64 = 200;

    // 三件套 ①：同 seed 两跑逐 tick 哈希一致（两跑日志分别落盘）。
    let path_a = log_path("m0_echo_a");
    let sum_a = run_headless(cfg, SEED, ticks, &path_a, echo_seats(), m0_map(), m0_rules(), engine::TeamAssignment::default())
        .expect("第一跑不应失败");
    let path_b = log_path("m0_echo_b");
    let sum_b = run_headless(cfg, SEED, ticks, &path_b, echo_seats(), m0_map(), m0_rules(), engine::TeamAssignment::default())
        .expect("第二跑不应失败");
    assert_eq!(sum_a.hashes.len(), ticks as usize, "逐 tick 哈希齐套");
    assert_eq!(sum_a.hashes, sum_b.hashes, "同 seed 两跑必须逐 tick 哈希一致");

    // echo 链路：收观察→发指令→进日志——每 tick 每席位恰一条 `Stop`，无空操作。
    let log = CommandLog::open(&path_a, &sum_a.meta).expect("日志应可加载（头部/完整性校验通过）");
    let records: Vec<_> = log.ticks().into_iter().map(|r| r.expect("open 已全量校验")).collect();
    assert_eq!(records.len(), ticks as usize);
    for (t, rec) in records.iter().enumerate() {
        assert_eq!(rec.tick, t as u64, "账本按生效 tick 连续");
        assert_eq!(rec.applied.len(), 2, "tick {t} 应有 2 条 echo 指令进日志");
        assert!(rec.no_ops.is_empty(), "tick {t} 不应有空操作");
        for cmd in &rec.applied {
            assert_eq!(
                cmd.kind,
                CommandKind::Stop { units: Vec::new() },
                "echo 只发无害 Stop（空选择集）"
            );
        }
        assert_eq!((rec.applied[0].player, rec.applied[1].player), (0, 1), "规范序 player 升序");
    }

    // 三件套 ②：重放逐 tick 哈希一致（seed 取自日志头）。
    let out = replay(&log, &cfg, &m0_map(), &m0_rules()).expect("回放不应失败");
    assert_eq!(out.hashes, sum_a.hashes, "replay 必须逐 tick 哈希一致");

    let _ = std::fs::remove_file(&path_a);
    let _ = std::fs::remove_file(&path_b);
}

/// 内存连接全链路（决议 2 集成测试主路径）：`connect_memory` 挂载会话并绑定
/// 席位 [`ObsQueue`] → 宿主推帧（开局首帧 + 每 tick `step()` 后，[`push_frame`]）
/// → `recv_obs` **出队**当 tick 观察帧（Task 18 fix：帧经宿主侧有界发送缓冲，
/// M0 空图 → 无实体、无席位经济）→ echo `send`
/// → `flush_to` 提交进引擎（会话校验同 TCP 路径）→ `step` → `append_tick`，
/// 日志账本每席位每 tick 恰一条指令，且回放哈希逐 tick 一致。
#[test]
fn test_memory_connection_echo_chain() {
    let cfg = EngineConfig::default();
    let seed: u64 = 0x0123_4567_89AB_CDEF;
    let ticks: u64 = 8;

    let mut engine = Engine::new(cfg, seed, m0_map(), m0_rules()).expect("构造引擎不应失败");
    let s0 = Session::bot_player(0);
    let s1 = Session::bot_player(1);
    let mut c0 = connect_memory(&mut engine, s0.clone()).expect("内存连接不应失败");
    let mut c1 = connect_memory(&mut engine, s1.clone()).expect("内存连接不应失败");
    let mut e0 = EchoBot::new(0);
    let mut e1 = EchoBot::new(1);

    let path = log_path("m0_mem_chain");
    let mut log = CommandLog::create(&path, &m0_meta(seed, &cfg)).expect("创建日志不应失败");
    let mut hashes = Vec::new();

    // 宿主生产者：开局推首帧（tick 0 状态）。
    assert!(push_frame(&engine, &s0), "空队列必须收帧");
    assert!(push_frame(&engine, &s1), "空队列必须收帧");

    for t in 0..ticks {
        // 消费者：出队当 tick 观察帧（真帧：tick = 世界 tick、you = 席位；M0 空图无实体）。
        let o0 = c0.recv_obs().expect("recv_obs 不应失败").expect("当 tick 帧应已入队");
        assert_eq!((o0.tick, o0.you), (t, 0), "观察 tick = 世界 tick（逐帧推进）、you = 席位");
        assert!(o0.entities.is_empty(), "M0 空图观察无实体");
        let o1 = c1.recv_obs().expect("recv_obs 不应失败").expect("当 tick 帧应已入队");
        assert_eq!((o1.tick, o1.you), (t, 1));

        // 发指令（echo：无害 Stop，seq 严格递增）。
        c0.send(e0.reply(&o0)).expect("send 不应失败");
        c1.send(e1.reply(&o1)).expect("send 不应失败");

        // 宿主侧：提交进引擎（N=1）→ 步进 → 权威账本落盘。
        c0.flush_to(&mut engine).expect("提交不应失败");
        c1.flush_to(&mut engine).expect("提交不应失败");
        engine.step();
        // 宿主生产者：`step()` 后推新帧（消费跟上时必收）。
        assert!(push_frame(&engine, &s0), "消费跟上时必须收帧");
        assert!(push_frame(&engine, &s1), "消费跟上时必须收帧");
        let rec = engine.applied_log().last().expect("step() 必归档一条 TickRecord");
        assert_eq!(rec.applied.len(), 2, "tick {t} 每席位一条 echo 指令进日志");
        log.append_tick(rec).expect("追加 tick 不应失败");
        hashes.push(engine.state_hash());
    }

    // 回放哈希逐 tick 一致（内存链路产生的日志可复现）。
    // PF7：日志按 20 tick 批量 flush；测试内运行中的日志落盘前先显式收尾（drop 触发 flush）。
    drop(log);
    let opened = CommandLog::open(&path, &m0_meta(seed, &cfg)).expect("日志应可加载");
    let replayed = replay(&opened, &cfg, &m0_map(), &m0_rules()).expect("回放不应失败");
    assert_eq!(replayed.hashes, hashes, "内存链路日志回放必须逐 tick 哈希一致");

    let _ = std::fs::remove_file(&path);
}

/// echo Bot 指令契约：`seq` 严格递增（从 1 起）、`player` = 席位、`tick` 跟随观察。
#[test]
fn test_echo_bot_seq_strictly_increasing() {
    let mut bot = EchoBot::new(3);
    let obs = engine::Observation {
        tick: 7,
        you: 3,
        entities: vec![],
        economy: engine::EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
        production: vec![],
        pending_placement: vec![],
        ore: vec![],
        ore_tick: 7,
        spectator_economy: None,
        end_state: None,
        delta: None,
        allies: vec![],
        alive_players: vec![],
        eliminated: vec![],
    };
    let seqs: Vec<u64> = (0..3)
        .map(|_| {
            let cmd: PlayerCommand = bot.reply(&obs);
            assert_eq!(cmd.player, 3);
            assert_eq!(cmd.tick, 7, "cmd.tick 跟随观察（对齐提示字段）");
            cmd.seq
        })
        .collect();
    assert_eq!(seqs, vec![1, 2, 3], "seq 严格递增");
}

/// 5 席图 + 5 个 echo 会话：宿主能开局、日志头带队伍、逐 tick 哈希齐套。
#[test]
fn test_headless_five_seats_runs_and_meta_has_teams() {
    use engine::{load_data, TeamAssignment};
    use std::path::Path;

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/maps/arena_128_5p.toml");
    let (map, rules) = load_data(&path).expect("加载 5 席基准图");
    let seats: Vec<(Session, Box<dyn HeadlessBot>)> = (0..5u8)
        .map(|s| (Session::bot_player(s), Box::new(EchoBot::new(s)) as Box<dyn HeadlessBot>))
        .collect();
    let teams = TeamAssignment::ffa(5);
    let out = log_path("five_seats");
    let summary = run_headless(
        EngineConfig::default(),
        SEED,
        20,
        &out,
        seats,
        map,
        rules,
        teams,
    )
    .expect("5 席无头对局不应失败");
    assert_eq!(summary.meta.teams, vec![0, 1, 2, 3, 4], "日志头必须带队伍配置");
    assert_eq!(summary.hashes.len(), 20, "逐 tick 哈希齐套");
    let _ = std::fs::remove_file(&out);
}

// ===========================================================================
// PF6/PF7：账本内存上界与日志 flush
// ===========================================================================

fn tick_record(tick: u64) -> engine::TickRecord {
    engine::TickRecord {
        tick,
        applied: vec![],
        no_ops: vec![],
        disconnected: vec![],
    }
}

/// PF6：宿主配置下跑 2000 tick 后，CommandLog 不保留内存条目、Engine 只保留最后一条。
#[test]
fn test_host_does_not_retain_tick_records() {
    let cfg = EngineConfig { keep_applied_log: false, ..EngineConfig::default() };
    let seed: u64 = 0x5EED_0006;
    let path = log_path("pf6_retain");
    let meta = m0_meta(seed, &cfg);
    let mut engine = Engine::new(cfg, seed, m0_map(), m0_rules()).expect("构造引擎");
    let mut log = CommandLog::create(&path, &meta).expect("创建日志");
    for _ in 0..2000 {
        engine.step();
        let rec = engine.last_tick_record().expect("每 tick 必有最后一条记录");
        log.append_tick(rec).expect("追加日志");
    }
    assert_eq!(log.ticks().len(), 0, "宿主路径 CommandLog 不保留内存条目");
    assert_eq!(engine.applied_log().len(), 1, "宿主配置 Engine 只保留最后一条");
    assert_eq!(engine.last_tick_record().expect("最后一条").tick, 1999);
    drop(log);
    let _ = std::fs::remove_file(&path);
}

/// PF6：同一局生成的 `.ndjson` 日志逐字节不变（create 与 create_with_memory 对比，
/// 落盘内容与内存是否保留无关）。
#[test]
fn test_log_file_unchanged() {
    let cfg = EngineConfig::default();
    let seed: u64 = 0x5EED_0007;
    let meta = m0_meta(seed, &cfg);
    let path_a = log_path("pf6_bytes_a");
    let path_b = log_path("pf6_bytes_b");
    let records: Vec<_> = (0..25).map(tick_record).collect();
    {
        let mut a = CommandLog::create(&path_a, &meta).expect("创建 a");
        for r in &records {
            a.append_tick(r).expect("append a");
        }
        a.flush().expect("flush a");
    }
    {
        let mut b = CommandLog::create_with_memory(&path_b, &meta).expect("创建 b");
        for r in &records {
            b.append_tick(r).expect("append b");
        }
        assert_eq!(b.ticks().len(), 25, "create_with_memory 保留内存副本");
        b.flush().expect("flush b");
    }
    let bytes_a = std::fs::read(&path_a).expect("读 a");
    let bytes_b = std::fs::read(&path_b).expect("读 b");
    assert_eq!(bytes_a, bytes_b, "日志文件逐字节相同");
    let _ = std::fs::remove_file(&path_a);
    let _ = std::fs::remove_file(&path_b);
}

/// PF7：写 25 tick 后未满批量窗口但 drop `CommandLog` → 文件包含全部 25 条 tick。
#[test]
fn test_log_flushed_on_end_and_drop() {
    let meta = m0_meta(0x5EED_0008, &EngineConfig::default());
    let path = log_path("pf7_drop");
    {
        let mut log = CommandLog::create(&path, &meta).expect("创建日志");
        for t in 0..25 {
            log.append_tick(&tick_record(t)).expect("append");
        }
        // 25 不是 20 的倍数：依赖 Drop 兜底 flush。
    }
    let content = std::fs::read_to_string(&path).expect("读日志");
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 26, "头部 1 行 + 25 条 tick 记录");
    let opened = CommandLog::open(&path, &meta).expect("完整日志应可加载");
    assert_eq!(opened.ticks().len(), 25);
    let _ = std::fs::remove_file(&path);
}

/// PF7：写满 20 tick 时触发批量 flush，文件含 20 条 tick 记录（19 tick 不断言）。
#[test]
fn test_log_flush_interval() {
    let meta = m0_meta(0x5EED_0009, &EngineConfig::default());
    let path = log_path("pf7_interval");
    let mut log = CommandLog::create(&path, &meta).expect("创建日志");
    for t in 0..19 {
        log.append_tick(&tick_record(t)).expect("append 19");
    }
    // 19 tick 时文件可能未刷（不断言内容）。
    log.append_tick(&tick_record(19)).expect("append 20");
    let content = std::fs::read_to_string(&path).expect("读日志");
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 21, "第 20 tick 后必须刷盘（头部 1 + 20 条）");
    drop(log);
    let _ = std::fs::remove_file(&path);
}
