//! 指令入队：宽限判定 / 去重 / 上限 / 排序出队。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **指令顺序绝不依赖网络到达序**：队列键 `(tick_to_apply, player, seq)`，
//!   `BTreeMap` 自然序即「`player_id` 升序 → 席位内 `seq` 升序」的应用顺序。
//! - **`seq` 语义**：发送方**严格递增**的序列号；每席位引擎水位（[`SeqWatermark`]）
//!   **只前进**，`seq ≤` 水位的重传**幂等丢弃**（[`DropReason::DuplicateSeq`]，
//!   **跨 tick 同样生效**）。水位在应用阶段推进至本 tick 批次（生效 + 丢弃占位）
//!   处理过的最大 `seq`——同 tick 批次内乱序到达不受水位影响。
//! - **N = 1**：`submit` 只入队，[`crate::engine::Engine::step`] 开头把
//!   `tick_to_apply == world.tick` 的批次按序生效。入队时 `tick_to_apply`
//!   恒等于当前逻辑 tick（宽限内外都一样——宽限只决定收不收，不改变归属）。
//! - **宽限**：迟到以**引擎入队时刻**（逻辑时钟）相对当前逻辑 tick 截止计，
//!   绝不读客户端 `cmd.tick`（设计：不以客户端本地墙钟为准）。截止后
//!   `grace_ms`（**按席位角色取值**：human 10ms / Bot 0ms，见 [`crate::session`]，
//!   由 [`crate::engine::Engine::submit`] 传入）内到达仍归入当前 tick；
//!   宽限外 [`DropReason::TooLate`] 记空操作，
//!   **绝不顺延**到下 tick（顺延 = 回放错位）。
//!   **TCP 宿主用读取窗口实现宽限**（realtime 模式在 tick 边界后对真人席位
//!   额外开 10ms 只读窗口），`TooLate` 判定服务于无头/内存宿主。
//! - **丢弃一律记空操作**（[`NoOpRecord`]）：TooLate / OverCap / DuplicateSeq。
//! - **生效上限 = `cmd_cap_per_tick` 条/tick/席位，唯一丢弃口径 = 规范序丢更大
//!   `seq`**：[`drain`]（即 `step()` 应用阶段）按 `seq` 升序取最小 N 条生效，
//!   更大 `seq` 记空操作（[`DropReason::OverCap`]）——丢弃集合由排序决定，
//!   **与到达序无关**（不再「先到先生效」）。
//! - **硬内存护栏 [`ADMIT_HARD_CAP`]（2048 条/tick/席位）**：`submit` 超界直接
//!   `Err(OverCap)` 拒收（先到先拒）。**被拒提交也计入**该计数（[`note_attempt`]）
//!   ——同一席位本 tick 超限后直接拒收、不再记录空操作。**超过硬护栏属违约洪泛，
//!   以权威日志为准**（确定性契约对违约输入豁免）。
//! - **空操作记录有界**（[`NO_OP_RECORD_CAP`]）：`pending_no_ops` 每 tick 至多
//!   记录该条数，超出后停止记录并累计截断计数（引擎 `no_ops_truncated`）——
//!   拒绝洪泛不得无界增长日志/内存；空操作不参与世界复现。
//! - 本文件不碰世界状态；应用语义在 [`crate::engine`] 的 tick 循环（Task 9-15 填充）。

use std::collections::BTreeMap;

use protocol::{PlayerCommand, PlayerId};
use serde::{Deserialize, Serialize};

use crate::engine::EngineConfig;

/// 硬内存护栏：每 tick 每席位 `submit` 最多收下的条数（防恶意洪泛）。
/// 超界直接 [`DropReason::OverCap`] 拒收（先到先拒）。
/// **超过硬护栏属违约洪泛，以权威日志为准**（确定性契约对违约输入豁免）。
pub(crate) const ADMIT_HARD_CAP: usize = 2048;

/// 每 tick 归档的空操作记录上限（E11：submit 期与 drain 期共享同一上限）：
/// 超出后**停止记录**并累计截断计数（[`crate::engine::Engine::no_ops_truncated`]）
/// ——拒绝指令洪泛不得无界增长权威日志/内存。空操作只是日志占位，不参与世界复现。
pub const NO_OP_RECORD_CAP: usize = 256;

/// 每 tick 每席位**提交尝试**计数（含被拒）：与 [`ADMIT_HARD_CAP`] 同口径，
/// 超限后该席位本 tick 后续提交直接拒收、不再记录（违约洪泛豁免）。
pub(crate) type AttemptCounter = BTreeMap<(u64, PlayerId), u32>;

/// 待生效指令队列：键 `(tick_to_apply, player, seq)`。
/// 迭代序即应用序（tick → `player_id` 升序 → `seq` 升序）。
pub(crate) type PendingMap = BTreeMap<(u64, PlayerId, u64), PlayerCommand>;

/// 每席位 `seq` 水位：已处理（生效或记空操作）的最大 `seq`。
/// 发送方严格递增，水位只前进；`seq ≤` 水位的重传幂等丢弃（跨 tick 同样生效）。
pub(crate) type SeqWatermark = BTreeMap<PlayerId, u64>;

/// 提交失败。丢弃并记空操作的分支：[`SubmitError::TooLate`] / [`SubmitError::OverCap`] /
/// [`SubmitError::DuplicateSeq`]（指令不入队、不影响世界、记空操作）；
/// [`SubmitError::WrongRole`] 为**协议违规**（越权），不入队也不记账（见
/// [`crate::engine::Engine::submit`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitError {
    /// 引擎入队时刻已超「当前逻辑 tick 截止 + 席位角色宽限」——记空操作，不顺延。
    TooLate,
    /// 硬内存护栏拒收（[`ADMIT_HARD_CAP`] 条/tick/席位，先到先拒）——
    /// 违约洪泛豁免，以权威日志为准。
    OverCap,
    /// 同 `(player, seq)` 重复，或 `seq ≤` 席位水位的跨 tick 重传——
    /// 保留先生效者，后到者幂等丢弃记空操作。
    DuplicateSeq,
    /// 席位角色/归属不符（Task 6 [`crate::session::Session::check_submit`] 校验）：
    /// 未挂载会话 / 旁观发指令 / A 席位冒用 B 的 `player` 字段 / 伪造会话——
    /// **协议违规**：不入队、不占水位、不记空操作，`Err` 即违规信号。
    WrongRole,
}

/// 空操作原因（与 [`SubmitError`] 的丢弃分支一一对应）。
/// 序列化为变体名字符串（指令日志行 `"reason":"TooLate"` 等口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DropReason {
    TooLate,
    /// 生效上限规范序丢弃（丢更大 `seq`）或硬护栏拒收——记空操作。
    OverCap,
    /// 同 tick 重复或 ≤ 席位水位的跨 tick 重传——幂等丢弃记空操作。
    DuplicateSeq,
}

impl From<DropReason> for SubmitError {
    fn from(r: DropReason) -> Self {
        match r {
            DropReason::TooLate => SubmitError::TooLate,
            DropReason::OverCap => SubmitError::OverCap,
            DropReason::DuplicateSeq => SubmitError::DuplicateSeq,
        }
    }
}

/// 空操作记录：被丢弃指令的占位条目（Task 5 指令日志落盘；不影响世界）。
/// 日志行线格式 `{"player":..,"seq":..,"reason":..}`（键序即字段序，
/// `seq` 走严格整数通道）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoOpRecord {
    pub player: PlayerId,
    #[serde(with = "protocol::serde_int::strict_int")]
    pub seq: u64,
    pub reason: DropReason,
}

/// 逻辑 tick 长度（毫秒）：`1000 / tick_hz`（整除，tick_hz > 0 由 [`crate::engine::Engine::new`] 校验）。
fn tick_len_ms(cfg: &EngineConfig) -> u64 {
    1000 / u64::from(cfg.tick_hz)
}

/// 记录一次提交尝试（含被拒）：返回 `true` = 仍在硬护栏内，`false` = 本 tick
/// 本席位已超 [`ADMIT_HARD_CAP`]，调用方应**直接拒收、不再记录空操作**。
///
/// 计数与到达序无关（每 tick 每席位一个计数），只用于**内存/日志上界**；
/// 生效顺序仍由 [`drain`] 的规范序决定。
pub(crate) fn note_attempt(attempts: &mut AttemptCounter, tick: u64, player: PlayerId) -> bool {
    let count = attempts.entry((tick, player)).or_insert(0);
    *count = count.saturating_add(1);
    *count <= ADMIT_HARD_CAP as u32
}

/// 丢弃不再可能被提交的旧 tick 尝试计数（step 归档后清理，防跨 tick 无界增长）。
pub(crate) fn prune_attempts(attempts: &mut AttemptCounter, keep_from_tick: u64) {
    attempts.retain(|(tick, _), _| *tick >= keep_from_tick);
}

/// 当前逻辑 tick 的截止时刻（逻辑毫秒）：tick `T` 覆盖 `[T*len, (T+1)*len)`。
pub(crate) fn tick_deadline_ms(cfg: &EngineConfig, tick: u64) -> u64 {
    tick.saturating_add(1).saturating_mul(tick_len_ms(cfg))
}

/// 入队判定（水位去重 → 宽限 → 同 tick 去重 → 硬护栏），全序确定：判定顺序写死。
/// 会话校验（角色/归属）在 [`crate::engine::Engine::submit`] 先于此完成。
/// `grace_ms` 为**席位角色宽限**（human 10ms / Bot 0ms，见 [`crate::session`]）。
/// 成功则写入 `pending`（键 `(tick, player, seq)`）；失败返回丢弃原因，
/// 由 [`crate::engine::Engine::submit`] 记空操作。
pub(crate) fn admit(
    pending: &mut PendingMap,
    watermark: &SeqWatermark,
    cfg: &EngineConfig,
    now_ms: u64,
    tick: u64,
    grace_ms: u64,
    cmd: PlayerCommand,
) -> Result<(), DropReason> {
    // ① 水位去重：`seq ≤` 席位水位 = 重传（**跨 tick 同样生效**），幂等丢弃。
    //    水位只在应用阶段推进（见 [`drain`]），故本 tick 批次内乱序到达不受影响。
    if let Some(&seen) = watermark.get(&cmd.player) {
        if cmd.seq <= seen {
            return Err(DropReason::DuplicateSeq);
        }
    }
    // ② 宽限：引擎入队时刻 vs 当前逻辑 tick 截止。宽限内（含恰在宽限末端，≤ 口径）
    //    归入当前 tick；宽限外记空操作，绝不顺延。
    if now_ms > tick_deadline_ms(cfg, tick).saturating_add(grace_ms) {
        return Err(DropReason::TooLate);
    }
    // ③ 同 tick 去重：批次内 (player, seq) 保留先到者（后到者记空操作）。
    let key = (tick, cmd.player, cmd.seq);
    if pending.contains_key(&key) {
        return Err(DropReason::DuplicateSeq);
    }
    // ④ 硬内存护栏已在 `Engine::submit` 前经 [`note_attempt`] 计数（含被拒提交，
    //    每 tick 每席位 [`ADMIT_HARD_CAP`] 条，先到先拒）——`pending` 中同席位
    //    条目数不可能超过尝试次数，故不再做 O(n) range count（PF7：删除重复计数）；
    //    生效上限（`cmd_cap_per_tick`）的规范序裁决仍在 [`drain`]。
    pending.insert(key, cmd);
    Ok(())
}

/// 出队本 tick 生效的批次：按 `(player, seq)` 升序（`BTreeMap` 自然序）。
///
/// **生效上限与丢弃口径（与 `step()` 同一条规则）**：每席位按规范序（`seq`
/// 升序）取最小 `cap` 条生效，更大 `seq` 丢弃记空操作（[`DropReason::OverCap`]）
/// ——丢弃集合由排序决定，与到达序无关。`submit`/[`admit`] 只拦硬护栏
/// （[`ADMIT_HARD_CAP`]），`cap = cmd_cap_per_tick` 的裁决只发生在这里，
/// 批量注入/回放路径复用本函数时同一口径，无第二条丢弃规则。
///
/// 同时推进 [`SeqWatermark`]（只前进）：本 tick 批次（生效 + 丢弃）处理过的
/// 最大 `seq`——之后 `seq ≤` 水位的重传幂等丢弃（跨 tick）。
pub(crate) fn drain(
    pending: &mut PendingMap,
    watermark: &mut SeqWatermark,
    tick: u64,
    cap: u32,
) -> (Vec<PlayerCommand>, Vec<NoOpRecord>) {
    let keys: Vec<(u64, PlayerId, u64)> = pending
        .range((tick, 0, 0)..=(tick, u8::MAX, u64::MAX))
        .map(|(k, _)| *k)
        .collect();
    let mut applied = Vec::new();
    let mut no_ops = Vec::new();
    let mut per_player: BTreeMap<PlayerId, u32> = BTreeMap::new();
    for key in keys {
        let cmd = pending.remove(&key).expect("键来自 range，必存在");
        // 水位只前进：批次内全部条目（生效或丢弃）都算已处理，重传一律幂等丢弃。
        let w = watermark.entry(cmd.player).or_insert(cmd.seq);
        if cmd.seq > *w {
            *w = cmd.seq;
        }
        let count = per_player.entry(cmd.player).or_insert(0);
        if *count >= cap {
            no_ops.push(NoOpRecord {
                player: cmd.player,
                seq: cmd.seq,
                reason: DropReason::OverCap,
            });
        } else {
            *count += 1;
            applied.push(cmd);
        }
    }
    (applied, no_ops)
}
