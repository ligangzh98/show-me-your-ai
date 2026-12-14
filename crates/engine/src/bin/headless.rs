//! 无头宿主入口（M0/M1）：**只做参数解析**，装配逻辑在 [`engine::run_headless`]
//!（测试测装配函数、不测进程）。
//!
//! 用法：`headless --seed <u64> --ticks <N> --log <out.ndjson> [--map <map.toml>]`
//!
//! `--ticks <N>` 是**上限**：终局提前收束时实际跑的 tick 更少（见摘要 `ticks`）。
//!
//! `--map <path>`（决议 4）：加载 `<path>` 地图 TOML + 同数据根
//! `factions/first.toml` 阵营规则表（`data/maps/duel_64.toml` →
//! `data/factions/first.toml`）；缺省仍空地图/空规则（M0 兼容）。
//! 一键双 Bot 无头对局走 `scripts/run_bot_match.sh`（真实 TCP：host + 官方
//! Bot + Python 示例，Task 22）。终局打印 `end_state`（`none` = 跑完 ticks
//! 仍未终局；已终局打印 `outcome` + 每席位 `result`/`reason`，见
//! [`engine::verdict`]）。

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use engine::{load_data, m0_map, m0_rules, run_headless, EngineConfig, TeamAssignment};

fn usage() -> &'static str {
    "用法: headless --seed <u64> --ticks <N> --log <out.ndjson> [--map <map.toml>]"
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut seed: Option<u64> = None;
    let mut ticks: Option<u64> = None;
    let mut log: Option<PathBuf> = None;
    let mut map: Option<PathBuf> = None;
    let mut teams_csv: Option<String> = None;

    let take = |i: usize, flag: &str| -> Result<String, String> {
        args.get(i + 1).cloned().ok_or_else(|| format!("{flag} 缺参数值"))
    };
    let parse_u64 = |i: usize, flag: &str| -> Result<u64, String> {
        let v = take(i, flag)?;
        v.parse::<u64>().map_err(|_| format!("{flag} 需要 u64: {v}"))
    };

    let mut i = 0;
    while i < args.len() {
        let parsed = match args[i].as_str() {
            "--seed" => parse_u64(i, "--seed").map(|v| seed = Some(v)),
            "--ticks" => parse_u64(i, "--ticks").map(|v| ticks = Some(v)),
            "--log" => take(i, "--log").map(|v| log = Some(PathBuf::from(v))),
            "--map" => take(i, "--map").map(|v| map = Some(PathBuf::from(v))),
            "--teams" => take(i, "--teams").map(|v| teams_csv = Some(v)),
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
    let (map, rules) = match &map {
        None => (m0_map(), m0_rules()),
        Some(path) => match load_data(Path::new(path)) {
            Ok(data) => data,
            Err(e) => return fail(&e.to_string()),
        },
    };

    let seats = map
        .initial
        .iter()
        .map(|e| e.owner)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let teams = match teams_csv {
        Some(csv) => match TeamAssignment::from_csv(&csv) {
            Ok(t) => t,
            Err(e) => return fail(&format!("--teams 非法: {e}")),
        },
        None => TeamAssignment::ffa(seats),
    };
    match run_headless(EngineConfig::default(), seed, ticks, &log, Vec::new(), map, rules, teams) {
        Ok(summary) => {
            println!("ticks: {}", summary.ticks);
            let final_hash =
                summary.hashes.last().map(hex).unwrap_or_else(|| "none".to_string());
            println!("final_hash: {final_hash}");
            // 终局裁决（③ 唯一评估点产物）：已终局打印顶层摘要 + 每席位结果；
            // `none` = 跑完 ticks 仍未终局。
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
    eprintln!("headless: {msg}");
    ExitCode::FAILURE
}

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
