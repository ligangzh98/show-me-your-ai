//! echo Bot 示例（**真实 TCP，手动冒烟用**）：连接 → 每帧观察回一条无害 `Stop`。
//!
//! 用法：`echo_bot --addr <host:port> --slot <u8>`
//!
//! 宿主为 `cargo run -p engine --bin tcp_host`（`--map` 数据须与本机一致）；
//! 确定性链路验收走 [`bot_sdk::connect_memory`]（集成测试，不起真实 TCP）。
//! 握手字段取 **M0 空图真哈希**口径（[`engine::m0_map`] / [`engine::m0_rules`]），
//! 与宿主不一致会被 [`protocol::verify_handshake`] 拒连——这是预期行为。

use std::process::ExitCode;

use bot_sdk::{connect, BotError, EchoBot};
use engine::EngineConfig;
use protocol::{Handshake, Role, COORD_SCALE, HP_SCALE, MONEY_SCALE};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut addr: Option<String> = None;
    let mut slot: Option<u8> = None;

    let mut i = 0;
    while i < args.len() {
        let next = args.get(i + 1).cloned();
        match (args[i].as_str(), next) {
            ("--addr", Some(v)) => addr = Some(v),
            ("--slot", Some(v)) => match v.parse::<u8>() {
                Ok(v) => slot = Some(v),
                Err(_) => return fail(&format!("--slot 需要 u8: {v}")),
            },
            (other, _) => return fail(&format!("未知旗标或缺参数值: {other}")),
        }
        i += 2;
    }
    let (Some(addr), Some(slot)) = (addr, slot) else {
        return fail("用法: echo_bot --addr <host:port> --slot <u8>");
    };

    let hs = Handshake {
        engine_version: engine::ENGINE_VERSION.to_string(),
        ruleset_hash: engine::m0_ruleset_hash(),
        map_hash: engine::m0_map().hash(),
        coord_scale: COORD_SCALE as u32,
        hp_scale: HP_SCALE as u32,
        money_scale: MONEY_SCALE as u32,
        tick_hz: EngineConfig::default().tick_hz,
        teams: Vec::new(),
        slot,
        role: Role::Player,
    };

    let mut conn = match connect(&addr, &hs) {
        Ok(conn) => conn,
        Err(e) => return fail(&e.to_string()),
    };
    let mut bot = EchoBot::new(slot);
    loop {
        // TCP 帧来自远端宿主（宿主侧经 `Engine::observation` 构建、按 tick 下发）。
        match conn.recv_obs() {
            Ok(Some(obs)) => {
                if let Err(e) = conn.send(bot.reply(&obs)) {
                    return fail(&e.to_string());
                }
            }
            // TCP 阻塞读不返回「暂无帧」（防御分支）。
            Ok(None) => continue,
            // 对端关闭 = 正常收尾（宿主结束对局）。
            Err(BotError::UnexpectedEnd) => return ExitCode::SUCCESS,
            Err(e) => return fail(&e.to_string()),
        }
    }
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("echo_bot: {msg}");
    ExitCode::FAILURE
}
