//! 最小 echo Bot：每帧观察回一条无害 [`CommandKind::Stop`]——只走通
//! 「收观察→发指令→进日志」链路，**不实现 AI**（决议 3）。

use engine::HeadlessBot;
use protocol::{CommandKind, Observation, PlayerCommand, PlayerId};

/// echo Bot：收到观察后发一条无害测试指令（`Stop`），`seq` 严格递增（从 1 起）。
/// 共享于 `echo_bot` 二进制（TCP 手动冒烟）与无头宿主集成测试（内存路径）。
pub struct EchoBot {
    player: PlayerId,
    next_seq: u64,
}

impl EchoBot {
    /// 指定席位的 echo Bot（`seq` 从 1 起严格递增）。
    pub fn new(player: PlayerId) -> EchoBot {
        EchoBot { player, next_seq: 1 }
    }

    /// 对一帧观察给出 echo 指令：`player` = 席位、`tick` 跟随观察（对齐提示
    /// 字段，引擎判定不读它）、`kind` = 无害 `Stop`（空选择集 = 无世界效果）。
    pub fn reply(&mut self, obs: &Observation) -> PlayerCommand {
        let cmd = PlayerCommand {
            player: self.player,
            seq: self.next_seq,
            tick: obs.tick,
            kind: CommandKind::Stop { units: Vec::new() },
        };
        self.next_seq += 1;
        cmd
    }
}

impl HeadlessBot for EchoBot {
    fn on_observation(&mut self, obs: &Observation) -> Option<PlayerCommand> {
        Some(self.reply(obs))
    }
}
