//! 无头宿主入口（M0）：**只做参数解析**，装配逻辑在 [`engine::run_headless`]
//! （测试测装配函数、不测进程）。
//!
//! 用法：`headless --seed <u64> --ticks <N> --log <out.ndjson>`
//!
//! M0 只接 `--seed --ticks --log`（决议 1）：`--map`/`--bots` 旗标 Task 13/22
//! 再加——本阶段跑空地图/空规则、0 个 Bot。终局评估 Task 17 填充前打印
//! `end_state: none`。

use std::path::PathBuf;
use std::process::ExitCode;

use engine::{run_headless, EngineConfig};

fn usage() -> &'static str {
    "用法: headless --seed <u64> --ticks <N> --log <out.ndjson>"
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut seed: Option<u64> = None;
    let mut ticks: Option<u64> = None;
    let mut log: Option<PathBuf> = None;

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

    match run_headless(EngineConfig::default(), seed, ticks, &log, Vec::new()) {
        Ok(summary) => {
            println!("ticks: {}", summary.ticks);
            let final_hash =
                summary.hashes.last().map(hex).unwrap_or_else(|| "none".to_string());
            println!("final_hash: {final_hash}");
            // 终局裁决（Task 17）填充前无 verdict。
            println!("end_state: none");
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
