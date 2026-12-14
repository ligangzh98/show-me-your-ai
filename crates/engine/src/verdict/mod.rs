//! 终局裁决（**唯一权威规则集**）：设计「### 终局裁决（唯一权威）」小节的代码化。
//!
//! # 语义契约（规则变更 = 协议破坏性变更）
//!
//! 设计该小节是终局判定的**唯一权威**；本模块是其唯一实现落点——
//! **裁决逻辑禁止散布到 [`evaluate`] 之外**（前几轮三次同构自撞的根源正是
//! 裁决规则散落多处）。其余任何代码提及 `rout` / `timeout` / `resign` /
//! `disconnect` 时只引用本模块，不另写规则。
//!
//! - **败因与终局原因**：**席位败因** = [`Reason::Rout`]（无可重建建造手段，
//!   谓词 [`rout::has_build_means`]）、[`Reason::Resign`]（投降指令）、
//!   [`Reason::Disconnect`]（席位断开/崩溃）；**全局终局原因** =
//!   [`Reason::Timeout`]（软超时上限，不归属席位）。枚举扩展视为协议破坏性变更。
//! - **唯一评估点**：每 tick 模拟步进**结束后**的稳定状态（[`crate::engine::Engine::step`]
//!   ③ 相位调用 [`evaluate`] 并缓存）。所有败因在此**齐套**后一次性裁决，
//!   **不存在任何抢跑于稳定评估点的终局**——含 `resign`（投降指令到达即入指令
//!   日志，但败因与其余同场生效）、含 `rout`（「一旦满足击溃条件 → 立即终局」
//!   的旧措辞**废止**：rout 不得抢在同 tick 其它败因之前）。
//! - **裁决顺序**（见 [`decision_table`]）：① 双方各有席位败因（不论类别）→
//!   **一律平局**（跨类不适用任何优先级）；② 只有一方有席位败因 → 该方负；
//!   ③ reason 优先级 `resign > disconnect > rout > timeout` **只做 reason 细分
//!   与败因标注**，不产生跨类胜负裁决。
//! - **timeout**：仅当评估点**无任何席位败因**且到达上限时走计分（[`timeout_score`]：
//!   存活建造厂数 > 陆军总价值 > 剩余资金，字典序）；**不进败因集合、不参与
//!   双败平局凑数**——「A rout + B timeout → 平局」不存在（一方 rout 的评估点，
//!   timeout 根本不被评估）。
//! - **防刷底线（自动成立）**：崩溃/投降**永远不能赢**，最多在对手同 tick 恰有
//!   败因时捞到平局（单 tick 巧合，且离场照实记录在案）。
//! - **终局事件结构**：每席位 [`PlayerResult`] = `result ∈ win | lose | draw`
//!   + `reason`（同方多败因按优先级取首项）；顶层 [`EndState::outcome`] =
//!   `winner_slot | draw` 摘要。**平局一律同口径**：互灭（双方 rout）与跨类双败
//!   （如 A rout + B disconnect）都记双方 `draw` + 各自 `reason`（不许单 reason
//!   标量了事——否则丢对手败因，日志与回放语义不完整）。
//! - **引擎自身崩溃 = 全局故障**：不属任何席位败因、不生成席位 result
//!   （[`evaluate`] 是**纯席位语义**——没有引擎故障输入通道，[`EndState::detail`]
//!   只含对局席位）。宿主记 engine fault，不判某方负。
//! - **离场语义**：显式投降（[`Reason::Resign`]，`Resign` 指令）与席位断开/崩溃
//!   （[`Reason::Disconnect`]，[`crate::engine::Engine::mark_disconnected`] 上报）
//!   分别记录；两种离场下引擎照常收尾出终局事件。⚠️ 一致性口径（by design）：
//!   可复现只承诺「日志 → 回放」层；实时局离场落哪个 tick 由墙钟/调度决定，
//!   **单测只测回放路径**，不断言「实时断开必然落在某个固定 tick」。
//!
//! 确定性卫生：裁决只读整数/定点状态、`BTreeMap`/`BTreeSet` 稳定序，无浮点、
//! 无 `HashMap`/墙钟。

pub mod decision_table;
pub mod rout;
pub mod update;

pub use decision_table::{evaluate, timeout_score};
pub use update::{destroy_seat, update};
pub use rout::has_build_means;

use std::collections::BTreeMap;

use protocol::PlayerId;

/// 终局原因（败因/终局缘由标注）。
///
/// **席位败因** = [`Self::Rout`] / [`Self::Resign`] / [`Self::Disconnect`]；
/// [`Self::Timeout`] 是**全局终局原因**（不归属席位、不进败因集合、不参与
/// 双败平局）。**枚举扩展 = 协议破坏性变更**。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reason {
    /// 击溃：无可重建建造手段（[`rout::has_build_means`] == false）。
    Rout,
    /// 软超时上限（全局终局原因；仅在无任何席位败因时经计分生效）。
    Timeout,
    /// 投降指令（显式离场）。
    Resign,
    /// 席位断开/崩溃（离场）。
    Disconnect,
}

/// 单席位终局裁决（win / lose / draw）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    Win,
    Lose,
    Draw,
}

/// 顶层终局摘要（`winner_slot | draw`）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// 胜方席位。
    Winner(PlayerId),
    /// 平局。
    Draw,
}

/// 单席位终局结果：`result` + `reason`（同方多败因按优先级取首项）。
///
/// `reason` = **该席位自己的败因首项**（平局双方各记各的）；胜方无自身败因，
/// 记**终局缘由**（对手败因首项，或 [`Reason::Timeout`] 计分终局）——
/// 不丢对手败因，日志与回放语义完整。**打印层勿把胜方 `reason` 当成本方败因**：
/// 用 [`result_label`] / [`describe_end_state`] 生成「WIN (opponent resigned)」
/// 这类明确措辞。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PlayerResult {
    pub verdict: Verdict,
    pub reason: Reason,
}

/// 单席位结果的展示标签（打印层统一口径）：胜方 reason 明确标为对手败因/超时。
pub fn result_label(verdict: Verdict, reason: Reason) -> String {
    match verdict {
        Verdict::Win => match reason {
            Reason::Rout => "WIN (opponent routed)".to_string(),
            Reason::Resign => "WIN (opponent resigned)".to_string(),
            Reason::Disconnect => "WIN (opponent disconnected)".to_string(),
            Reason::Timeout => "WIN (timeout score)".to_string(),
        },
        Verdict::Lose => match reason {
            Reason::Rout => "LOSE (routed)".to_string(),
            Reason::Resign => "LOSE (resigned)".to_string(),
            Reason::Disconnect => "LOSE (disconnected)".to_string(),
            Reason::Timeout => "LOSE (timeout score)".to_string(),
        },
        Verdict::Draw => match reason {
            Reason::Rout => "DRAW (mutual rout)".to_string(),
            Reason::Resign => "DRAW (resign)".to_string(),
            Reason::Disconnect => "DRAW (disconnect)".to_string(),
            Reason::Timeout => "DRAW (timeout)".to_string(),
        },
    }
}

/// 终局摘要的单行展示（bin 输出用）：`end_state: winner seat 0; seat 0: WIN
/// (opponent resigned); seat 1: LOSE (resigned)`。
pub fn describe_end_state(end: &EndState) -> String {
    let outcome = match end.outcome {
        Outcome::Winner(slot) => format!("winner seat {slot}"),
        Outcome::Draw => "draw".to_string(),
    };
    let mut out = format!("end_state: {outcome}");
    for (seat, r) in &end.detail {
        out.push_str(&format!("; seat {seat}: {}", result_label(r.verdict, r.reason)));
    }
    out
}

/// 终局事件：顶层摘要 + 每席位结果（键 = 对局席位，**只含对局席位**）。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct EndState {
    /// 顶层摘要（`winner_slot | draw`）。
    pub outcome: Outcome,
    /// 每席位结果（`BTreeMap` 键序稳定）。
    pub detail: BTreeMap<PlayerId, PlayerResult>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 打印层口径：胜方 reason 不是本方败因——必须明确标为「对手败因」。
    #[test]
    fn test_winner_reason_labels_are_explicit() {
        assert_eq!(result_label(Verdict::Win, Reason::Resign), "WIN (opponent resigned)");
        assert_eq!(result_label(Verdict::Win, Reason::Rout), "WIN (opponent routed)");
        assert_eq!(
            result_label(Verdict::Win, Reason::Disconnect),
            "WIN (opponent disconnected)"
        );
        assert_eq!(result_label(Verdict::Lose, Reason::Resign), "LOSE (resigned)");
        assert_eq!(result_label(Verdict::Draw, Reason::Rout), "DRAW (mutual rout)");
        let end = EndState {
            outcome: Outcome::Winner(0),
            detail: BTreeMap::from([
                (0, PlayerResult { verdict: Verdict::Win, reason: Reason::Resign }),
                (1, PlayerResult { verdict: Verdict::Lose, reason: Reason::Resign }),
            ]),
        };
        assert_eq!(
            describe_end_state(&end),
            "end_state: winner seat 0; seat 0: WIN (opponent resigned); seat 1: LOSE (resigned)"
        );
    }
}
