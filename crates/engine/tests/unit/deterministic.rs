//! M0-UNIT 1/5：定点 trunc 舍入奇对称 + 溢出饱和（规约 `deterministic.rs`）。
//!
//! 后续任务（移动积分器、状态哈希覆盖）在此文件追加测试。

use protocol::{take_overflow_event, Fixed};

#[test]
fn test_trunc_symmetric() {
    let _ = take_overflow_event(); // 清残留，保证断言起点干净

    // trunc(-3/2) == -trunc(3/2) == ±1（语义整数口径：from_int → 运算 → to_int）
    let neg = Fixed::from_int(-3).div_trunc(Fixed::from_int(2)).to_int();
    let pos = Fixed::from_int(3).div_trunc(Fixed::from_int(2)).to_int();
    assert_eq!(neg, -1, "trunc(-3/2) 应为 -1");
    assert_eq!(pos, 1, "trunc(3/2) 应为 1");
    assert_eq!(neg, -pos, "trunc 必须奇对称 trunc(-x) = -trunc(x)");

    // div_trunc 自身向零截断：非精确除法同样奇对称（-3072/7 = -438.857… → -438）
    assert_eq!(Fixed(-3).div_trunc(Fixed(7)), Fixed(-438));
    assert_eq!(Fixed(3).div_trunc(Fixed(7)), Fixed(438));

    // 亚单位乘积截断为 0（「小速度吞零」的来源；负向同规）
    assert_eq!(Fixed(1).mul_trunc(Fixed(1)), Fixed(0));
    assert_eq!(Fixed(-1).mul_trunc(Fixed(1)), Fixed(0));

    // mul_pct_trunc 同规：750‰ 作用于 3 → 2、-3 → -2，奇对称
    let mn = Fixed::from_int(-3).mul_pct_trunc(750).to_int();
    let mp = Fixed::from_int(3).mul_pct_trunc(750).to_int();
    assert_eq!(mn, -2, "mul_pct_trunc(-3, 750‰) 应为 -2");
    assert_eq!(mp, 2, "mul_pct_trunc(3, 750‰) 应为 2");
    assert_eq!(mn, -mp, "mul_pct_trunc 必须奇对称");

    assert!(!take_overflow_event(), "正常运算不应触发溢出事件");
}

#[test]
fn test_overflow_saturating_no_wraparound() {
    let _ = take_overflow_event();

    // 加法：i64::MAX + 1 == i64::MAX（饱和，不回绕）；debug 断言位（溢出事件）被触发
    let r = Fixed(i64::MAX).add_sat(Fixed(1));
    assert_eq!(r.0, i64::MAX, "上溢必须饱和到 i64::MAX，禁止 wrap");
    assert!(take_overflow_event(), "饱和必须置溢出事件（debug 断言位）");
    assert!(!take_overflow_event(), "take 必须读取并清除");

    // 减法下溢：i64::MIN - 1 == i64::MIN（下溢不翻成巨值）
    assert_eq!(Fixed(i64::MIN).sub_sat(Fixed(1)).0, i64::MIN);
    assert!(take_overflow_event());

    // 乘法：i128 中间值 → 向零截断 → 饱和回 i64
    assert_eq!(Fixed(i64::MAX).mul_trunc(Fixed(i64::MAX)).0, i64::MAX);
    assert!(take_overflow_event());

    // 除法：a * COORD_SCALE / b 超出 i64 范围 → 饱和
    assert_eq!(Fixed(i64::MAX).div_trunc(Fixed(1)).0, i64::MAX);
    assert!(take_overflow_event());

    // 千分比乘法超界 → 饱和
    assert_eq!(Fixed(i64::MAX).mul_pct_trunc(i64::MAX).0, i64::MAX);
    assert!(take_overflow_event());

    // 无溢出的运算不置位
    assert_eq!(Fixed(1).add_sat(Fixed(1)).0, 2);
    assert!(!take_overflow_event());
}

#[test]
fn test_div_by_zero_flags_not_panics() {
    let _ = take_overflow_event();
    // 除零不 panic：确定性返回 0 并置同一事件旗标（tick 边界断言可捕获）
    assert_eq!(Fixed(123).div_trunc(Fixed(0)), Fixed(0));
    assert!(take_overflow_event());
}
