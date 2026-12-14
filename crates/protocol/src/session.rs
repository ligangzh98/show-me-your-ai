//! 会话握手校验：连接期逐字段比对本地权威握手与远端握手，不匹配**拒连**。
//!
//! # 语义契约（规则变更 = 协议破坏性变更）
//!
//! - **逐字段校验，缺一不可**：`engine_version`、`ruleset_hash`、`map_hash`、
//!   `coord_scale`、`hp_scale`、`money_scale`、`tick_hz`、`slot`、`role`——
//!   任一不符即拒连（[`HandshakeError`]），绝不「尽力兼容」（防「Bot 按旧规则
//!   写、引擎按新规则跑」的静默漂移）。
//! - **换算字段参与 `ruleset_hash` 计算**（数值语义契约：scale / `tick_hz` 变更
//!   即规则破坏性变更，须连带 `ruleset_hash` 变更）；哈希计算属数据表侧
//!   （Task 8 `ruleset.rs`），本模块只做字段相等校验——两道闸。
//! - [`verify_handshake`] 是纯函数、无 IO：宿主在连接层调用，`Ok(())` 后才为
//!   该连接挂载席位会话（`Session` 见 engine 侧 `crate::session`）。
//! - 字段 → 错误分组（比对顺序 = 字段契约序，先不符先报）：
//!   `engine_version` / `ruleset_hash` → [`HandshakeError::VersionMismatch`]
//!   （版本口径）；`map_hash` → [`HandshakeError::MapMismatch`]；
//!   `coord_scale` / `hp_scale` / `money_scale` / `tick_hz` →
//!   [`HandshakeError::ScaleMismatch`]（换算与时基口径）；`slot` / `role` →
//!   [`HandshakeError::RoleDenied`]（席位归属）。

use std::fmt;

use crate::types::Handshake;

/// 握手校验失败（拒连原因）。字段分组见 [`crate::session`] 模块文档。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakeError {
    /// 版本口径不符：`engine_version` 或 `ruleset_hash`。
    VersionMismatch,
    /// 地图不符：`map_hash`。
    MapMismatch,
    /// 换算/时基口径不符：`coord_scale` / `hp_scale` / `money_scale` / `tick_hz`。
    ScaleMismatch,
    /// 席位归属不符：`slot` 或 `role`（含旁观冒充参赛）。
    RoleDenied,
    /// 队伍配置不符：`teams`（空与非空视为不同；内容不等即拒）。
    TeamsMismatch,
}

impl fmt::Display for HandshakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            HandshakeError::VersionMismatch => "握手拒连：引擎版本/规则集哈希不匹配",
            HandshakeError::MapMismatch => "握手拒连：地图哈希不匹配",
            HandshakeError::ScaleMismatch => "握手拒连：换算/时基字段不匹配",
            HandshakeError::RoleDenied => "握手拒连：席位/角色不匹配",
            HandshakeError::TeamsMismatch => "握手拒连：队伍配置不匹配",
        };
        f.write_str(s)
    }
}

impl std::error::Error for HandshakeError {}

/// 逐字段比对本地权威握手（`local`）与远端握手（`remote`），任一不符即
/// [`HandshakeError`]（拒连）。比对顺序 = 字段契约序（`engine_version` →
/// `ruleset_hash` → `map_hash` → `coord_scale` → `hp_scale` → `money_scale`
/// → `tick_hz` → `teams` → `slot` → `role`），先不符先报。
pub fn verify_handshake(local: &Handshake, remote: &Handshake) -> Result<(), HandshakeError> {
    if local.engine_version != remote.engine_version {
        return Err(HandshakeError::VersionMismatch);
    }
    if local.ruleset_hash != remote.ruleset_hash {
        return Err(HandshakeError::VersionMismatch);
    }
    if local.map_hash != remote.map_hash {
        return Err(HandshakeError::MapMismatch);
    }
    if local.coord_scale != remote.coord_scale {
        return Err(HandshakeError::ScaleMismatch);
    }
    if local.hp_scale != remote.hp_scale {
        return Err(HandshakeError::ScaleMismatch);
    }
    if local.money_scale != remote.money_scale {
        return Err(HandshakeError::ScaleMismatch);
    }
    if local.tick_hz != remote.tick_hz {
        return Err(HandshakeError::ScaleMismatch);
    }
    // 队伍：两边都空 = 一致；一空一非空或内容不等 = 拒连。
    let teams_match = if local.teams.is_empty() && remote.teams.is_empty() {
        true
    } else {
        local.teams == remote.teams
    };
    if !teams_match {
        return Err(HandshakeError::TeamsMismatch);
    }
    if local.slot != remote.slot {
        return Err(HandshakeError::RoleDenied);
    }
    if local.role != remote.role {
        return Err(HandshakeError::RoleDenied);
    }
    Ok(())
}
