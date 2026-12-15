//! `bot_sdk` —— 进程外 Bot 连接层（NDJSON 线格式 + 内存直连）与最小 echo Bot。
//!
//! - [`connect`]：真实 TCP（**仅手动冒烟**；集成测试不起真实 TCP），
//!   握手逐字段校验（[`protocol::verify_handshake`]）。
//! - [`connect_memory`]：内存直连（**集成测试主路径**），薄包装直调
//!   [`engine::Engine`] API。
//! - [`EchoBot`]：echo 示例 Bot（收观察 → 无害 `Stop`），不实现 AI。
//!
//! 线格式与成帧归属见 [`connection`] 模块文档。

pub mod connection;
pub mod echo;

pub use connection::{connect, connect_memory, BotError, ConnReader, ConnWriter, Connection};
pub use echo::EchoBot;
