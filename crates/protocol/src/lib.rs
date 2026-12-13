//! `protocol` —— 权威引擎与进程外 Bot 之间的消息契约。
//!
//! # 线格式
//! NDJSON：每行一个 JSON 对象、UTF-8 编码。单条消息序列化后不含换行。
//!
//! # 整数 JSON 契约
//! 世界量一律整数，禁止浮点 JSON number（含数学上为整数的 `1.0`）；
//! 整数满足 `|v| <= 2^53`（Python/JS 双精度安全），超界报错。
//! 实现见 [`serde_int::strict_int`]。

pub mod fixed;
pub mod serde_int;
pub mod session;
pub mod types;

pub use fixed::*;
pub use session::{verify_handshake, HandshakeError};
pub use types::*;
