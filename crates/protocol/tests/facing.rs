//! `facing8` 契约：8 方向下标与精灵图集列号一致，且与旧客户端 `atan2` 口径等价。
//!
//! 单测单独成文件（不放 `src/types.rs`）：`engine` 的确定性门禁会扫描
//! `protocol/src/types.rs` 源码，代码里出现 `f32` 即判红，而这里的等价性
//! 对照必须用浮点 `atan2`。

use protocol::facing8;

/// 8 个正方向 + 静止。
#[test]
fn axis_and_diagonal_sectors() {
    assert_eq!(facing8(1, 0), 0); // 东
    assert_eq!(facing8(1, 1), 1); // 东南
    assert_eq!(facing8(0, 1), 2); // 南
    assert_eq!(facing8(-1, 1), 3); // 西南
    assert_eq!(facing8(-1, 0), 4); // 西
    assert_eq!(facing8(-1, -1), 5); // 西北
    assert_eq!(facing8(0, -1), 6); // 北
    assert_eq!(facing8(1, -1), 7); // 东北
    assert_eq!(facing8(0, 0), 0); // 静止按东
}

/// 22.5° 扇区边界行为（tan 22.5° ≈ 0.41421）。
#[test]
fn near_axis_stays_on_axis() {
    assert_eq!(facing8(100, 27), 0); // 偏 15°
    assert_eq!(facing8(27, 100), 2);
    assert_eq!(facing8(-100, 27), 4);
    assert_eq!(facing8(-27, -100), 6);
    assert_eq!(facing8(100, 58), 1); // 偏 30° → 对角
    assert_eq!(facing8(58, 100), 1);
    assert_eq!(facing8(-100, 58), 3);
    assert_eq!(facing8(58, -100), 7);
}

/// 与 `atan2` 取整口径逐点一致：保证整数版和旧浮点版对同一位移给出同一下标。
#[test]
fn matches_atan2_rounding() {
    for dx in -40i64..=40 {
        for dy in -40i64..=40 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let ang = (dy as f32).atan2(dx as f32);
            let k = (ang / (std::f32::consts::PI / 4.0)).round() as i64;
            assert_eq!(facing8(dx, dy), k.rem_euclid(8) as u8, "dx={dx} dy={dy}");
        }
    }
}
