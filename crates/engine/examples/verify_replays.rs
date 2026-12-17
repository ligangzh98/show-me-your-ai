//! QA 工具：对一批 `.match.json` / `.ndjson` 逐 tick 回放并检查观察帧基本不变量。

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use engine::{open_replay, ReplayPlayer, Ruleset};

fn verify_one(path: &Path, rules: &Ruleset) -> Result<(u64, bool, usize), String> {
    let m = open_replay(path, rules, Path::new("data/maps")).map_err(|e| e.to_string())?;
    let total = m.log.tick_records().len() as u64;
    let map_w = m.map.w;
    let map_h = m.map.h;
    let mut p = ReplayPlayer::new(m).map_err(|e| e.to_string())?;

    let mut prev_tick = p.observation().tick;
    let mut steps = 0u64;
    let mut peak_entities = 0usize;
    loop {
        let more = p.step_forward().map_err(|e| e.to_string())?;
        if !more {
            break;
        }
        let obs = p.observation();
        if obs.tick <= prev_tick {
            return Err(format!("tick 未递增: {} <= {}", obs.tick, prev_tick));
        }
        prev_tick = obs.tick;
        let mut ids = BTreeSet::new();
        for e in &obs.entities {
            if !ids.insert(e.id) {
                return Err(format!("tick {} 重复实体 id={}", obs.tick, e.id));
            }
            if e.hp < 0 {
                return Err(format!("tick {} 实体 {} hp<0: {}", obs.tick, e.id, e.hp));
            }
            let max_x = i64::from(map_w) * protocol::COORD_SCALE;
            let max_y = i64::from(map_h) * protocol::COORD_SCALE;
            if e.pos_x < 0 || e.pos_y < 0 || e.pos_x > max_x || e.pos_y > max_y {
                return Err(format!(
                    "tick {} 实体 {} 坐标越界 ({}, {}) map={}x{}",
                    obs.tick, e.id, e.pos_x, e.pos_y, map_w, map_h
                ));
            }
        }
        peak_entities = peak_entities.max(obs.entities.len());
        steps += 1;
    }
    if steps != total {
        return Err(format!("步数 {steps} != 日志 tick 数 {total}"));
    }
    let _ = peak_entities;
    Ok((steps, p.end_state().is_some(), p.eliminated().len()))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut jobs = 1usize;
    let mut files = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--jobs" {
            jobs = args
                .get(i + 1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(1)
                .max(1);
            i += 2;
        } else {
            files.push(PathBuf::from(&args[i]));
            i += 1;
        }
    }
    if files.is_empty() {
        eprintln!("usage: verify_replays [--jobs N] <file>...");
        std::process::exit(2);
    }
    let queue = Arc::new(Mutex::new(files.into_iter().collect::<VecDeque<_>>()));
    let results = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut handles = Vec::new();
    for _ in 0..jobs.min(8) {
        let q = queue.clone();
        let out = results.clone();
        handles.push(thread::spawn(move || {
            let rules_text = match std::fs::read_to_string("data/factions/first.toml") {
                Ok(t) => t,
                Err(e) => {
                    out.lock().unwrap().push(format!("FAIL\t<rules>\t读取规则表失败: {e}"));
                    return;
                }
            };
            let rules = match Ruleset::from_toml(&rules_text) {
                Ok(r) => r,
                Err(e) => {
                    out.lock().unwrap().push(format!("FAIL\t<rules>\t规则表解析失败: {e}"));
                    return;
                }
            };
            loop {
                let path = { q.lock().unwrap().pop_front() };
                let Some(path) = path else { break };
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    verify_one(&path, &rules)
                }));
                let line = match res {
                    Ok(Ok((steps, end, elim))) => format!(
                        "OK\t{}\tsteps={}\tend={}\telim={}",
                        path.display(),
                        steps,
                        u8::from(end),
                        elim
                    ),
                    Ok(Err(e)) => format!("FAIL\t{}\t{e}", path.display()),
                    Err(_) => format!("FAIL\t{}\tpanic during replay", path.display()),
                };
                out.lock().unwrap().push(line);
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    let mut lines = results.lock().unwrap().clone();
    lines.sort();
    let mut failed = 0usize;
    for line in &lines {
        println!("{line}");
        if line.starts_with("FAIL") {
            failed += 1;
        }
    }
    eprintln!("verify_replays: {} files, {} failed", lines.len(), failed);
    if failed > 0 {
        std::process::exit(1);
    }
}
