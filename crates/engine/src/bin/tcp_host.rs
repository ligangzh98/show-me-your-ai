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

use engine::{load_data, m0_map, m0_rules, run_tcp_host, EngineConfig, ENGINE_VERSION};

fn usage() -> &'static str {
    "用法: tcp_host [--listen <host:port>] [--seats <n>] --seed <u64> --ticks <N>\n\
     \t--log <out.ndjson> [--map <map.toml>] [--fast]"
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut listen = "127.0.0.1:9000".to_string();
    let mut seats: u8 = 2;
    let mut seed: Option<u64> = None;
    let mut ticks: Option<u64> = None;
    let mut log: Option<PathBuf> = None;
    let mut map: Option<PathBuf> = None;
    let mut realtime = true;
    let mut speed: f32 = 1.0;

    let take = |i: usize, flag: &str| -> Result<String, String> {
        args.get(i + 1).cloned().ok_or_else(|| format!("{flag} 缺参数值"))
    };
    let mut i = 0;
    while i < args.len() {
        let parsed = match args[i].as_str() {
            "--listen" => take(i, "--listen").map(|v| listen = v),
            "--seats" => take(i, "--seats").and_then(|v| {
                v.parse::<u8>().map(|v| seats = v).map_err(|_| format!("--seats 需要 u8: {v}"))
            }),
            "--seed" => take(i, "--seed").and_then(|v| {
                v.parse::<u64>().map(|v| seed = Some(v)).map_err(|_| format!("--seed 需要 u64: {v}"))
            }),
            "--ticks" => take(i, "--ticks").and_then(|v| {
                v.parse::<u64>().map(|v| ticks = Some(v)).map_err(|_| format!("--ticks 需要 u64: {v}"))
            }),
            "--log" => take(i, "--log").map(|v| log = Some(PathBuf::from(v))),
            "--map" => take(i, "--map").map(|v| map = Some(PathBuf::from(v))),
            "--fast" => {
                realtime = false;
                i += 1;
                continue;
            }
            "--speed" => take(i, "--speed").and_then(|v| {
                v.parse::<f32>()
                    .map(|v| speed = v)
                    .map_err(|_| format!("--speed 需要数字: {v}"))
            }),
            other => Err(format!("未知旗标: {other}")),
        };
        if let Err(e) = parsed {
            return fail(&format!("{e}\n{}", usage()));
        }
        i += 2;
    }

    let (Some(seed), Some(ticks), Some(log)) = (seed, ticks, log) else {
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
    let cfg = EngineConfig { tick_hz: rules.tick_hz, ..EngineConfig::default() };

    let map_arg = map.as_deref().map(|p| p.display().to_string()).unwrap_or_default();
    // 握手元数据真源落盘（第三方 Bot 的 `--meta` 输入；哈希随数据表内容）。
    let meta_path = log.with_extension("handshake.json");
    let meta_json = serde_json::json!({
        "engine_version": ENGINE_VERSION,
        "ruleset_hash": rules.hash(),
        "map_hash": map_data.hash(),
        "coord_scale": protocol::COORD_SCALE,
        "hp_scale": protocol::HP_SCALE,
        "money_scale": protocol::MONEY_SCALE,
        "tick_hz": rules.tick_hz,
    });
    if let Err(e) = std::fs::write(&meta_path, meta_json.to_string()) {
        return fail(&format!("写握手元数据失败 {}: {e}", meta_path.display()));
    }
    println!("[host] 握手元数据: {}（engine_version={} ruleset_hash={} map_hash={} coord_scale={} hp_scale={} money_scale={} tick_hz={}）",
        meta_path.display(), ENGINE_VERSION, rules.hash(), map_data.hash(),
        protocol::COORD_SCALE, protocol::HP_SCALE, protocol::MONEY_SCALE, rules.tick_hz);
    println!("[host] 官方 Bot: cargo run -p official -- --addr {listen} --slot 0 --map {map_arg}");
    println!("[host] Python Bot: python3 bots/examples/python_miner/main.py --addr {listen} --slot 1 --meta {}",
        meta_path.display());
    println!("[host] 日志: {}（{} tick 上限，{}）", log.display(), ticks, if realtime { "实时节拍" } else { "快跑" });

    match run_tcp_host(cfg, seed, ticks, &log, &listen, seats, realtime, speed, map_data, rules) {
        Ok(summary) => {
            println!("ticks: {}", summary.ticks);
            let final_hash =
                summary.hashes.last().map(hex).unwrap_or_else(|| "none".to_string());
            println!("final_hash: {final_hash}");
            match &summary.end_state {
                Some(end) => println!("{}", engine::describe_end_state(end)),
                None => println!("end_state: none"),
            }
            ExitCode::SUCCESS
        }
        Err(e) => fail(&e.to_string()),
    }
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("tcp_host: {msg}");
    ExitCode::FAILURE
}

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
