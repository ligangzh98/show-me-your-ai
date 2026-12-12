//! `Fixed` 定点算术：向零截断（trunc，奇对称）+ 饱和溢出（记事件，不 panic）。
//!
//! # 语义契约（规则变更 = 协议破坏性变更）
//!
//! - [`Fixed`] 是**坐标定点数**：1 格 = [`COORD_SCALE`]（= 1024）个定点单位。
//!   [`Fixed::from_int`] 把语义整数换算为定点（× `COORD_SCALE`），
//!   [`Fixed::to_int`] 换回语义整数（÷ `COORD_SCALE`，向零截断），两者互逆。
//! - 定点乘 `mul_trunc(a, b) = a * b / COORD_SCALE`；
//!   定点除 `div_trunc(a, b) = a * COORD_SCALE / b`；
//!   乘除一律走 `i128` 中间值 → **向零截断**（`trunc(-x) = -trunc(x)`，奇对称）
//!   → 与 `i64::MIN/MAX` 比较，越界**饱和**。
//! - `mul_pct_trunc(milli) = self.0 * milli / 1000`（千分比），同规截断与饱和。
//! - **溢出一律饱和**（wrapping 废止），每次饱和置线程内溢出事件；
//!   [`take_overflow_event`] 读取并清除。运算点**不 panic**——「debug 断言」语义
//!   由后续任务在 tick 边界断言「事件必为空」承担，本模块只提供旗标。
//! - 除零不 panic：确定性返回 `Fixed(0)` 并置同一事件旗标（供 tick 边界捕获）。
//!
//! 本模块不含 f32/f64，运算结果只由输入与本文件规则决定（无墙钟、无线程共享状态）。

use std::cell::Cell;

use crate::types::{Fixed, COORD_SCALE};

thread_local! {
    /// 线程内定点溢出（饱和 / 除零）事件旗标。
    static OVERFLOW_EVENT: Cell<bool> = const { Cell::new(false) };
}

/// 读取并清除本线程的定点溢出事件：自上次读取以来发生过饱和或除零则返回 `true`。
pub fn take_overflow_event() -> bool {
    OVERFLOW_EVENT.with(|flag| flag.replace(false))
}

fn note_overflow() {
    OVERFLOW_EVENT.with(|flag| flag.set(true));
}

/// `i128` 结果按 `i64` 范围饱和回 `i64`；越界时置溢出事件。
fn sat(v: i128) -> i64 {
    if v > i64::MAX as i128 {
        note_overflow();
        i64::MAX
    } else if v < i64::MIN as i128 {
        note_overflow();
        i64::MIN
    } else {
        v as i64
    }
}

impl Fixed {
    /// 语义整数 → 定点（× `COORD_SCALE`；超界饱和并置事件）。
    pub fn from_int(v: i64) -> Fixed {
        Fixed(sat((v as i128) * (COORD_SCALE as i128)))
    }

    /// 定点 → 语义整数（÷ `COORD_SCALE`，向零截断；与 [`Fixed::from_int`] 互逆）。
    pub fn to_int(self) -> i64 {
        // |v| / COORD_SCALE <= |v|，恒在 i64 范围内，不可能饱和。
        (self.0 as i128 / COORD_SCALE as i128) as i64
    }

    /// 加法，溢出饱和。
    pub fn add_sat(self, o: Fixed) -> Fixed {
        Fixed(sat((self.0 as i128) + (o.0 as i128)))
    }

    /// 减法，溢出饱和。
    pub fn sub_sat(self, o: Fixed) -> Fixed {
        Fixed(sat((self.0 as i128) - (o.0 as i128)))
    }

    /// 定点乘：`a * b / COORD_SCALE`，`i128` 中间值，向零截断，溢出饱和。
    pub fn mul_trunc(self, o: Fixed) -> Fixed {
        Fixed(sat(
            ((self.0 as i128) * (o.0 as i128)) / (COORD_SCALE as i128)
        ))
    }

    /// 定点除：`a * COORD_SCALE / b`，`i128` 中间值，向零截断，溢出饱和。
    ///
    /// 除数为 0 时确定性返回 `Fixed(0)` 并置溢出事件（不 panic）。
    pub fn div_trunc(self, o: Fixed) -> Fixed {
        if o.0 == 0 {
            note_overflow();
            return Fixed(0);
        }
        Fixed(sat(
            ((self.0 as i128) * (COORD_SCALE as i128)) / (o.0 as i128)
        ))
    }

    /// 千分比乘法：`self.0 * milli / 1000`，`i128` 中间值，向零截断，溢出饱和。
    pub fn mul_pct_trunc(self, milli: i64) -> Fixed {
        Fixed(sat(((self.0 as i128) * (milli as i128)) / 1000))
    }
}
