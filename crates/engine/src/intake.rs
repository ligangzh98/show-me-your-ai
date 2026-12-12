//! 指令入队：宽限判定 / 去重 / 上限 / 排序出队。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **指令顺序绝不依赖网络到达序**：队列键 `(tick_to_apply, player, seq)`，
//!   `BTreeMap` 自然序即「`player_id` 升序 → 席位内 `seq` 升序」的应用顺序。
//! - **N = 1**：`submit` 只入队，[`crate::engine::Engine::step`] 开头把
//!   `tick_to_apply == world.tick` 的批次按序生效。入队时 `tick_to_apply`
//!   恒等于当前逻辑 tick（宽限内外都一样——宽限只决定收不收，不改变归属）。
//! - **宽限**：迟到以**引擎入队时刻**（逻辑时钟）相对当前逻辑 tick 截止计，
//!   绝不读客户端 `cmd.tick`（设计：不以客户端本地墙钟为准）。截止后
//!   `grace_ms` 内到达仍归入当前 tick；宽限外 [`DropReason::TooLate`] 记空操作，
//!   **绝不顺延**到下 tick（顺延 = 回放错位）。
//! - **丢弃一律记空操作**（[`NoOpRecord`]）：TooLate / OverCap / DuplicateSeq。
//!   同 `(tick, player, seq)` 先到者保留；上限 `cmd_cap_per_tick` 条/tick/席位。
//! - 本文件不碰世界状态；应用语义在 [`crate::engine`] 的 tick 循环（Task 9-15 填充）。

use std::collections::BTreeMap;

use protocol::{PlayerCommand, PlayerId};

use crate::engine::EngineConfig;

/// 待生效指令队列：键 `(tick_to_apply, player, seq)`。
/// 迭代序即应用序（tick → `player_id` 升序 → `seq` 升序）。
pub(crate) type PendingMap = BTreeMap<(u64, PlayerId, u64), PlayerCommand>;

/// 提交失败。全部是「丢弃并记空操作」类：指令不入队、不影响世界。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitError {
    /// 引擎入队时刻已超「当前逻辑 tick 截止 + grace_ms」——记空操作，不顺延。
    TooLate,
    /// 本 tick 该席位已满（`cmd_cap_per_tick`）——记空操作。
    OverCap,
    /// 同一 tick 批次内 `(player, seq)` 重复——保留先到者，后到者记空操作。
    DuplicateSeq,
    /// 席位角色/归属不符（Task 6 Session 接管校验；本任务不触发）。
    WrongRole,
}

/// 空操作原因（与 [`SubmitError`] 的丢弃分支一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    TooLate,
    OverCap,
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

/// 空操作记录：被丢弃指令的占位条目（Task 5 日志复用；不影响世界）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoOpRecord {
    pub player: PlayerId,
    pub seq: u64,
    pub reason: DropReason,
}

/// 逻辑 tick 长度（毫秒）：`1000 / tick_hz`（整除，tick_hz > 0 由 [`crate::engine::Engine::new`] 校验）。
fn tick_len_ms(cfg: &EngineConfig) -> u64 {
    1000 / u64::from(cfg.tick_hz)
}

/// 当前逻辑 tick 的截止时刻（逻辑毫秒）：tick `T` 覆盖 `[T*len, (T+1)*len)`。
pub(crate) fn tick_deadline_ms(cfg: &EngineConfig, tick: u64) -> u64 {
    tick.saturating_add(1).saturating_mul(tick_len_ms(cfg))
}

/// 入队判定（宽限 → 去重 → 上限），全序确定：判定顺序写死。
/// 成功则写入 `pending`（键 `(tick, player, seq)`）；失败返回丢弃原因，
/// 由 [`crate::engine::Engine::submit`] 记空操作。
pub(crate) fn admit(
    pending: &mut PendingMap,
    cfg: &EngineConfig,
    now_ms: u64,
    tick: u64,
    cmd: PlayerCommand,
) -> Result<(), DropReason> {
    // ① 宽限：引擎入队时刻 vs 当前逻辑 tick 截止。宽限内（含恰在宽限末端，≤ 口径）
    //    归入当前 tick；宽限外记空操作，绝不顺延。
    if now_ms > tick_deadline_ms(cfg, tick).saturating_add(cfg.grace_ms) {
        return Err(DropReason::TooLate);
    }
    // ② 去重：同 tick 批次内 (player, seq) 保留先到者（后到者记空操作）。
    let key = (tick, cmd.player, cmd.seq);
    if pending.contains_key(&key) {
        return Err(DropReason::DuplicateSeq);
    }
    // ③ 上限：每 tick 每席位 `cmd_cap_per_tick` 条（到达序超限者丢弃——
    //    规约「第 257 条 → Err(OverCap)」）。
    let count = pending.range((tick, cmd.player, 0)..=(tick, cmd.player, u64::MAX)).count();
    if count >= cfg.cmd_cap_per_tick as usize {
        return Err(DropReason::OverCap);
    }
    pending.insert(key, cmd);
    Ok(())
}

/// 出队本 tick 生效的批次：按 `(player, seq)` 升序（`BTreeMap` 自然序）。
///
/// 防御性上限：每席位最多 `cap` 条，超出（同席位更大 `seq`）丢弃记空操作。
/// 正常提交路径已在 [`admit`] 拦截，此处是不变量护栏——批量注入/回放路径
/// 复用本函数时同样安全，且丢弃集合由排序决定（与到达序无关）。
pub(crate) fn drain(
    pending: &mut PendingMap,
    tick: u64,
    cap: u32,
) -> (Vec<PlayerCommand>, Vec<NoOpRecord>) {
    let keys: Vec<(u64, PlayerId, u64)> =
        pending.range((tick, 0, 0)..=(tick, u8::MAX, u64::MAX)).map(|(k, _)| *k).collect();
    let mut applied = Vec::new();
    let mut no_ops = Vec::new();
    let mut per_player: BTreeMap<PlayerId, u32> = BTreeMap::new();
    for key in keys {
        let cmd = pending.remove(&key).expect("键来自 range，必存在");
        let count = per_player.entry(cmd.player).or_insert(0);
        if *count >= cap {
            no_ops.push(NoOpRecord { player: cmd.player, seq: cmd.seq, reason: DropReason::OverCap });
        } else {
            *count += 1;
            applied.push(cmd);
        }
    }
    (applied, no_ops)
}
