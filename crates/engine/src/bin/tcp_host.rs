//! TCP 宿主入口（Task 21 手动验收）：**只做参数解析**，装配逻辑在
//! [`engine::run_tcp_host`]。等待 `--seats` 个进程外 Bot（任意语言）连上并握手
//! 逐字段校验后开局，逐 tick 推进至终局或 `--ticks` 上限，打印终局摘要。
//!
//! 用法：`tcp_host [--listen <host:port>] [--seats <n>] --seed <u64> --ticks <N>`
//! `\t--log <out.ndjson> [--map <map.toml>] [--fast]`
//!
//! `--ticks <N>` 是**上限**：终局提前收束时实际跑的 tick 更少（见输出 `ticks`）。
//!
//! `--map <path>` 同 headless 口径（`<root>/maps/<name>.toml` + 同数据根
//! `factions/first.toml`）；缺省空地图/空规则（M0 兼容，进程外对局请给真图）。
//! `--fast` 快跑不限速（缺省按墙钟 `tick_hz` 实时节拍）。
//!
//! 开局前打印握手口径与两条可直接复制的连接命令（官方 Bot / Python 示例）。

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use engine::{
    load_data, m0_map, m0_rules, run_tcp_host_with_options, EngineConfig, HostOptions, MapData,
    Ruleset, TeamAssignment, ENGINE_VERSION,
};

fn usage() -> &'static str {
    "用法: tcp_host [--listen <host:port>] [--seats <n>] --seed <u64> --ticks <N>\n\
     \t[--log <out.ndjson>] [--meta <out.handshake.json>] [--bundle]\n\
     \t[--map <map.toml>] [--fast] [--human-slot <n>] [--stop-on-seat-leave <n>]"
}

fn handshake_meta_path(log: Option<&Path>, meta: Option<&Path>) -> Option<PathBuf> {
    meta.map(Path::to_path_buf)
        .or_else(|| log.map(|p| p.with_extension("handshake.json")))
}

fn replay_meta_path_for(log: &Path) -> PathBuf {
    log.with_extension("replay.json")
}

fn bundle_path_for(log: &Path) -> PathBuf {
    log.with_extension("match.json")
}

fn handshake_meta_json(
    rules: &Ruleset,
    map_data: &MapData,
    teams: &TeamAssignment,
) -> serde_json::Value {
    serde_json::json!({
        "engine_version": ENGINE_VERSION,
        "ruleset_hash": rules.hash(),
        "map_hash": map_data.hash(),
        "coord_scale": protocol::COORD_SCALE,
        "hp_scale": protocol::HP_SCALE,
        "money_scale": protocol::MONEY_SCALE,
        "tick_hz": rules.tick_hz,
        "teams": teams.as_slice(),
    })
}

/// 解析后的命令行参数。
#[derive(Debug, PartialEq)]
struct Args {
    listen: String,
    seats: u8,
    seats_set: bool,
    seed: Option<u64>,
    ticks: Option<u64>,
    log: Option<PathBuf>,
    meta: Option<PathBuf>,
    bundle: bool,
    stop_on_seat_leave: Option<u8>,
    map: Option<PathBuf>,
    teams_csv: Option<String>,
    realtime: bool,
    speed: f32,
    stats: bool,
    human_slot: Option<u8>,
}

/// 纯参数解析（可单测）：`--ticks 0` 直接报错（极大值预分配已封顶，0 无意义）。
fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        listen: "127.0.0.1:9000".to_string(),
        seats: 2,
        seats_set: false,
        seed: None,
        ticks: None,
        log: None,
        meta: None,
        bundle: false,
        stop_on_seat_leave: None,
        map: None,
        teams_csv: None,
        realtime: true,
        speed: 1.0,
        stats: false,
        human_slot: None,
    };
    let take = |i: usize, flag: &str| -> Result<String, String> {
        args.get(i + 1)
            .cloned()
            .ok_or_else(|| format!("{flag} 缺参数值"))
    };
    let mut i = 0;
    while i < args.len() {
        let parsed = match args[i].as_str() {
            "--listen" => take(i, "--listen").map(|v| a.listen = v),
            "--seats" => take(i, "--seats").and_then(|v| {
                v.parse::<u8>()
                    .map(|v| {
                        a.seats = v;
                        a.seats_set = true;
                    })
                    .map_err(|_| format!("--seats 需要 u8: {v}"))
            }),
            "--seed" => take(i, "--seed").and_then(|v| {
                v.parse::<u64>()
                    .map(|v| a.seed = Some(v))
                    .map_err(|_| format!("--seed 需要 u64: {v}"))
            }),
            "--ticks" => take(i, "--ticks").and_then(|v| {
                let t = v
                    .parse::<u64>()
                    .map_err(|_| format!("--ticks 需要 u64: {v}"))?;
                if t == 0 {
                    return Err("--ticks 必须 >= 1".to_string());
                }
                a.ticks = Some(t);
                Ok(())
            }),
            "--log" => take(i, "--log").map(|v| a.log = Some(PathBuf::from(v))),
            "--meta" => take(i, "--meta").map(|v| a.meta = Some(PathBuf::from(v))),
            "--bundle" => {
                a.bundle = true;
                i += 1;
                continue;
            }
            "--stop-on-seat-leave" => take(i, "--stop-on-seat-leave").and_then(|v| {
                v.parse::<u8>()
                    .map(|v| a.stop_on_seat_leave = Some(v))
                    .map_err(|_| format!("--stop-on-seat-leave 需要 u8: {v}"))
            }),
            "--map" => take(i, "--map").map(|v| a.map = Some(PathBuf::from(v))),
            "--teams" => take(i, "--teams").map(|v| a.teams_csv = Some(v)),
            "--human-slot" => take(i, "--human-slot").and_then(|v| {
                v.parse::<u8>()
                    .map(|v| a.human_slot = Some(v))
                    .map_err(|_| format!("--human-slot 需要 u8: {v}"))
            }),
            "--stats" => {
                a.stats = true;
                i += 1;
                continue;
            }
            "--fast" => {
                a.realtime = false;
                i += 1;
                continue;
            }
            "--speed" => take(i, "--speed").and_then(|v| {
                v.parse::<f32>()
                    .map(|v| a.speed = v)
                    .map_err(|_| format!("--speed 需要数字: {v}"))
            }),
            other => Err(format!("未知旗标: {other}")),
        };
        parsed?;
        i += 2;
    }
    Ok(a)
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let Args {
        listen,
        mut seats,
        seats_set,
        seed,
        ticks,
        log,
        meta,
        bundle,
        stop_on_seat_leave,
        map,
        teams_csv,
        realtime,
        speed,
        stats,
        human_slot,
    } = match parse_args(&raw) {
        Ok(a) => a,
        Err(e) => return fail(&format!("{e}\n{}", usage())),
    };

    let (Some(seed), Some(ticks)) = (seed, ticks) else {
        return fail(usage());
    };

    // 缺省空地图/空规则（M0 兼容）；`--map` 装载真地图 + 阵营数据表。
    let (map_data, rules) = match &map {
        None => (m0_map(), m0_rules()),
        Some(path) => match load_data(Path::new(path)) {
            Ok(data) => data,
            Err(e) => return fail(&e.to_string()),
        },
    };
    // 引擎时基与握手口径同一份 `rules.tick_hz`（数值语义契约）。
    let cfg = EngineConfig {
        tick_hz: rules.tick_hz,
        ..EngineConfig::default()
    };

    // 席位/队伍：地图有初始实体时 seats 必须等于席位；空图（M0）保留 --seats。
    let owner_count = map_data
        .initial
        .iter()
        .map(|e| e.owner)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    if owner_count > 0 && !seats_set {
        seats = owner_count as u8;
    }
    if owner_count > 0 && seats as usize != owner_count {
        return fail(&format!(
            "--seats {seats} 与地图席位数 {owner_count} 不一致"
        ));
    }
    let teams = match teams_csv {
        Some(csv) => match TeamAssignment::from_csv(&csv) {
            Ok(t) => t,
            Err(e) => return fail(&format!("--teams 非法: {e}")),
        },
        None => TeamAssignment::ffa(owner_count),
    };
    if !teams.is_empty() && teams.len() != owner_count {
        return fail(&format!(
            "--teams 长度 {} 与地图席位数 {owner_count} 不一致",
            teams.len()
        ));
    }

    let map_arg = map
        .as_deref()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    // 握手元数据真源落盘（第三方 Bot 的 `--meta` 输入；哈希随数据表内容）。
    // 注意：字段保持原样、不塞地图快照（Bot 会整份回发，受 64 KiB 握手行上限约束）。
    let meta_path = handshake_meta_path(log.as_deref(), meta.as_deref());
    if let Some(meta_path) = &meta_path {
        let meta_json = handshake_meta_json(&rules, &map_data, &teams);
        if let Err(e) = std::fs::write(meta_path, meta_json.to_string()) {
            return fail(&format!("写握手元数据失败 {}: {e}", meta_path.display()));
        }
        println!("[host] 握手元数据: {}（engine_version={} ruleset_hash={} map_hash={} coord_scale={} hp_scale={} money_scale={} tick_hz={}）",
            meta_path.display(), ENGINE_VERSION, rules.hash(), map_data.hash(),
            protocol::COORD_SCALE, protocol::HP_SCALE, protocol::MONEY_SCALE, rules.tick_hz);
    }
    for slot in 0..seats {
        println!(
            "[host] 席位 {slot} 官方 Bot: cargo run -p official -- --addr {listen} --slot {slot} --map {map_arg} --teams {}",
            teams_csv_joined(&teams)
        );
    }
    if let Some(meta_path) = &meta_path {
        println!("[host] Python Bot: python3 bots/examples/python_miner/main.py --addr {listen} --slot 0 --meta {}",
            meta_path.display());
    }
    if let Some(log_path) = &log {
        let map_toml = match &map {
            Some(path) => match std::fs::read_to_string(path) {
                Ok(t) => t,
                Err(e) => return fail(&format!("读取地图失败 {}: {e}", path.display())),
            },
            None => map_data.to_toml("m0"),
        };
        let map_path_str = if map_arg.is_empty() { "m0".to_string() } else { map_arg.clone() };
        let created_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let replay_meta = engine::replay::ReplayMeta::new(map_path_str, map_toml, created_unix);
        let replay_meta_path = replay_meta_path_for(log_path);
        if let Err(e) = engine::replay::write_replay_meta(&replay_meta_path, &replay_meta) {
            return fail(&format!(
                "写录制旁车失败 {}: {e}",
                replay_meta_path.display()
            ));
        }
        println!(
            "[host] 日志: {}（{} tick 上限，{}）",
            log_path.display(),
            ticks,
            if realtime { "实时节拍" } else { "快跑" }
        );
    } else {
        println!(
            "[host] 未录制对局（未指定 --log；{} tick 上限，{}）",
            ticks,
            if realtime { "实时节拍" } else { "快跑" }
        );
    }

    let human_slots: Vec<u8> = human_slot.into_iter().filter(|s| *s < seats).collect();
    match run_tcp_host_with_options(
        cfg,
        seed,
        ticks,
        &listen,
        seats,
        realtime,
        speed,
        map_data,
        rules,
        teams,
        &human_slots,
        HostOptions {
            log_path: log.as_deref(),
            stop_on_seat_leave,
        },
    ) {
        Ok(summary) => {
            println!("ticks: {}", summary.ticks);
            let final_hash = summary
                .hashes
                .last()
                .map(hex)
                .unwrap_or_else(|| "none".to_string());
            println!("final_hash: {final_hash}");
            match &summary.end_state {
                Some(end) => println!("{}", engine::describe_end_state(end)),
                None => println!("end_state: none"),
            }
            if stats {
                match summary.step {
                    Some(s) => println!(
                        "step_ms: p50={:.2} p95={:.2} max={:.2}",
                        s.p50_ms, s.p95_ms, s.max_ms
                    ),
                    None => println!("step_ms: none"),
                }
            }
            if bundle {
                if let Some(log_path) = &log {
                    let meta_path = replay_meta_path_for(log_path);
                    let out_path = bundle_path_for(log_path);
                    match engine::replay::pack_match_file(log_path, &meta_path, &out_path) {
                        Ok(_) => println!("[host] 对局包: {}", out_path.display()),
                        Err(e) => eprintln!(
                            "[host] 打包对局文件失败（原始日志与旁车仍可回放）: {e}"
                        ),
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => fail(&e.to_string()),
    }
}

fn teams_csv_joined(teams: &TeamAssignment) -> String {
    teams
        .as_slice()
        .iter()
        .map(|t| t.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("tcp_host: {msg}");
    ExitCode::FAILURE
}

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// H8：`--ticks 0` 是非法参数（解析层明确报错，而非静默跑 0 tick）。
    #[test]
    fn test_cli_rejects_zero_ticks() {
        let args: Vec<String> = ["--seed", "1", "--ticks", "0", "--log", "out.ndjson"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let err = parse_args(&args).expect_err("--ticks 0 必须报错");
        assert!(err.contains("--ticks"), "错误信息应点明 --ticks: {err}");
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_cli_parses_optional_log_meta_bundle_and_stop_flag() {
        let base = parse_args(&strs(&["--seed", "1", "--ticks", "5"])).unwrap();
        assert_eq!(base.log, None);
        assert_eq!(base.meta, None);
        assert!(!base.bundle);
        assert_eq!(base.stop_on_seat_leave, None);

        let full = parse_args(&strs(&[
            "--seed",
            "1",
            "--ticks",
            "5",
            "--meta",
            "m.json",
            "--bundle",
            "--stop-on-seat-leave",
            "1",
        ]))
        .unwrap();
        assert_eq!(full.meta, Some(PathBuf::from("m.json")));
        assert!(full.bundle);
        assert_eq!(full.stop_on_seat_leave, Some(1));

        let bad = parse_args(&strs(&[
            "--seed",
            "1",
            "--ticks",
            "5",
            "--stop-on-seat-leave",
            "x",
        ]));
        assert!(bad.is_err());
    }

    #[test]
    fn test_meta_and_bundle_path_helpers() {
        assert_eq!(
            handshake_meta_path(None, Some(Path::new("/x/m.json"))),
            Some(PathBuf::from("/x/m.json"))
        );
        assert_eq!(
            handshake_meta_path(Some(Path::new("/a/x.ndjson")), None),
            Some(PathBuf::from("/a/x.handshake.json"))
        );
        assert_eq!(
            handshake_meta_path(None, None),
            None
        );
        assert_eq!(
            replay_meta_path_for(Path::new("/a/x.ndjson")),
            PathBuf::from("/a/x.replay.json")
        );
        assert_eq!(
            bundle_path_for(Path::new("/a/x.ndjson")),
            PathBuf::from("/a/x.match.json")
        );
    }

    #[test]
    fn test_handshake_meta_fields_unchanged_without_map_snapshot() {
        let map_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/maps/duel_64.toml");
        let (map, rules) = load_data(&map_path).unwrap();
        let teams = TeamAssignment::new(vec![0, 1]).unwrap();
        let v = handshake_meta_json(&rules, &map, &teams);
        let obj = v.as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(|s| s.as_str()).collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "coord_scale",
                "engine_version",
                "hp_scale",
                "map_hash",
                "money_scale",
                "ruleset_hash",
                "teams",
                "tick_hz",
            ]
        );
        assert!(!obj.contains_key("map_toml"));
    }
}
