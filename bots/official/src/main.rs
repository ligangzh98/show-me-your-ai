//! 官方 Bot 入口（**进程外、真实 TCP 公开协议**）：连接 → 握手逐字段校验 →
//! 收 [`Observation`] → [`OfficialBot`] 大脑 → 发 [`PlayerCommand`]。
//!
//! 用法：`official --addr <host:port> --slot <u8> --map <map.toml> [--level rookie|weak|medium|master] [--ai-config data/ai/levels.toml]`
//!
//! 公平性红线（设计反目标「官方在引擎内开挂」）：本入口与第三方 Bot 走
//! **同一条** [`bot_sdk::connect`] 公开协议（NDJSON + 握手），`engine` 只用于
//! 握手元数据（`ENGINE_VERSION` / [`engine::load_data`] → `ruleset_hash` /
//! `map_hash`，与 `bot_sdk` echo_bot 同口径）——大脑（[`official::OfficialBot`]）
//! 零 `engine` 依赖，只见过滤观察。宿主侧配套见
//! `cargo run -p engine --bin tcp_host`（对手可以是任意语言的第三方 Bot，
//! 如 `bots/examples/python_miner`）。

use std::path::PathBuf;
use std::process::ExitCode;

use bot_sdk::{connect, BotError, Connection};
use engine::{load_data, ENGINE_VERSION};
use protocol::{Handshake, PlayerCommand, Role, COORD_SCALE, HP_SCALE, MONEY_SCALE};

use official::{AiLevel, AiLevelsConfig, BotItem, BotRules, OfficialBot};

/// 默认节奏配置文件（相对工作目录；启动器/脚本约定在仓库根目录运行）。
const DEFAULT_AI_CONFIG_PATH: &str = "data/ai/levels.toml";

fn usage() -> &'static str {
    "用法: official --addr <host:port> --slot <u8> --map <map.toml> [--level rookie|weak|medium|master] [--ai-config data/ai/levels.toml]"
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut addr: Option<String> = None;
    let mut slot: Option<u8> = None;
    let mut map_path: Option<PathBuf> = None;
    let mut ai_config_path: Option<PathBuf> = None;
    let mut level = AiLevel::Weak;
    let mut teams_csv: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let next = args.get(i + 1).cloned();
        match (flag, next) {
            ("--addr", Some(v)) => addr = Some(v),
            ("--slot", Some(v)) => {
                match v.parse::<u8>() {
                    Ok(v) => slot = Some(v),
                    Err(_) => return fail(&format!("--slot 需要 u8: {v}")),
                }
            }
            ("--map", Some(v)) => map_path = Some(PathBuf::from(v)),
            ("--teams", Some(v)) => teams_csv = Some(v),
            ("--ai-config", Some(v)) => ai_config_path = Some(PathBuf::from(v)),
            ("--level", Some(v)) => match AiLevel::parse(&v) {
                Some(l) => level = l,
                None => return fail(&format!("--level 需要 rookie|weak|medium|master: {v}")),
            },
            _ => return fail(&format!("未知旗标或缺参数值: {flag}\n{}", usage())),
        }
        i += 2;
    }
    let (Some(addr), Some(slot), Some(map_path)) = (addr, slot, map_path) else {
        return fail(usage());
    };
    let ai_config_path =
        ai_config_path.unwrap_or_else(|| PathBuf::from(DEFAULT_AI_CONFIG_PATH));
    let ai_text = match std::fs::read_to_string(&ai_config_path) {
        Ok(t) => t,
        Err(e) => {
            return fail(&format!(
                "读取 AI 节奏配置失败 {}: {e}（可用 --ai-config 指定路径）",
                ai_config_path.display()
            ))
        }
    };
    let ai_levels = match AiLevelsConfig::from_toml(&ai_text) {
        Ok(c) => c,
        Err(e) => return fail(&format!("{}: {e}", ai_config_path.display())),
    };
    let rhythm = ai_levels.get(level);

    // 握手元数据取自同一份数据表（换算常量随协议契约；哈希随内容）——
    // 与宿主不一致会被 verify_handshake 拒连，这是预期行为。
    let (map, rules) = match load_data(&map_path) {
        Ok(d) => d,
        Err(e) => return fail(&format!("装载数据表失败: {e}")),
    };
    let owner_count = map
        .initial
        .iter()
        .map(|e| e.owner)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let teams = match teams_csv {
        Some(csv) => match engine::TeamAssignment::from_csv(&csv) {
            Ok(t) => t,
            Err(e) => return fail(&format!("--teams 非法: {e}")),
        },
        None => engine::TeamAssignment::ffa(owner_count),
    };
    let hs = Handshake {
        engine_version: ENGINE_VERSION.to_string(),
        ruleset_hash: rules.hash(),
        map_hash: map.hash(),
        coord_scale: COORD_SCALE as u32,
        hp_scale: HP_SCALE as u32,
        money_scale: MONEY_SCALE as u32,
        tick_hz: rules.tick_hz,
        teams: teams.as_slice().to_vec(),
        slot,
        role: Role::Player,
    };

    let mut conn = match connect(&addr, &hs) {
        Ok(c) => c,
        Err(e) => return fail(&format!("连接宿主失败: {e}")),
    };
    eprintln!("[official] 席位 {slot} 已连接 {addr}（握手逐字段校验通过）");

    eprintln!("[official] 难度 {}", level.id());
    eprintln!(
        "[official] 节奏配置 {}: 工作 {} tick / 休息 {} tick",
        ai_config_path.display(),
        rhythm.work_ticks,
        rhythm.rest_ticks
    );
    let bot_rules = bot_rules_from_engine(&rules);
    let map_w = map.w;
    let map_h = map.h;
    let mut bot = OfficialBot::with_level_map_and_rules(slot, level, map_w, map_h, bot_rules)
        .with_rhythm(rhythm)
        .with_map_layers(map.walk, map.build);
    loop {
        match conn.recv_obs() {
            Ok(Some(obs)) => {
                let cmds = bot.on_observation(&obs);
                if let Err(e) = flush_commands(&mut conn, &cmds) {
                    return fail(&e.to_string());
                }
            }
            // TCP 阻塞读不返回「暂无帧」（防御分支）。
            Ok(None) => continue,
            // 对端关闭 = 正常收尾（宿主结束对局）。TCP 收尾可能表现为 EOF
            // （`UnexpectedEnd`）或对端关闭导致的 reset/broken pipe——都是宿主
            // 正常结束，不按失败处理。
            Err(BotError::UnexpectedEnd) => return ExitCode::SUCCESS,
            Err(BotError::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::UnexpectedEof
                ) =>
            {
                return ExitCode::SUCCESS;
            }
            Err(e) => return fail(&e.to_string()),
        }
    }
}

/// 引擎 `Ruleset` → 官方 AI 的纯数据子集（lib 不依赖 engine，转换放 bin）。
fn bot_rules_from_engine(rules: &engine::Ruleset) -> BotRules {
    let mut items = std::collections::BTreeMap::new();
    for (&id, def) in &rules.items {
        let category = match def.category {
            engine::ItemCategory::Building => protocol::ProductionCategory::Building,
            engine::ItemCategory::Infantry => protocol::ProductionCategory::Infantry,
            engine::ItemCategory::Vehicle => protocol::ProductionCategory::Vehicle,
            engine::ItemCategory::Defense => protocol::ProductionCategory::Defense,
        };
        let (damage, range, cooldown_ticks) = match &def.weapon {
            Some(w) => (w.damage, w.range, w.cooldown_ticks),
            None => (0, 0, 0),
        };
        items.insert(
            id,
            BotItem {
                cost: def.cost,
                footprint: (def.footprint.0 as i32, def.footprint.1 as i32),
                power: def.power,
                is_unit: !matches!(category, protocol::ProductionCategory::Building | protocol::ProductionCategory::Defense),
                category,
                hp: def.hp,
                damage,
                range,
                cooldown_ticks,
                requires: def.requires,
            },
        );
    }
    BotRules {
        items,
        build_radius: rules.build_radius as i32,
        max_queue_per_category: rules.max_queue_per_category,
        production_rate_permille: rules.production_rate_permille,
    }
}


/// A16/O16：同帧指令批量写出（一次 `send_batch` → 一次 TCP 写入）。
/// 抽成 trait 便于单测用 mock 计数写入次数。
trait CommandWriter {
    fn write_batch(&mut self, cmds: &[PlayerCommand]) -> Result<(), BotError>;
}

impl CommandWriter for Connection {
    fn write_batch(&mut self, cmds: &[PlayerCommand]) -> Result<(), BotError> {
        self.send_batch(cmds)
    }
}

fn flush_commands<W: CommandWriter>(
    conn: &mut W,
    cmds: &[PlayerCommand],
) -> Result<(), BotError> {
    if cmds.is_empty() {
        return Ok(());
    }
    conn.write_batch(cmds)
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("official: {msg}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_rules_default_matches_first_toml() {
        let text = include_str!("../../../data/factions/first.toml");
        let rules = engine::Ruleset::from_toml(text).expect("first.toml");
        assert_eq!(bot_rules_from_engine(&rules), BotRules::first_faction_default());
    }

    #[test]
    fn ai_levels_config_default_matches_file() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/ai/levels.toml");
        let text = std::fs::read_to_string(path).expect("data/ai/levels.toml 应存在");
        let cfg = official::AiLevelsConfig::from_toml(&text).expect("levels.toml 应可解析");
        assert_eq!(cfg, official::AiLevelsConfig::default());
    }

    /// A16：3 条同帧指令只触发一次批量写（mock 写端计数）。
    #[test]
    fn flush_commands_batches_single_write() {
        struct MockWriter {
            writes: usize,
            lines: usize,
        }
        impl CommandWriter for MockWriter {
            fn write_batch(&mut self, cmds: &[PlayerCommand]) -> Result<(), BotError> {
                self.writes += 1;
                self.lines += cmds.len();
                Ok(())
            }
        }
        let cmds: Vec<PlayerCommand> = (1..=3u64)
            .map(|seq| PlayerCommand {
                player: 0,
                seq,
                tick: 10,
                kind: protocol::CommandKind::Stop { units: vec![] },
            })
            .collect();
        let mut w = MockWriter { writes: 0, lines: 0 };
        flush_commands(&mut w, &cmds).expect("批量写不应失败");
        assert_eq!(w.writes, 1, "3 条指令应合并为一次写调用");
        assert_eq!(w.lines, 3);
        flush_commands(&mut w, &[]).expect("空批次不应失败");
        assert_eq!(w.writes, 1, "空批次不写");
    }
}
