//! 连接层：NDJSON 线格式成帧（行切分、逐行 parse、错误 → [`BotError`]）+
//! 真实 TCP 连接（手动冒烟）+ 内存直连（集成测试主路径）。
//!
//! # 语义契约
//!
//! - **NDJSON 成帧归属本层**（Task 1 审查移交）：每条消息一个 JSON 对象、
//!   一行、UTF-8。序列化结果含换行 = 线格式违规（[`BotError::Framing`]）；
//!   行不是合法 JSON 对象 / 严格整数通道拒绝（浮点、|v| > 2^53）→ 同样
//!   [`BotError::Framing`]。整数 JSON 契约随 [`protocol::serde_int`]。
//! - **[`connect`]（真实 TCP，仅手动冒烟）**：连接 → 发送本地握手 → 收远端
//!   握手 → [`protocol::verify_handshake`] 逐字段校验（不符拒连
//!   [`BotError::Handshake`]）。集成测试**不起真实 TCP**（规约硬规则），走
//!   [`connect_memory`]。
//! - **[`connect_memory`]（薄包装直调 [`engine::Engine`] API）**：挂载席位会话
//!   （[`engine::Engine::attach_session`]）并绑定该席位的 [`engine::ObsQueue`]
//!   句柄（宿主侧有界发送缓冲，见 [`engine::session`]）；[`Connection::recv_obs`]
//!   **出队**取帧（Task 18 fix：帧由宿主每 tick `build_observation` →
//!   [`engine::Engine::push_observation`] 推入，满则丢新帧、模拟永不阻塞；
//!   队列空 = 「暂无帧」），替换 M0 占位帧与「现场构造」；
//!   [`Connection::send`] 只入本地 FIFO，宿主侧 [`Connection::flush_to`] 逐条
//!   [`engine::Engine::submit`]（会话校验与 TCP 宿主侧同径）。

use std::collections::VecDeque;
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::Arc;

use engine::{Engine, ObsQueue, Session, SubmitError};
use protocol::{verify_handshake, Handshake, HandshakeError, Observation, PlayerCommand};

/// Bot 连接层错误：IO / 线格式违规 / 握手拒连 / 提交被拒 / 对端关闭。
#[derive(Debug)]
pub enum BotError {
    /// socket / 文件系统层错误。
    Io(std::io::Error),
    /// NDJSON 线格式违规：序列化含换行、行不是合法 JSON 对象、严格整数通道拒绝。
    Framing(String),
    /// 握手被拒（[`protocol::verify_handshake`] 逐字段校验不符）。
    Handshake(HandshakeError),
    /// 指令被引擎拒绝（[`Connection::flush_to`] 路径，见 [`engine::SubmitError`]）。
    Submit(SubmitError),
    /// 对端关闭连接（读到 EOF）。
    UnexpectedEnd,
    /// 本操作在当前连接模式不适用（如 TCP 连接没有宿主侧泵）。
    Unsupported(&'static str),
}

impl fmt::Display for BotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BotError::Io(e) => write!(f, "连接 I/O 错误: {e}"),
            BotError::Framing(what) => write!(f, "NDJSON 线格式违规: {what}"),
            BotError::Handshake(e) => write!(f, "{e}"),
            BotError::Submit(e) => write!(f, "指令被引擎拒绝: {e:?}"),
            BotError::UnexpectedEnd => write!(f, "对端关闭连接"),
            BotError::Unsupported(what) => write!(f, "当前连接模式不支持: {what}"),
        }
    }
}

impl std::error::Error for BotError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            BotError::Io(e) => Some(e),
            BotError::Handshake(e) => Some(e),
            _ => None,
        }
    }
}

/// Bot 连接（TCP 或内存直连）。
pub struct Connection {
    inner: Inner,
    /// 远端握手回执（TCP 连接有；内存直连无）。客户端据此取 `teams` 等配置。
    remote: Option<Handshake>,
}

enum Inner {
    /// 真实 TCP（手动冒烟用；集成测试走内存接口）。
    Tcp {
        reader: BufReader<TcpStream>,
        writer: TcpStream,
    },
    /// 内存直连（集成测试主路径）：不碰 socket，直调引擎 API。
    Memory(MemoryConn),
}

struct MemoryConn {
    /// 挂载到引擎的席位会话（`flush_to` 提交时携带，校验同 TCP 宿主侧）。
    session: Session,
    /// 该席位观察队列句柄（宿主侧有界发送缓冲）：宿主每 tick 推帧
    /// （[`engine::Engine::push_observation`]），[`Connection::recv_obs`] 出队。
    queue: Arc<ObsQueue>,
    /// bot 已 [`Connection::send`]、待宿主提交的指令（FIFO）。
    sent: VecDeque<PlayerCommand>,
}

/// 真实 TCP 连接（**仅手动冒烟**；集成测试不起真实 TCP）：
/// 连接 → 发送本地握手一行 → 收远端握手一行 → [`protocol::verify_handshake`]
/// 逐字段校验（不符拒连 [`BotError::Handshake`]）。NDJSON 成帧在本层。
pub fn connect(addr: &str, hs: &Handshake) -> Result<Connection, BotError> {
    let stream = TcpStream::connect(addr).map_err(BotError::Io)?;
    let mut writer = stream.try_clone().map_err(BotError::Io)?;
    let mut reader = BufReader::new(stream);

    writeln!(writer, "{}", encode_line(hs)?).map_err(BotError::Io)?;
    writer.flush().map_err(BotError::Io)?;

    let mut line = String::new();
    if reader.read_line(&mut line).map_err(BotError::Io)? == 0 {
        return Err(BotError::UnexpectedEnd);
    }
    let remote: Handshake = decode_line(&line)?;
    verify_handshake(hs, &remote).map_err(BotError::Handshake)?;
    Ok(Connection { inner: Inner::Tcp { reader, writer }, remote: Some(remote) })
}

/// 内存直连（**集成测试主路径**，薄包装直调 [`engine::Engine`] API）：
/// 为 `session` 席位挂载会话（[`engine::Engine::attach_session`]）并绑定该席位的
/// [`engine::ObsQueue`] 句柄（宿主侧有界发送缓冲）。[`Connection::recv_obs`]
/// **出队**取帧（宿主每 tick [`engine::Engine::push_observation`] 推入，
/// 满则丢新帧、模拟永不阻塞）；[`Connection::send`] 入本地 FIFO，宿主侧
/// [`Connection::flush_to`] 提交。
pub fn connect_memory(engine: &mut Engine, session: Session) -> Result<Connection, BotError> {
    let queue = session.obs_queue.clone();
    engine.attach_session(session.clone());
    Ok(Connection {
        inner: Inner::Memory(MemoryConn { session, queue, sent: VecDeque::new() }),
        remote: None,
    })
}

impl Connection {
    /// 远端握手回执（TCP = `Some`；内存直连 = `None`）。
    pub fn remote_handshake(&self) -> Option<&Handshake> {
        self.remote.as_ref()
    }

    /// 收一帧观察（**无参**：内存连接已绑席位 [`engine::ObsQueue`]、TCP 连接读
    /// socket——两个模式同方法名、编译期无误用面）。
    ///
    /// - TCP：阻塞读一行 NDJSON 并解析（`Ok(Some(_))`；对端关闭
    ///   [`BotError::UnexpectedEnd`]）。帧由远端宿主经 [`engine::Engine::observation`]
    ///   构建、按 tick 下发。
    /// - 内存：从席位队列**出队**（宿主每 tick [`engine::Engine::push_observation`]
    ///   推入；FIFO）。队列空 = **「暂无帧」** `Ok(None)`（背压丢帧或宿主未推，
    ///   非错误——调用方按 tick 重试）。
    pub fn recv_obs(&mut self) -> Result<Option<Observation>, BotError> {
        match &mut self.inner {
            Inner::Tcp { reader, .. } => {
                let mut line = String::new();
                if reader.read_line(&mut line).map_err(BotError::Io)? == 0 {
                    return Err(BotError::UnexpectedEnd);
                }
                Ok(Some(decode_line(&line)?))
            }
            Inner::Memory(m) => Ok(m.queue.pop()),
        }
    }

    /// 发一条指令。TCP：单行 NDJSON 序列化写出（`flush`）；内存：入本地 FIFO
    /// （宿主侧 [`Connection::flush_to`] 提交进引擎）。
    pub fn send(&mut self, cmd: PlayerCommand) -> Result<(), BotError> {
        match &mut self.inner {
            Inner::Tcp { writer, .. } => {
                writeln!(writer, "{}", encode_line(&cmd)?).map_err(BotError::Io)?;
                writer.flush().map_err(BotError::Io)?;
                Ok(())
            }
            Inner::Memory(m) => {
                m.sent.push_back(cmd);
                Ok(())
            }
        }
    }

    /// 宿主侧（**仅内存模式**）：把 bot 已 [`Self::send`] 的指令按 FIFO 逐条
    /// [`engine::Engine::submit`] 进引擎（携带挂载会话，校验同 TCP 宿主侧）。
    /// 提交被拒立即上抛（[`BotError::Submit`]）：丢弃类（TooLate/OverCap/
    /// DuplicateSeq）引擎已记空操作进权威日志；TCP 连接的提交走宿主 socket
    /// 侧，本方法 [`BotError::Unsupported`]。
    pub fn flush_to(&mut self, engine: &mut Engine) -> Result<(), BotError> {
        match &mut self.inner {
            Inner::Tcp { .. } => {
                Err(BotError::Unsupported("flush_to 仅内存模式（TCP 提交走宿主 socket 侧）"))
            }
            Inner::Memory(m) => {
                while let Some(cmd) = m.sent.pop_front() {
                    engine.submit(&m.session, cmd).map_err(BotError::Submit)?;
                }
                Ok(())
            }
        }
    }
}

/// 编码一条 NDJSON 消息：单行 JSON 对象；序列化结果含换行 = 线格式违规。
fn encode_line<T: serde::Serialize>(msg: &T) -> Result<String, BotError> {
    let s = serde_json::to_string(msg).map_err(|e| BotError::Framing(e.to_string()))?;
    if s.contains('\n') || s.contains('\r') {
        return Err(BotError::Framing("消息序列化后含换行，违反 NDJSON 单行契约".to_string()));
    }
    Ok(s)
}

/// 解码一行 NDJSON 消息：去行尾换行 → 严格解析（严格整数通道随协议类型）。
fn decode_line<T: serde::de::DeserializeOwned>(line: &str) -> Result<T, BotError> {
    let s = line.trim_end_matches(['\n', '\r']);
    serde_json::from_str(s).map_err(|e| BotError::Framing(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{CommandKind, GridPos, Role};

    fn hs() -> Handshake {
        Handshake {
            engine_version: "0.1.0".to_string(),
            ruleset_hash: "r".to_string(),
            map_hash: "m".to_string(),
            coord_scale: 1024,
            hp_scale: 256,
            money_scale: 1,
            tick_hz: 20,
            teams: vec![],
            slot: 0,
            role: Role::Player,
        }
    }

    fn cmd() -> PlayerCommand {
        PlayerCommand {
            player: 1,
            seq: 2,
            tick: 3,
            kind: CommandKind::Move { units: vec![7], to: GridPos { x: 4, y: -5 } },
        }
    }

    /// NDJSON 往返：encode → decode 逐字段一致（消息 = 单行 JSON 对象）。
    #[test]
    fn test_framing_roundtrip() {
        let line = encode_line(&cmd()).expect("编码不应失败");
        assert!(!line.contains('\n'), "单行契约");
        let back: PlayerCommand = decode_line(&line).expect("解码不应失败");
        assert_eq!(back, cmd());

        let line = encode_line(&hs()).expect("编码不应失败");
        let back: Handshake = decode_line(&line).expect("解码不应失败");
        assert_eq!(back, hs());
    }

    /// 内存直连没有真实握手回执；TCP 才有（客户端据此取 `teams`）。
    #[test]
    fn test_memory_connection_has_no_remote_handshake() {
        let mut e = engine::Engine::new(
            engine::EngineConfig::default(),
            1,
            engine::m0_map(),
            engine::m0_rules(),
        )
        .expect("M0 引擎");
        let c = connect_memory(&mut e, engine::Session::bot_player(0)).expect("内存连接");
        assert!(c.remote_handshake().is_none());
    }

    /// 行尾 `\n` / `\r\n` 均可剥离（socket 行读取语义）。
    #[test]
    fn test_framing_trailing_newline_stripped() {
        let line = encode_line(&cmd()).expect("编码不应失败");
        for suffix in ["\n", "\r\n"] {
            let back: PlayerCommand = decode_line(&format!("{line}{suffix}")).expect("解码不应失败");
            assert_eq!(back, cmd());
        }
    }

    /// 线格式违规一律 [`BotError::Framing`]：非 JSON、JSON 非对象、
    /// 严格整数通道拒绝浮点（含 `2.0`）、缺字段。
    #[test]
    fn test_framing_violations_rejected() {
        for bad in [
            "not json",
            "[1,2,3]",
            r#"{"player":1,"seq":2.0,"tick":3,"kind":"Stop"}"#,
            r#"{"seq":2,"tick":3,"kind":"Stop"}"#,
        ] {
            let r: Result<PlayerCommand, _> = decode_line(bad);
            assert!(matches!(r, Err(BotError::Framing(_))), "应拒绝: {bad}");
        }
    }

    /// 整数 JSON 契约：`|v| > 2^53` 严格拒绝（跨语言双精度安全；2^53 本身允许）。
    #[test]
    fn test_framing_bigint_rejected() {
        let bad = r#"{"player":1,"seq":9007199254740993,"tick":3,"kind":"Stop"}"#;
        let r: Result<PlayerCommand, _> = decode_line(bad);
        assert!(matches!(r, Err(BotError::Framing(_))), "超 2^53 整数必须拒绝");
    }
}
