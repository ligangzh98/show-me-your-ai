//! M0 回归冒烟：指令日志与回放（规约 M0-REGRESSION 1/2/3/4/6）。
//!
//! 覆盖：日志头部 7 字段缺一即拒（`MissingField`）、尾部截断拒绝（`Truncated`，
//! 加载期就拒、不产生任何哈希）、版本篡改拒绝（`VersionMismatch`，不「尽力兼容」）、
//! 同 seed 两跑逐 tick `state_hash` 全等、空操作日志回放哈希 == 原局；另补
//! 校验码篡改拒绝（`ChecksumMismatch`）、tick 行 JSON 往返与含指令日志回放一致，
//! 以及 no_ops 落盘（含 reason）与回放稳定（no_ops 不扰动世界）、`TickRecord`
//! 行往返（reason 枚举序列化往返）。
//! 全程 `inject_now`/逻辑时间；日志文件名用测试名区分，不依赖墙钟。

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use engine::{
    replay, CommandKind, CommandLog, DropReason, Engine, EngineConfig, GridPos, LogError, LogMeta,
    MapData, NoOpRecord, PlayerCommand, Ruleset, Session, SubmitError, TickRecord, LOG_FORMAT,
};

const SEED: u64 = 0xDEAD_BEEF_CAFE_F00D;

fn meta() -> LogMeta {
    LogMeta {
        seed: SEED,
        engine_version: "0.1.0".to_string(),
        // 真哈希口径（replay 元数据门禁逐项比对 `map.hash()` / `rules.hash()`）。
        ruleset_hash: Ruleset::default().hash(),
        map_hash: map().hash(),
        tick_hz: 20,
        coord_scale: 1024,
        unit_table_version: 1,
        teams: Vec::new(),
        log_format: LOG_FORMAT,
    }
}

fn map() -> MapData {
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

fn log_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("engine_m0_smoke_{name}_{}.jsonl", std::process::id()))
}

/// 跑一局无指令对局并逐 tick 落日志；返回逐 tick 状态哈希（每 tick 步进后）。
fn run_and_log(path: &Path, ticks: u64) -> Vec<[u8; 32]> {
    let cfg = EngineConfig::default();
    let mut engine = Engine::new(cfg, SEED, map(), Ruleset::default()).expect("构造引擎不应失败");
    let mut log = CommandLog::create(path, &meta()).expect("创建日志不应失败");
    let mut hashes = Vec::new();
    for _ in 0..ticks {
        engine.step();
        let rec = engine.applied_log().last().expect("step() 必归档一条 TickRecord");
        log.append_tick(rec).expect("追加 tick 不应失败");
        hashes.push(engine.state_hash());
    }
    hashes
}

/// 手拼头部 JSON（用于缺字段/控制组夹具）；`skip` 为要省略的字段名。
/// `log_format` 为**末字段**（测试按 `,"log_format":N` 定位删除）。
fn header_json(meta: &LogMeta, skip: Option<&str>) -> String {
    let fields: [(&str, String); 8] = [
        ("seed", meta.seed.to_string()),
        ("engine_version", format!("{:?}", meta.engine_version)),
        ("ruleset_hash", format!("{:?}", meta.ruleset_hash)),
        ("map_hash", format!("{:?}", meta.map_hash)),
        ("tick_hz", meta.tick_hz.to_string()),
        ("coord_scale", meta.coord_scale.to_string()),
        ("unit_table_version", meta.unit_table_version.to_string()),
        ("log_format", meta.log_format.to_string()),
    ];
    let body: Vec<String> = fields
        .iter()
        .filter(|(k, _)| Some(*k) != skip)
        .map(|(k, v)| format!("\"{k}\":{v}"))
        .collect();
    format!("{{{}}}", body.join(","))
}

/// 规约 M0-REGRESSION 1：头部 7 字段逐一缺失 → `MissingField(字段名)`，缺一即拒；
/// 全字段在位（控制组）→ 加载通过。
#[test]
fn test_m0_log_header_contains_all_meta() {
    let names = [
        "seed",
        "engine_version",
        "ruleset_hash",
        "map_hash",
        "tick_hz",
        "coord_scale",
        "unit_table_version",
        "log_format",
    ];
    for name in names {
        let path = log_path(&format!("header_missing_{name}"));
        fs::write(&path, format!("{}\n", header_json(&meta(), Some(name)))).unwrap();
        match CommandLog::open(&path, &meta()) {
            Err(LogError::MissingField(f)) => assert_eq!(f, name, "缺字段报错须点名字段"),
            other => panic!("缺字段 {name} 必须 MissingField 拒绝，得到 {other:?}"),
        }
        let _ = fs::remove_file(&path);
    }

    // 控制组：8 字段全在 → 加载成功（空日志合法：0 条 tick）
    let path = log_path("header_full");
    fs::write(&path, format!("{}\n", header_json(&meta(), None))).unwrap();
    let log = CommandLog::open(&path, &meta()).expect("全字段头部必须加载成功");
    assert!(log.ticks().is_empty());
    let _ = fs::remove_file(&path);
}

/// 规约 M0-REGRESSION 2：尾部截断（砍掉 3 整行并留残行 = 追加中途断电的字节形态）
/// → `open` 一律 `Err(Truncated)`；加载期就拒绝，自然不产生任何哈希、不得跑半截模拟。
#[test]
fn test_log_truncated_replay_reject() {
    let path = log_path("truncated");
    run_and_log(&path, 10);

    // 行序：0 = 头部，1..=10 = tick 0..9。截点落进 tick 7 行内部（尾部丢 3 整行 + 1 残行）。
    let content = fs::read_to_string(&path).unwrap();
    let nl: Vec<usize> = content.match_indices('\n').map(|(i, _)| i).collect();
    let cut = nl[7] + 1 + 3;
    let f = OpenOptions::new().write(true).open(&path).unwrap();
    f.set_len(cut as u64).unwrap();
    drop(f);

    match CommandLog::open(&path, &meta()) {
        Err(LogError::Truncated) => {}
        other => panic!("截断日志必须 Err(Truncated) 拒绝加载，得到 {other:?}"),
    }
    // 「不产生任何哈希」：open 已拒绝 → 压根拿不到 CommandLog，回放无从谈起。
    let _ = fs::remove_file(&path);
}

/// 规约 M0-REGRESSION 3：篡改头部 `engine_version` → `VersionMismatch` 拒绝加载
/// （不「尽力兼容」跑旧版语义）。
#[test]
fn test_replay_version_mismatch_rejected() {
    let path = log_path("version_mismatch");
    run_and_log(&path, 2);
    let content = fs::read_to_string(&path).unwrap();
    let tampered = content
        .replacen("\"engine_version\":\"0.1.0\"", "\"engine_version\":\"9.9.9\"", 1);
    fs::write(&path, &tampered).unwrap();
    match CommandLog::open(&path, &meta()) {
        Err(LogError::VersionMismatch) => {}
        other => panic!("版本篡改必须 VersionMismatch 拒绝，得到 {other:?}"),
    }
    let _ = fs::remove_file(&path);
}

/// 日志格式版本门禁（修正轮）：`log_format` 显式字段，独立于 crate 版本的隐式
/// 纪律——① 手改头部 `log_format` → `VersionMismatch`；② 删键 →
/// `MissingField("log_format")`；③ 伪造「旧格式完整日志」（`log_format:1` +
/// 缺 `disconnected` 键的**合法**旧行，crc 同步）→ **`VersionMismatch` 而非
/// `Truncated`**（先判版本再判截断——版本门禁不许被行级判定误报成截断）；
/// ④ 版本通过的日志真截断（残行）仍 `Truncated`（版本门禁与截断判定的先后序
/// 用例钉死，既有截断用例不弱化）。
#[test]
fn test_log_format_version_gate() {
    // ① 手改 log_format 值 → VersionMismatch。
    let path = log_path("format_gate_tamper");
    run_and_log(&path, 2);
    let content = fs::read_to_string(&path).unwrap();
    let tampered = content.replacen("\"log_format\":3", "\"log_format\":1", 1);
    assert_ne!(tampered, content, "前提：头部必须含 \"log_format\":3");
    fs::write(&path, &tampered).unwrap();
    match CommandLog::open(&path, &meta()) {
        Err(LogError::VersionMismatch) => {}
        other => panic!("log_format 不符必须 VersionMismatch，得到 {other:?}"),
    }

    // ② 删键 → MissingField("log_format")（既有缺键语义，不得误报）。
    let deleted = content.replacen(",\"log_format\":3", "", 1);
    assert_ne!(deleted, content, "前提：log_format 应为头部末字段（按 ,\"log_format\":N 定位）");
    fs::write(&path, &deleted).unwrap();
    match CommandLog::open(&path, &meta()) {
        Err(LogError::MissingField("log_format")) => {}
        other => panic!("缺 log_format 键必须 MissingField(\"log_format\")，得到 {other:?}"),
    }
    let _ = fs::remove_file(&path);

    // ③ 伪造「旧格式完整日志」：log_format:1 头部 + 缺 disconnected 键的合法旧行
    //    （crc 同步）→ 版本门禁先行：VersionMismatch 而非 Truncated。
    let path = log_path("format_gate_v1");
    let v1 = LogMeta { log_format: 1, ..meta() };
    let body = r#"{"t":0,"cmds":[],"no_ops":[]}"#;
    let h = blake3::hash(body.as_bytes());
    let crc = u64::from_be_bytes(h.as_bytes()[0..8].try_into().expect("blake3 恒 32 字节"));
    let old_line = format!(r#"{{"t":0,"cmds":[],"no_ops":[],"crc":{crc}}}"#);
    fs::write(&path, format!("{}\n{old_line}\n", header_json(&v1, None))).unwrap();
    match CommandLog::open(&path, &meta()) {
        Err(LogError::VersionMismatch) => {}
        other => panic!("旧格式日志必须 VersionMismatch（不得误报 Truncated），得到 {other:?}"),
    }
    let _ = fs::remove_file(&path);

    // ④ 先后序钉死：版本通过的日志，真截断（残行）仍 Truncated。
    let path = log_path("format_gate_trunc");
    run_and_log(&path, 3);
    let content = fs::read_to_string(&path).unwrap();
    fs::write(&path, &content[..content.len() - 3]).unwrap();
    match CommandLog::open(&path, &meta()) {
        Err(LogError::Truncated) => {}
        other => panic!("真截断仍必须 Truncated（版本门禁先过），得到 {other:?}"),
    }
    let _ = fs::remove_file(&path);
}

/// 规约 M0-REGRESSION 4：同 seed 两跑（空指令）→ 逐 tick `state_hash` 全等；
/// 且哈希逐 tick 前进（空局非静止假绿）。
#[test]
fn test_m0_two_run_identical_seed_empty_commands() {
    let cfg = EngineConfig::default();
    let mut a = Engine::new(cfg, SEED, map(), Ruleset::default()).unwrap();
    let mut b = Engine::new(cfg, SEED, map(), Ruleset::default()).unwrap();
    let mut ha = Vec::new();
    let mut hb = Vec::new();
    for _ in 0..10 {
        a.step();
        ha.push(a.state_hash());
        b.step();
        hb.push(b.state_hash());
    }
    assert_eq!(ha, hb, "同 seed 两跑逐 tick 哈希必须全等");
    assert_ne!(ha[0], ha[1], "空局哈希也必须逐 tick 前进（RNG/tick 入哈希）");
}

/// 规约 M0-REGRESSION 6：空操作日志（每 tick 一条、无指令）回放的逐 tick 哈希 == 原局。
#[test]
fn test_m0_replay_empty_log_yield_same_hash() {
    let path = log_path("replay_empty");
    let cfg = EngineConfig::default();
    let mut engine = Engine::new(cfg, SEED, map(), Ruleset::default()).unwrap();
    let mut log = CommandLog::create(&path, &meta()).unwrap();
    let mut run_hashes = Vec::new();
    for _ in 0..5 {
        engine.step();
        let rec = engine.applied_log().last().unwrap();
        log.append_tick(rec).unwrap();
        run_hashes.push(engine.state_hash());
    }
    drop(log);

    let opened = CommandLog::open(&path, &meta()).unwrap();
    let replayed = replay(&opened, &cfg, &map(), &Ruleset::default()).unwrap();
    assert_eq!(replayed.hashes.len(), 5);
    assert_eq!(replayed.hashes, run_hashes, "空操作日志回放的逐 tick 哈希必须 == 原局");
    let _ = fs::remove_file(&path);
}

/// 篡改 tick 行内容（有效 JSON、crc 未同步）→ `ChecksumMismatch` 拒绝加载。
#[test]
fn test_log_checksum_mismatch_rejected() {
    let path = log_path("checksum");
    run_and_log(&path, 3);
    let content = fs::read_to_string(&path).unwrap();
    // 改 tick 1 行的 t 字段（行内容变、校验码不变 → crc 不符）
    let tampered = content.replacen("\"t\":1,\"cmds\"", "\"t\":9,\"cmds\"", 1);
    assert_ne!(tampered, content, "夹具必须真的篡改到内容");
    fs::write(&path, &tampered).unwrap();
    match CommandLog::open(&path, &meta()) {
        Err(LogError::ChecksumMismatch) => {}
        other => panic!("内容篡改必须 ChecksumMismatch 拒绝，得到 {other:?}"),
    }
    let _ = fs::remove_file(&path);
}

/// 文件格式与指令 JSON 往返：头部一行 meta、每 tick 一行
/// `{"t","cmds","no_ops","crc"}`；`ticks()` 还原出与写入完全一致的账本
/// （含各 CommandKind 形态、空操作空槽）。
#[test]
fn test_log_tick_line_roundtrip_commands() {
    let path = log_path("roundtrip");
    let cmds_tick0 = vec![
        PlayerCommand {
            player: 0,
            seq: 1,
            tick: 0,
            kind: CommandKind::Move { units: vec![3, 4], to: GridPos { x: 3, y: -4 } },
        },
        PlayerCommand {
            player: 1,
            seq: 1,
            tick: 0,
            kind: CommandKind::Mine { units: vec![5], target: Some(GridPos { x: 42, y: 7 }) },
        },
    ];
    let cmds_tick1 = vec![
        PlayerCommand {
            player: 0,
            seq: 2,
            tick: 1,
            kind: CommandKind::Mine { units: vec![], target: None },
        },
        PlayerCommand { player: 1, seq: 2, tick: 1, kind: CommandKind::Resign },
    ];
    let rec0 = TickRecord {
        tick: 0,
        applied: cmds_tick0.clone(),
        no_ops: Vec::new(),
        disconnected: Vec::new(),
    };
    let rec1 = TickRecord {
        tick: 1,
        applied: cmds_tick1.clone(),
        no_ops: Vec::new(),
        disconnected: Vec::new(),
    };

    let mut log = CommandLog::create(&path, &meta()).unwrap();
    log.append_tick(&rec0).unwrap();
    log.append_tick(&rec1).unwrap();
    drop(log);

    // 格式定死：头部一行 + 每 tick 一行
    // `{"t":..,"cmds":[..],"no_ops":[..],"disconnected":[..],"crc":..}`
    let content = fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 3, "头部 1 行 + tick 2 行");
    for key in [
        "\"seed\":",
        "\"engine_version\":",
        "\"ruleset_hash\":",
        "\"map_hash\":",
        "\"tick_hz\":",
        "\"coord_scale\":",
        "\"unit_table_version\":",
        "\"log_format\":",
    ] {
        assert!(lines[0].contains(key), "头部必须含 {key}");
    }
    assert!(lines[1].starts_with("{\"t\":0,\"cmds\":["), "tick 行形状 {{\"t\":..,\"cmds\":[..]}}");
    assert!(lines[1].ends_with('}'), "tick 行以 }} 收尾");
    assert!(lines[1].contains(",\"no_ops\":["), "tick 行必须带空操作槽位");
    assert!(lines[1].contains(",\"disconnected\":["), "tick 行必须带离场事件槽位");
    assert!(lines[1].contains(",\"crc\":"), "tick 行必须带校验码字段");

    // 往返全等（严格整数通道 + 规范序序列化的实质断言）
    let opened = CommandLog::open(&path, &meta()).unwrap();
    let ticks = opened.ticks();
    assert_eq!(ticks.len(), 2);
    assert_eq!(*ticks[0].as_ref().expect("tick 0 必 Ok"), rec0);
    assert_eq!(*ticks[1].as_ref().expect("tick 1 必 Ok"), rec1);
    let _ = fs::remove_file(&path);
}

/// seed + 含指令日志 → 逐 tick 状态一致（回放走同一条生效路径，账本逐 tick 比对）。
#[test]
fn test_replay_commands_log_reproduce_run() {
    let path = log_path("replay_cmds");
    let cfg = EngineConfig::default();
    let map = map();
    let mut engine = Engine::new(cfg, SEED, map.clone(), Ruleset::default()).unwrap();
    let seats = [Session::human_player(0), Session::human_player(1)];
    for s in &seats {
        engine.attach_session(s.clone());
    }
    let mut log = CommandLog::create(&path, &meta()).unwrap();
    let mut run_hashes = Vec::new();
    let mut seq = 0u64;
    for i in 0..5u64 {
        // 每 tick 给两个席位各投一条（乱序到达不影响账本：应用序 = player → seq）
        for player in [1u8, 0u8] {
            seq += 1;
            engine
                .submit(
                    &seats[player as usize],
                    PlayerCommand {
                        player,
                        seq,
                        tick: i,
                        kind: CommandKind::Move {
                            units: vec![],
                            to: GridPos { x: i as i32, y: player as i32 },
                        },
                    },
                )
                .unwrap();
        }
        engine.step();
        let rec = engine.applied_log().last().unwrap();
        log.append_tick(rec).unwrap();
        run_hashes.push(engine.state_hash());
    }
    drop(log);

    let opened = CommandLog::open(&path, &meta()).unwrap();
    assert!(
        opened.ticks().iter().any(|r| r.as_ref().map(|rec| !rec.applied.is_empty()).unwrap_or(false)),
        "夹具日志必须含真实指令（非空跑）"
    );
    let replayed = replay(&opened, &cfg, &map, &Ruleset::default()).unwrap();
    assert_eq!(replayed.hashes, run_hashes, "含指令日志回放的逐 tick 哈希必须 == 原局");
    let _ = fs::remove_file(&path);
}

/// Task 5 修正：no_ops 必须落盘（含 reason），且回放哈希与原局逐 tick 相等
/// （no_ops 不扰动世界——回放只消费 `cmds`）。构造一局含超限丢弃（cap=1 规范序
/// 丢更大 seq → OverCap）与重复 seq（DuplicateSeq）空操作的对局。
#[test]
fn test_no_ops_recorded_and_replay_stable() {
    let path = log_path("no_ops_stable");
    let cfg = EngineConfig { cmd_cap_per_tick: 1, ..EngineConfig::default() };
    let map = map();
    let mut engine = Engine::new(cfg, SEED, map.clone(), Ruleset::default()).unwrap();
    let seats = [Session::human_player(0), Session::human_player(1)];
    for s in &seats {
        engine.attach_session(s.clone());
    }
    let mut log = CommandLog::create(&path, &meta()).unwrap();
    let mut run_hashes = Vec::new();
    let cmd = |player, seq, tick| PlayerCommand {
        player,
        seq,
        tick,
        kind: CommandKind::Stop { units: vec![] },
    };

    // tick 0：(0,1) 生效；(0,2) 超限规范序丢弃（cap=1 → OverCap）；
    // (0,1) 重发 → DuplicateSeq 空操作。三条都进 TickRecord。
    engine.submit(&seats[0], cmd(0, 1, 0)).unwrap();
    engine.submit(&seats[0], cmd(0, 2, 0)).unwrap();
    assert_eq!(engine.submit(&seats[0], cmd(0, 1, 0)), Err(SubmitError::DuplicateSeq));
    engine.step();
    let rec0 = engine.applied_log().last().unwrap().clone();
    log.append_tick(&rec0).unwrap();
    run_hashes.push(engine.state_hash());

    // tick 1：正常一条；tick 2：空 tick（空操作局也逐 tick 落盘）。
    engine.submit(&seats[1], cmd(1, 3, 1)).unwrap();
    engine.step();
    let rec1 = engine.applied_log().last().unwrap();
    log.append_tick(rec1).unwrap();
    run_hashes.push(engine.state_hash());
    engine.step();
    let rec2 = engine.applied_log().last().unwrap();
    log.append_tick(rec2).unwrap();
    run_hashes.push(engine.state_hash());
    drop(log);

    // ① 日志行含 no_ops 与 reason。
    let content = fs::read_to_string(&path).unwrap();
    let line0 = content.lines().nth(1).expect("tick 0 行必在");
    assert!(line0.contains("\"no_ops\":["), "tick 0 行必须含空操作槽位");
    assert!(line0.contains("\"reason\":\"OverCap\""), "超限丢弃必须记 reason=OverCap");
    assert!(line0.contains("\"reason\":\"DuplicateSeq\""), "重复 seq 必须记 reason=DuplicateSeq");

    // ② 读回账本含空操作（含 reason），与引擎权威账本一致。
    let opened = CommandLog::open(&path, &meta()).unwrap();
    let ticks = opened.ticks();
    assert_eq!(ticks.len(), 3);
    assert_eq!(*ticks[0].as_ref().expect("tick 0 必 Ok"), rec0, "读回账本须 == 引擎权威账本");
    let mut got = ticks[0].as_ref().unwrap().no_ops.clone();
    got.sort_by_key(|n| (n.player, n.seq));
    assert_eq!(
        got,
        vec![
            NoOpRecord { player: 0, seq: 1, reason: DropReason::DuplicateSeq },
            NoOpRecord { player: 0, seq: 2, reason: DropReason::OverCap },
        ]
    );

    // ③ 回放哈希与原局逐 tick 相等（no_ops 不扰动世界）。
    let replayed = replay(&opened, &cfg, &map, &Ruleset::default()).unwrap();
    assert_eq!(replayed.hashes, run_hashes, "含空操作日志回放的逐 tick 哈希必须 == 原局");
    let _ = fs::remove_file(&path);
}

/// 拒绝指令洪泛有界：单 tick 百万次同 seq 提交——空操作记录受
/// [`engine::intake::NO_OP_RECORD_CAP`] 限制、超出累计截断计数（不再无界 push），
/// 被拒提交也计入硬护栏（超限后直接拒收），模拟照常推进。
#[test]
fn test_flood_rejections_are_bounded() {
    let cfg = EngineConfig::default();
    let mut engine = Engine::new(cfg, SEED, map(), Ruleset::default()).expect("构造引擎");
    let seat = Session::human_player(0);
    engine.attach_session(seat.clone());
    let cmd = PlayerCommand {
        player: 0,
        seq: 1,
        tick: 0,
        kind: CommandKind::Stop { units: vec![] },
    };

    let mut accepted = 0usize;
    for _ in 0..1_000_000 {
        match engine.submit(&seat, cmd.clone()) {
            Ok(()) => accepted += 1,
            Err(SubmitError::DuplicateSeq | SubmitError::OverCap) => {}
            Err(other) => panic!("洪泛提交只应出现丢弃类错误，得到 {other:?}"),
        }
    }
    assert_eq!(accepted, 1, "同 seq 只应被接收一次");
    engine.step();
    let rec = engine.applied_log().last().expect("step 必归档账本");
    assert!(
        rec.no_ops.len() <= engine::intake::NO_OP_RECORD_CAP,
        "空操作记录必须有界（≤ {}），实际 {}",
        engine::intake::NO_OP_RECORD_CAP,
        rec.no_ops.len()
    );
    assert!(engine.no_ops_truncated() > 0, "超出记录上限的洪泛必须计入截断计数");
    assert_eq!(engine.world().tick, 1, "洪泛不得影响模拟推进");

    // 新 tick 尝试计数已清理：正常提交仍可入队并被应用。
    let cmd2 = PlayerCommand {
        player: 0,
        seq: 2,
        tick: 1,
        kind: CommandKind::Stop { units: vec![] },
    };
    engine.submit(&seat, cmd2).expect("新 tick 应恢复正常接收");
    engine.step();
    assert_eq!(
        engine.applied_log().last().expect("step 必归档账本").applied.len(),
        1,
        "新 tick 的正常指令必须生效"
    );
}

/// `append_tick` → `open` → 读回 `TickRecord` 与写入相等（含 reason 枚举序列化
/// 往返；`disconnected` 离场事件往返无损——离场事件必须进日志、回放可见）。
#[test]
fn test_log_line_roundtrip_tickrecord() {
    let path = log_path("roundtrip_tickrecord");
    let rec0 = TickRecord {
        tick: 0,
        applied: vec![
            PlayerCommand { player: 0, seq: 1, tick: 0, kind: CommandKind::Stop { units: vec![] } },
            PlayerCommand { player: 1, seq: 1, tick: 0, kind: CommandKind::Resign },
        ],
        no_ops: vec![
            NoOpRecord { player: 0, seq: 2, reason: DropReason::TooLate },
            NoOpRecord { player: 1, seq: 2, reason: DropReason::OverCap },
            NoOpRecord { player: 2, seq: 2, reason: DropReason::DuplicateSeq },
        ],
        disconnected: vec![1, 2],
    };
    let rec1 = TickRecord {
        tick: 1,
        applied: Vec::new(),
        no_ops: Vec::new(),
        disconnected: Vec::new(),
    };

    let mut log = CommandLog::create(&path, &meta()).unwrap();
    log.append_tick(&rec0).unwrap();
    log.append_tick(&rec1).unwrap();
    drop(log);

    let opened = CommandLog::open(&path, &meta()).unwrap();
    let ticks = opened.ticks();
    assert_eq!(ticks.len(), 2);
    assert_eq!(*ticks[0].as_ref().expect("tick 0 必 Ok"), rec0);
    assert_eq!(*ticks[1].as_ref().expect("tick 1 必 Ok"), rec1);
    let _ = fs::remove_file(&path);
}
