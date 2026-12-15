//! M2 对战/终局回归（Task 19，M2 验收硬要求）：`test_m2_replay_combat_log` ——
//! **对战日志**（不得用经济日志或空日志）的确定性自检三件套：
//!
//! - **对战日志必须含移动/交战/受伤/击溃终局**：日志账本含成组 `Move`（移动接敌）
//!   与 `Attack`（交战）指令、对局中真实出现**受伤**（带伤存活单位）、终局
//!   `EndState` 为 **rout 击溃终局**（`outcome == Winner`、败方 `reason == Rout`）；
//! - 三件套①：同 seed **两跑逐 tick 哈希全等**；
//! - 三件套②：**回放逐 tick 哈希全等** + 终局 `EndState` 相等。
//!
//! 场景与 `tests/integration/battle_cases.rs` 的对战脚本**同口径**（本文件自含
//! 一份 + 逐 tick 落盘装配；M1 经济回归同构：`tests/regression/m1_economic.rs`）：
//! 32×32 对战图，席位 0 五车 + MCV（id 5）攻席位 1 的 MCV（id 6，唯一建造手段）
//! + 两防守车（id 7/8）；tick 0 五条 `Move` 移动接敌、tick 120 集结到位后同 tick
//! 开战（1 条五车 `Attack` + 2 条防守 `Attack`），~335 tick 击毁 MCV → rout 终局。
//!
//! 时间一律逻辑 tick（`inject_now` 不注入即恒 0，与回放同口径）；测试禁
//! `HashMap`/墙钟。

use std::path::{Path, PathBuf};

use engine::{
    game_meta, replay, CommandKind, CommandLog, Engine, EngineConfig, GridPos, InitialEntity,
    MapData, Outcome, PlayerCommand, PlayerId, PlayerResult, Reason, Ruleset, Session, Verdict,
};

/// 真数据表（测试即校验仓库内数据文件可加载且自洽）。
const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");

const SEED: u64 = 0x0BA7_71E5_0001;

/// 条目 ID 口径（`data/factions/first.toml`）。
const MCV: u32 = 1;
const VEHICLE: u32 = 9;

/// 战车满血（item 9）：受伤沉淀断言的锚点。
// R3：载具 hp 300→550。
const VEHICLE_HP: i64 = 550;

/// 对战脚本实体 id 口径（`battle_map()` 的 `initial` 文件序）。
const P0_MOVERS: [u64; 5] = [0, 1, 2, 3, 4];
const P1_MCV: u64 = 6;

/// 对局 tick 上限（脚本节奏 ~305 tick 终局；上限只防呆）。
const BUDGET: u64 = 2_000;
/// 移动接敌指令 tick。
const T_MOVE: u64 = 0;
/// 交战指令 tick。
const T_ATTACK: u64 = 120;

fn rules() -> Ruleset {
    Ruleset::from_toml(FIRST_TOML).expect("data/factions/first.toml 应可加载")
}

/// 32×32 全可走/可建对战图（与 `battle_cases.rs` 同口径；id = `initial` 文件序）。
fn battle_map() -> MapData {
    let n = (32 * 32) as usize;
    MapData {
        w: 32,
        h: 32,
        walk: vec![1; n],
        build: vec![1; n],
        ore: vec![0; n],
        ore_regen_per_tick: 0,
        initial: vec![
            InitialEntity { owner: 0, item: VEHICLE, at: GridPos { x: 6, y: 13 } },
            InitialEntity { owner: 0, item: VEHICLE, at: GridPos { x: 6, y: 14 } },
            InitialEntity { owner: 0, item: VEHICLE, at: GridPos { x: 6, y: 15 } },
            InitialEntity { owner: 0, item: VEHICLE, at: GridPos { x: 6, y: 16 } },
            InitialEntity { owner: 0, item: VEHICLE, at: GridPos { x: 6, y: 17 } },
            InitialEntity { owner: 0, item: MCV, at: GridPos { x: 2, y: 24 } },
            InitialEntity { owner: 1, item: MCV, at: GridPos { x: 24, y: 14 } },
            InitialEntity { owner: 1, item: VEHICLE, at: GridPos { x: 21, y: 13 } },
            InitialEntity { owner: 1, item: VEHICLE, at: GridPos { x: 21, y: 16 } },
        ],
    }
}

/// 对战脚本（与 `battle_cases.rs` 同口径：tick → (席位, 指令) 序列）。
fn script(t: u64) -> Vec<(PlayerId, CommandKind)> {
    match t {
        T_MOVE => vec![
            (0, CommandKind::Move { units: vec![0], to: GridPos { x: 18, y: 13 } }),
            (0, CommandKind::Move { units: vec![1], to: GridPos { x: 18, y: 14 } }),
            (0, CommandKind::Move { units: vec![2], to: GridPos { x: 18, y: 15 } }),
            (0, CommandKind::Move { units: vec![3], to: GridPos { x: 18, y: 16 } }),
            (0, CommandKind::Move { units: vec![4], to: GridPos { x: 18, y: 17 } }),
        ],
        T_ATTACK => vec![
            (0, CommandKind::Attack { units: P0_MOVERS.to_vec(), target: P1_MCV }),
            (1, CommandKind::Attack { units: vec![7], target: 0 }),
            (1, CommandKind::Attack { units: vec![8], target: 1 }),
        ],
        _ => vec![],
    }
}

fn log_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("engine_m2_combat_{name}_{}.jsonl", std::process::id()))
}

/// 跑一局对战脚本对局并逐 tick 落日志；返回（逐 tick 状态哈希，终局引擎）。
fn run_and_log(path: &Path) -> (Vec<[u8; 32]>, Engine) {
    let cfg = EngineConfig::default();
    let (m, r) = (battle_map(), rules());
    let mut engine = Engine::new(cfg, SEED, m.clone(), r.clone()).expect("构造引擎不应失败");
    let (s0, s1) = (Session::bot_player(0), Session::bot_player(1));
    engine.attach_session(s0.clone());
    engine.attach_session(s1.clone());
    let mut log = CommandLog::create(path, &game_meta(SEED, &cfg, &m, &r, &engine::TeamAssignment::ffa(2))).expect("创建日志不应失败");

    let mut hashes = Vec::with_capacity(BUDGET as usize);
    let mut seq = [0u64; 2];
    let mut t = 0u64;
    while engine.end_state().is_none() && t < BUDGET {
        for (p, kind) in script(t) {
            seq[p as usize] += 1;
            let s = if p == 0 { &s0 } else { &s1 };
            engine
                .submit(s, PlayerCommand { player: p, seq: seq[p as usize], tick: t, kind })
                .expect("脚本指令应入队（seq 严格递增、逻辑时钟恒 0 不触发迟到）");
        }
        engine.step();
        let rec = engine.applied_log().last().expect("step() 必归档一条 TickRecord");
        log.append_tick(rec).expect("追加 tick 不应失败");
        hashes.push(engine.state_hash());
        t += 1;
    }
    drop(log);
    (hashes, engine)
}

/// M2 验收回归（确定性自检的**对战替换升级**——不再允许经济日志/空日志）：
/// 对战日志（移动/交战/受伤/击溃终局）两跑逐 tick 哈希全等（三件套①）+
/// 回放逐 tick 哈希全等（三件套②）+ 终局 `EndState` 相等。
#[test]
fn test_m2_replay_combat_log() {
    let path_a = log_path("run_a");
    let (hashes_a, engine_a) = run_and_log(&path_a);
    let path_b = log_path("run_b");
    let (hashes_b, engine_b) = run_and_log(&path_b);

    // 三件套①：同 seed 两跑逐 tick 状态哈希全等。
    assert!(!hashes_a.is_empty(), "对战日志必须真实跑局（非空）");
    assert_eq!(hashes_a.len(), hashes_b.len(), "两跑 tick 数一致");
    assert_eq!(hashes_a, hashes_b, "同 seed 两跑必须逐 tick 哈希全等");

    // 击溃终局（日志必须以 rout 击溃收束——不得是空转/经济日志的空跑）。
    let end_a = engine_a.end_state().cloned().expect("对战必须以击溃终局收束");
    assert_eq!(engine_a.end_state(), engine_b.end_state(), "终局 EndState 两跑相等");
    assert_eq!(end_a.outcome, Outcome::Winner(0), "击溃终局：胜方席位 0");
    assert_eq!(
        end_a.detail[&1],
        PlayerResult { verdict: Verdict::Lose, reason: Reason::Rout },
        "击溃终局：败方 reason == Rout"
    );

    // 战损：对局中真实出现伤害结算（守备自动索敌 + 有序攻击先打近敌，双方一接触就交火）。
    // 进攻方至少一支带伤或阵亡；防守方至少一支带伤/阵亡。
    let mut attacker_loss = 0;
    for id in [0u64, 1, 2, 3, 4] {
        match engine_a.world().entities.get(&id) {
            Some(e) if e.hp < VEHICLE_HP => attacker_loss += 1,
            None => attacker_loss += 1,
            _ => {}
        }
    }
    assert!(attacker_loss >= 1, "对战日志必须含战损（守备自动索敌还击）");
    let mut defender_loss = 0;
    for id in [7u64, 8] {
        match engine_a.world().entities.get(&id) {
            Some(e) if e.hp < VEHICLE_HP => defender_loss += 1,
            None => defender_loss += 1,
            _ => {}
        }
    }
    assert!(defender_loss >= 1, "防守方必须有战损（被近距还击优先攻击）");

    // 日志账本：移动/交战全谱可见（**不得用经济日志或空日志**充当 M2 证据）。
    let meta = game_meta(SEED, &EngineConfig::default(), &battle_map(), &rules(), &engine::TeamAssignment::ffa(2));
    let log = CommandLog::open(&path_a, &meta).expect("日志应可加载（头部/完整性校验通过）");
    let records: Vec<_> = log.ticks().into_iter().map(|r| r.expect("open 已全量校验")).collect();
    let applied: Vec<_> = records.iter().flat_map(|r| r.applied.iter().cloned()).collect();
    assert_eq!(applied.len(), 8, "对战日志不得为空（实际生效 {} 条）", applied.len());

    // 移动（tick 0 五条成组 Move → 集结位）。
    let rec0 = &records[T_MOVE as usize];
    assert_eq!(rec0.applied.len(), 5, "tick {T_MOVE}：5 条成组 Move 全落账（移动接敌）");
    for (i, cmd) in rec0.applied.iter().enumerate() {
        assert_eq!(
            cmd.kind,
            CommandKind::Move { units: vec![i as u64], to: GridPos { x: 18, y: 13 + i as i32 } },
            "移动接敌：单位 {i} 的 Move 进日志"
        );
    }
    // 交战（tick 120：五车齐攻 + 防守方还击，同 tick 开战）。
    let attacks = applied
        .iter()
        .filter(|c| matches!(c.kind, CommandKind::Attack { .. }))
        .count();
    assert_eq!(attacks, 3, "交战：3 条 Attack 进日志（1 五车齐攻 + 2 防守还击）");
    assert_eq!(
        records[T_ATTACK as usize].applied,
        vec![
            PlayerCommand {
                player: 0,
                seq: 6,
                tick: T_ATTACK,
                kind: CommandKind::Attack { units: P0_MOVERS.to_vec(), target: P1_MCV },
            },
            PlayerCommand {
                player: 1,
                seq: 1,
                tick: T_ATTACK,
                kind: CommandKind::Attack { units: vec![7], target: 0 },
            },
            PlayerCommand {
                player: 1,
                seq: 2,
                tick: T_ATTACK,
                kind: CommandKind::Attack { units: vec![8], target: 1 },
            },
        ],
        "交战：五车齐攻 + 防守方还击指令全落账（规范序 = (player, seq)）"
    );
    // 纯对战日志：不含任何经济/生产指令（经济日志不得充当 M2 证据）。
    for cmd in &applied {
        assert!(
            !matches!(
                cmd.kind,
                CommandKind::Build { .. }
                    | CommandKind::Place { .. }
                    | CommandKind::Train { .. }
                    | CommandKind::Mine { .. }
                    | CommandKind::Deploy { .. }
            ),
            "M2 对战日志不得混入经济/生产指令（{:?}）",
            cmd.kind
        );
    }

    // 三件套②：真对战日志回放逐 tick 哈希全等 + 终局 EndState 相等。
    let replayed = replay(&log, &EngineConfig::default(), &battle_map(), &rules())
        .expect("回放不应失败");
    assert_eq!(replayed.hashes, hashes_a, "回放必须逐 tick 哈希全等（对战日志）");
    assert_eq!(
        replayed.end_state,
        Some(end_a),
        "回放终局 EndState 必须与原局完全相等（含 reason=Rout）"
    );

    let _ = std::fs::remove_file(&path_a);
    let _ = std::fs::remove_file(&path_b);
}
