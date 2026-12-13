//! 确定性 RNG：xorshift64*（纯整数、无全局状态、跨运行可复现）。
//!
//! # 语义契约（规则变更 = 回放确定性破坏性变更）
//!
//! - 状态为单个 `u64`（[`RngState`]）。每步先做 xorshift64* 状态搅动
//!   （`x ^= x >> 12; x ^= x << 25; x ^= x >> 27`），再乘奇常数 [`MULTIPLIER`] 输出。
//! - xorshift 的状态 0 是不动点（推进后仍为 0）：[`RngState::next`] 在状态为 0 时
//!   **确定性播种**为 [`ZERO_FIXUP_SEED`]，保证任何初值都能前进且跨运行同序列。
//! - 无墙钟、无线程共享状态：同初值 + 同调用次数 ⇒ 同输出。

/// 状态 0 的确定性替补种子（黄金比常数）。选定后勿改：改了 = 换随机序列。
pub const ZERO_FIXUP_SEED: u64 = 0x9E37_79B9_7F4A_7C15;

/// xorshift64* 输出乘数（文献标准常数）。选定后勿改。
const MULTIPLIER: u64 = 0x2545_F491_4F6C_DD1D;

/// xorshift64* 状态。权威状态字段，进状态哈希。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RngState(pub u64);

impl RngState {
    /// 推进一步并返回输出。状态为 0 时先确定性播种（0 是 xorshift 不动点）。
    ///
    /// 名字 `next` 为接口契约（勿改成 `Iterator`）：这里只是「推进一步」，
    /// 不实现迭代器语义，故豁免 clippy 的同名混淆检查。
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u64 {
        if self.0 == 0 {
            self.0 = ZERO_FIXUP_SEED;
        }
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(MULTIPLIER)
    }
}
