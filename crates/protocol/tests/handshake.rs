//! Task 6 集成：握手逐字段校验（规约 M0-PROTO 2/4 + 全局约束「握手必须逐字段校验」）。
//!
//! 覆盖：元数据哈希不符拒连、换算字段必带（缺失即解析错）、9 字段任一不符
//! 拒连矩阵。纯函数校验：无 IO、无墙钟、无 HashMap。

use protocol::{verify_handshake, Handshake, HandshakeError, Role};

/// 权威握手夹具（协议常量口径：coord 1024 / hp 256 / money 1、20 Hz、slot 0 参赛）。
fn local() -> Handshake {
    Handshake {
        engine_version: "0.1.0".to_string(),
        ruleset_hash: "ruleset-m0".to_string(),
        map_hash: "map-m0".to_string(),
        coord_scale: 1024,
        hp_scale: 256,
        money_scale: 1,
        tick_hz: 20,
        teams: vec![],
        slot: 0,
        role: Role::Player,
    }
}

/// 对 `local()` 施加一处扰动后校验，断言拒连错误为 `want`。
fn expect_err(tweak: impl FnOnce(&mut Handshake), want: HandshakeError) {
    let mut remote = local();
    tweak(&mut remote);
    assert_eq!(verify_handshake(&local(), &remote), Err(want), "扰动字段必须拒连");
}

/// 规约 M0-PROTO 2：元数据哈希不符即拒连——`ruleset_hash` 不符 → HandshakeError，
/// `engine_version` / `map_hash` 同类。任何不匹配不「尽力兼容」
/// （防「Bot 按旧规则写、引擎按新规则跑」的静默漂移）。
#[test]
fn test_handshake_metadata_hash_check() {
    assert_eq!(verify_handshake(&local(), &local()), Ok(()), "逐字段一致必须放行");

    expect_err(|h| h.ruleset_hash = "ruleset-OLD".to_string(), HandshakeError::VersionMismatch);
    expect_err(|h| h.engine_version = "0.0.9".to_string(), HandshakeError::VersionMismatch);
    expect_err(|h| h.map_hash = "map-OLD".to_string(), HandshakeError::MapMismatch);
}

/// 规约 M0-PROTO 4：握手必须**显式携带**换算字段（「或」废止）——缺 `coord_scale`
/// 一律解析报错（`hp_scale` / `money_scale` / `tick_hz` 同理）。scale 字段参与
/// `ruleset_hash` 计算（数值语义契约；哈希计算属数据表侧），故 scale 变更必须
/// 连带 `ruleset_hash` 变更，本模块再做字段相等校验兜底（`ScaleMismatch`，双闸）。
#[test]
fn test_handshake_carries_scale_fields() {
    for missing in ["coord_scale", "hp_scale", "money_scale", "tick_hz"] {
        let mut v = serde_json::to_value(local()).expect("Handshake 可序列化");
        v.as_object_mut().expect("Handshake 序列化为 JSON 对象").remove(missing);
        assert!(
            serde_json::from_value::<Handshake>(v).is_err(),
            "缺 {missing} 必须报错——换算字段必须显式携带"
        );
    }
    // 字段齐全 → 解析成功；scale 不符 → ScaleMismatch（与 ruleset_hash 双闸）
    let ok = serde_json::to_value(local()).expect("Handshake 可序列化");
    assert_eq!(serde_json::from_value::<Handshake>(ok).expect("字段齐全必须解析成功"), local());
    expect_err(|h| h.coord_scale = 512, HandshakeError::ScaleMismatch);
}

/// 全局约束：握手**逐字段**校验，9 字段任一不符 → 拒连
/// （错误分组：版本口径 → VersionMismatch、地图 → MapMismatch、换算/时基 →
/// ScaleMismatch、席位归属 → RoleDenied）。
#[test]
fn test_handshake_every_field_checked() {
    expect_err(|h| h.engine_version = "x".to_string(), HandshakeError::VersionMismatch);
    expect_err(|h| h.ruleset_hash = "x".to_string(), HandshakeError::VersionMismatch);
    expect_err(|h| h.map_hash = "x".to_string(), HandshakeError::MapMismatch);
    expect_err(|h| h.coord_scale = 2048, HandshakeError::ScaleMismatch);
    expect_err(|h| h.hp_scale = 1, HandshakeError::ScaleMismatch);
    expect_err(|h| h.money_scale = 2, HandshakeError::ScaleMismatch);
    expect_err(|h| h.tick_hz = 30, HandshakeError::ScaleMismatch);
    expect_err(|h| h.slot = 1, HandshakeError::RoleDenied);
    expect_err(|h| h.role = Role::Spectator, HandshakeError::RoleDenied);
}

/// 多席位：队伍映射进握手；不一致必须拒连（含一空一非空）。
#[test]
fn test_handshake_teams_mismatch_rejected() {
    let mut host = local();
    host.teams = vec![0, 1, 1, 1, 1];
    let mut bot = host.clone();
    bot.teams = vec![0, 1, 2, 3, 4];
    assert_eq!(
        verify_handshake(&host, &bot),
        Err(HandshakeError::TeamsMismatch),
        "teams 不一致必须拒连"
    );

    // 对端为空、宿主非空：旧 Bot 不能误入 1v4。
    assert_eq!(
        verify_handshake(&host, &local_without_teams(&host)),
        Err(HandshakeError::TeamsMismatch)
    );
    // 双方都空视为一致（M0/旧式 FFA）。
    let mut a = local();
    let mut b = local();
    a.teams.clear();
    b.teams.clear();
    assert_eq!(verify_handshake(&a, &b), Ok(()));
}

fn local_without_teams(h: &Handshake) -> Handshake {
    let mut out = h.clone();
    out.teams.clear();
    out
}

/// 缺 `teams` 键的旧线格式可解码（缺省空）；新宿主总是序列化该键。
#[test]
fn test_handshake_teams_default_empty() {
    let json = r#"{"engine_version":"0.1.0","ruleset_hash":"r","map_hash":"m","coord_scale":1024,"hp_scale":256,"money_scale":1,"tick_hz":20,"slot":0,"role":"Player"}"#;
    assert_eq!(
        serde_json::from_str::<Handshake>(json).expect("缺 teams 应可解码").teams,
        Vec::<u8>::new()
    );
}
