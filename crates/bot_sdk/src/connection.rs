//! 连接层：NDJSON 线格式成帧（行切分、逐行 parse、错误 → [`BotError`]）+
//! 真实 TCP 连接（手动冒烟）+ 内存直连（集成测试主路径）。
//!
//! # 语义契约
//!
//! - **NDJSON 成帧归属本层**（Task 1 审查移交）：每条消息一个 JSON 对象、
//!   一行、UTF-8。序列化结果含换行 = 线格式违规（[`BotError::Framing`]）；
//!   行不是合法 JSON 对象 / 严格整数通道拒绝（浮点、|v| > 2^53）→ 同样
//!   [`BotError::Framing`]。整数 JSON 契约随 [`protocol::serde_int`]。
//! - **[`connect`]（真实 TCP，仅手动冒烟）**：连接（3s 超时）→ 发送本地握手
//!   → 收远端握手（3s 超时）→ [`protocol::verify_handshake`] 逐字段校验（不符
//!   拒连 [`BotError::Handshake`]）；开启 TCP_NODELAY，握手后清除读超时。
//!   [`Connection::send`] / [`Connection::send_batch`] 整行一次 `write_all`。
//!   集成测试**不起真实 TCP**（规约硬规则），走 [`connect_memory`]。
//! - **[`connect_memory`]（薄包装直调 [`engine::Engine`] API）**：挂载席位会话
//!   （[`engine::Engine::attach_session`]）并绑定该席位的 [`engine::ObsQueue`]
//!   句柄（宿主侧有界发送缓冲，见 [`engine::session`]）；[`Connection::recv_obs`]
//!   **出队**取帧（Task 18 fix：帧由宿主每 tick `build_observation` →
//!   [`engine::Engine::push_observation`] 推入，满则淘汰最旧帧、模拟永不阻塞；
//!   队列空 = 「暂无帧」），替换 M0 占位帧与「现场构造」；
//!   [`Connection::send`] 只入本地 FIFO，宿主侧 [`Connection::flush_to`] 逐条
//!   [`engine::Engine::submit`]（会话校验与 TCP 宿主侧同径）。

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use engine::{Engine, ObsQueue, Session, SubmitError};
use protocol::{
    verify_handshake, Handshake, HandshakeError, Observation, OreCellView, PlayerCommand,
};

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
    /// PF5：最近一次全量矿量缓存（`ore` 为空帧沿用，Bot 行为与降频前一致）。
    ore_cache: Vec<OreCellView>,
}

/// PF5：`ore` 每 20 tick 才全量下发一次；空列表帧沿用上次缓存。
/// 全量帧判定：`ore_tick == tick`（即使矿已采光、列表为空也要清空缓存）；
/// 兼容旧宿主（每帧非空 ore、ore_tick 缺省 0）用 `!ore.is_empty()`。
fn apply_ore_cache(cache: &mut Vec<OreCellView>, obs: &mut Observation) {
    let full = obs.ore_tick == obs.tick || !obs.ore.is_empty();
    if full {
        *cache = obs.ore.clone();
    } else if !cache.is_empty() {
        obs.ore = cache.clone();
    }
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

/// 默认连接/握手超时（3 秒）。
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// 真实 TCP 连接（**仅手动冒烟**；集成测试不起真实 TCP）：
/// 连接（3s 超时）→ 发送本地握手一行 → 收远端握手一行（3s 超时）→
/// [`protocol::verify_handshake`] 逐字段校验（不符拒连 [`BotError::Handshake`]）。
/// 开启 TCP_NODELAY；握手成功后清除读超时（指令阶段合法沉默不超时断连）。
/// NDJSON 成帧在本层。
pub fn connect(addr: &str, hs: &Handshake) -> Result<Connection, BotError> {
    connect_with_timeout(addr, hs, DEFAULT_CONNECT_TIMEOUT)
}

/// 带超时的真实 TCP 连接（超时可注入以便单测）。
pub fn connect_with_timeout(
    addr: &str,
    hs: &Handshake,
    timeout: Duration,
) -> Result<Connection, BotError> {
    let sock_addr = addr
        .to_socket_addrs()
        .map_err(BotError::Io)?
        .next()
        .ok_or_else(|| {
            BotError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("无法解析地址: {addr}"),
            ))
        })?;
    let stream = TcpStream::connect_timeout(&sock_addr, timeout).map_err(BotError::Io)?;
    stream.set_nodelay(true).map_err(BotError::Io)?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(BotError::Io)?;
    let mut writer = stream.try_clone().map_err(BotError::Io)?;
    let mut reader = BufReader::new(stream);

    let buf = encode_line_bytes(hs)?;
    writer.write_all(&buf).map_err(BotError::Io)?;
    writer.flush().map_err(BotError::Io)?;

    let mut line = String::new();
    let n = reader.read_line(&mut line).map_err(|e| {
        if matches!(
            e.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ) {
            BotError::Io(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("握手读超时（{}ms）", timeout.as_millis()),
            ))
        } else {
            BotError::Io(e)
        }
    })?;
    if n == 0 {
        return Err(BotError::UnexpectedEnd);
    }
    let remote: Handshake = decode_line(&line)?;
    verify_handshake(hs, &remote).map_err(BotError::Handshake)?;
    reader
        .get_ref()
        .set_read_timeout(None)
        .map_err(BotError::Io)?;
    Ok(Connection {
        inner: Inner::Tcp { reader, writer },
        remote: Some(remote),
        ore_cache: Vec::new(),
    })
}

/// 内存直连（**集成测试主路径**，薄包装直调 [`engine::Engine`] API）：
/// 为 `session` 席位挂载会话（[`engine::Engine::attach_session`]）并绑定该席位的
/// [`engine::ObsQueue`] 句柄（宿主侧有界发送缓冲）。[`Connection::recv_obs`]
/// **出队**取帧（宿主每 tick [`engine::Engine::push_observation`] 推入，
/// 满则淘汰最旧帧、模拟永不阻塞）；[`Connection::send`] 入本地 FIFO，宿主侧
/// [`Connection::flush_to`] 提交。
pub fn connect_memory(engine: &mut Engine, session: Session) -> Result<Connection, BotError> {
    let queue = session.obs_queue.clone();
    engine.attach_session(session.clone());
    Ok(Connection {
        inner: Inner::Memory(MemoryConn {
            session,
            queue,
            sent: VecDeque::new(),
        }),
        remote: None,
        ore_cache: Vec::new(),
    })
}

/// TCP 读半部（[`Connection::try_split`] 产物）：只负责 `recv_obs`。
#[derive(Debug)]
pub struct ConnReader {
    reader: BufReader<TcpStream>,
}

impl ConnReader {
    /// 阻塞读一行 NDJSON 观察帧；对端关闭返回 [`BotError::UnexpectedEnd`]。
    pub fn recv_obs(&mut self) -> Result<Option<Observation>, BotError> {
        recv_tcp(&mut self.reader)
    }
}

/// TCP 写半部（[`Connection::try_split`] 产物）：只负责 `send` / `send_batch`。
/// 与读线程分离后，指令发送不再等待下一帧观察（审查 B25 / Task C3）。
#[derive(Debug)]
pub struct ConnWriter {
    writer: TcpStream,
}

impl ConnWriter {
    /// 发一条指令（整行一次 `write_all`）。
    pub fn send(&mut self, cmd: PlayerCommand) -> Result<(), BotError> {
        send_tcp(&mut self.writer, cmd)
    }

    /// 批量发指令（多条拼进同一个缓冲后一次 `write_all`）。
    pub fn send_batch(&mut self, cmds: &[PlayerCommand]) -> Result<(), BotError> {
        send_batch_tcp(&mut self.writer, cmds)
    }
}

fn recv_tcp(reader: &mut BufReader<TcpStream>) -> Result<Option<Observation>, BotError> {
    let mut line = String::new();
    if reader.read_line(&mut line).map_err(BotError::Io)? == 0 {
        return Err(BotError::UnexpectedEnd);
    }
    Ok(Some(decode_line(&line)?))
}

fn send_tcp(writer: &mut TcpStream, cmd: PlayerCommand) -> Result<(), BotError> {
    let buf = encode_line_bytes(&cmd)?;
    writer.write_all(&buf).map_err(BotError::Io)?;
    Ok(())
}

fn send_batch_tcp(writer: &mut TcpStream, cmds: &[PlayerCommand]) -> Result<(), BotError> {
    if cmds.is_empty() {
        return Ok(());
    }
    let mut buf = Vec::new();
    for cmd in cmds {
        let line = encode_line(cmd)?;
        buf.extend_from_slice(line.as_bytes());
        buf.push(b'\n');
    }
    writer.write_all(&buf).map_err(BotError::Io)?;
    Ok(())
}

impl Connection {
    /// 远端握手回执（TCP = `Some`；内存直连 = `None`）。
    pub fn remote_handshake(&self) -> Option<&Handshake> {
        self.remote.as_ref()
    }

    /// 是否为可拆分的 TCP 连接（内存直连不支持拆分）。
    pub fn can_split(&self) -> bool {
        matches!(self.inner, Inner::Tcp { .. })
    }

    /// 把 TCP 连接拆成读写两半（`TcpStream::try_clone`）；内存连接返回
    /// `ErrorKind::Unsupported` 且不破坏原连接（客户端仍走单线程旧路径）。
    pub fn try_split(&mut self) -> io::Result<(ConnReader, ConnWriter)> {
        match &mut self.inner {
            Inner::Tcp { reader, writer } => {
                let w = writer.try_clone()?;
                let dummy = writer.try_clone()?;
                let old_reader = std::mem::replace(reader, BufReader::new(dummy));
                Ok((ConnReader { reader: old_reader }, ConnWriter { writer: w }))
            }
            Inner::Memory(_) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "内存直连不支持拆分读写线程",
            )),
        }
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
        let obs = match &mut self.inner {
            Inner::Tcp { reader, .. } => recv_tcp(reader)?,
            Inner::Memory(m) => m.queue.pop(),
        };
        Ok(obs.map(|mut o| {
            apply_ore_cache(&mut self.ore_cache, &mut o);
            o
        }))
    }

    /// 发一条指令。TCP：整行（JSON + `\n`）拼好后**一次 `write_all`**；内存：入
    /// 本地 FIFO（宿主侧 [`Connection::flush_to`] 提交进引擎）。
    pub fn send(&mut self, cmd: PlayerCommand) -> Result<(), BotError> {
        match &mut self.inner {
            Inner::Tcp { writer, .. } => send_tcp(writer, cmd),
            Inner::Memory(m) => {
                m.sent.push_back(cmd);
                Ok(())
            }
        }
    }

    /// 批量发指令：多条拼进同一个缓冲后**一次 `write_all`** 写出（一帧多条指令
    /// 时使用，避免多条系统调用/分包）。内存模式逐条入本地 FIFO。
    pub fn send_batch(&mut self, cmds: &[PlayerCommand]) -> Result<(), BotError> {
        match &mut self.inner {
            Inner::Tcp { writer, .. } => send_batch_tcp(writer, cmds),
            Inner::Memory(m) => {
                for cmd in cmds {
                    m.sent.push_back(cmd.clone());
                }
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
            Inner::Tcp { .. } => Err(BotError::Unsupported(
                "flush_to 仅内存模式（TCP 提交走宿主 socket 侧）",
            )),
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
        return Err(BotError::Framing(
            "消息序列化后含换行，违反 NDJSON 单行契约".to_string(),
        ));
    }
    Ok(s)
}

/// 编码整行字节（JSON + `\n`），供一次 `write_all` 写出。
fn encode_line_bytes<T: serde::Serialize>(msg: &T) -> Result<Vec<u8>, BotError> {
    let s = encode_line(msg)?;
    let mut buf = Vec::with_capacity(s.len() + 1);
    buf.extend_from_slice(s.as_bytes());
    buf.push(b'\n');
    Ok(buf)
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
            kind: CommandKind::Move {
                units: vec![7],
                to: GridPos { x: 4, y: -5 },
            },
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
            let back: PlayerCommand =
                decode_line(&format!("{line}{suffix}")).expect("解码不应失败");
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
        assert!(
            matches!(r, Err(BotError::Framing(_))),
            "超 2^53 整数必须拒绝"
        );
    }

    fn cmd_with_seq(seq: u64) -> PlayerCommand {
        PlayerCommand {
            player: 1,
            seq,
            tick: 3,
            kind: CommandKind::Stop { units: vec![] },
        }
    }

    /// 测试用宿主：accept → 读客户端握手一行 → 回同内容握手 → 再读 `lines` 行。
    fn spawn_handshake_server(
        lines: usize,
    ) -> (std::net::SocketAddr, std::thread::JoinHandle<Vec<String>>) {
        use std::net::TcpListener;
        use std::time::Duration;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("read timeout");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).expect("read handshake");
            let client_hs: Handshake =
                serde_json::from_str(line.trim_end()).expect("parse client handshake");
            let reply = serde_json::to_string(&client_hs).expect("serialize handshake");
            writeln!(writer, "{reply}").expect("write handshake");
            writer.flush().expect("flush handshake");
            let mut got = Vec::new();
            for _ in 0..lines {
                let mut l = String::new();
                if reader.read_line(&mut l).expect("read line") == 0 {
                    break;
                }
                got.push(l.trim_end_matches(['\n', '\r']).to_string());
            }
            got
        });
        (addr, handle)
    }

    /// H9：对端静默不回握手时，connect_with_timeout 在超时后返回 TimedOut。
    #[test]
    fn test_connect_times_out_on_silent_server() {
        use std::net::TcpListener;
        use std::time::{Duration, Instant};
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let _ = stop_rx.recv_timeout(Duration::from_millis(800));
            drop(stream);
        });
        let start = Instant::now();
        let res = connect_with_timeout(&addr.to_string(), &hs(), Duration::from_millis(200));
        let elapsed = start.elapsed();
        let _ = stop_tx.send(());
        let _ = server.join();
        assert!(res.is_err(), "静默对端必须超时返回错误");
        assert!(
            elapsed <= Duration::from_millis(500),
            "握手超时应及时返回：{elapsed:?}"
        );
        match res {
            Err(BotError::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::TimedOut),
            Err(other) => panic!("期望 Io(TimedOut)，实际: {other:?}"),
            Ok(_) => panic!("静默对端不应握手成功"),
        }
    }

    /// H9：正常握手后清除读超时（指令阶段合法沉默不得超时断连）。
    #[test]
    fn test_connect_clears_read_timeout_after_handshake() {
        let (addr, server) = spawn_handshake_server(0);
        let conn =
            connect_with_timeout(&addr.to_string(), &hs(), std::time::Duration::from_secs(2))
                .expect("握手应成功");
        let Inner::Tcp { reader, .. } = &conn.inner else {
            panic!("应为 TCP 连接")
        };
        assert_eq!(reader.get_ref().read_timeout().expect("read_timeout"), None);
        drop(conn);
        let _ = server.join();
    }

    /// H9：连接开启 TCP_NODELAY（低延迟，避免 Nagle + 延迟 ACK）。
    #[test]
    fn test_connect_sets_nodelay() {
        let (addr, server) = spawn_handshake_server(0);
        let conn =
            connect_with_timeout(&addr.to_string(), &hs(), std::time::Duration::from_secs(2))
                .expect("握手应成功");
        let Inner::Tcp { writer, reader } = &conn.inner else {
            panic!("应为 TCP 连接")
        };
        assert!(
            writer.nodelay().expect("nodelay"),
            "writer 应开启 TCP_NODELAY"
        );
        assert!(
            reader.get_ref().nodelay().expect("nodelay"),
            "reader 应开启 TCP_NODELAY"
        );
        drop(conn);
        let _ = server.join();
    }

    /// H9：send 单行整行写出；send_batch 一次写出多条，对端依次读到 3 行。
    #[test]
    fn test_send_writes_single_line() {
        let (addr, server) = spawn_handshake_server(4);
        let mut conn =
            connect_with_timeout(&addr.to_string(), &hs(), std::time::Duration::from_secs(2))
                .expect("握手应成功");
        conn.send(cmd_with_seq(1)).expect("send");
        conn.send_batch(&[cmd_with_seq(2), cmd_with_seq(3), cmd_with_seq(4)])
            .expect("send_batch");
        let lines = server.join().expect("server thread");
        assert_eq!(lines.len(), 4, "对端应读到 1 + 3 行");
        for (i, line) in lines.iter().enumerate() {
            let back: PlayerCommand = decode_line(line).expect("完整 JSON 行");
            assert_eq!(back, cmd_with_seq(i as u64 + 1));
        }
    }

    /// C3：读线程阻塞在 recv_obs 时，写端 send 仍能立即到达对端（不等待观察帧）。
    #[test]
    fn test_try_split_writer_not_blocked_by_reader() {
        use std::io::Read;
        use std::net::TcpListener;
        use std::time::{Duration, Instant};
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(Duration::from_millis(500)))
                .expect("read timeout");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read handshake");
            let client_hs: Handshake =
                serde_json::from_str(line.trim_end()).expect("parse client handshake");
            let reply = serde_json::to_string(&client_hs).expect("serialize handshake");
            stream.write_all(reply.as_bytes()).expect("write handshake");
            stream.write_all(b"\n").expect("newline");
            stream.flush().expect("flush handshake");
            // 握手后**不发任何观察帧**，只等客户端指令。
            let mut got = String::new();
            let _ = reader.read_line(&mut got);
            let _ = tx.send(got);
            let mut sink = [0u8; 1];
            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
            let _ = stream.read(&mut sink);
        });
        let mut conn =
            connect_with_timeout(&addr.to_string(), &hs(), Duration::from_secs(2))
                .expect("握手应成功");
        let (mut reader, mut writer) = conn.try_split().expect("TCP 应可拆分");
        // 读线程永久阻塞在 recv_obs（服务器不推观察）。
        let reader_thread = std::thread::spawn(move || {
            let _ = reader.recv_obs();
        });
        std::thread::sleep(Duration::from_millis(30));
        let start = Instant::now();
        writer.send(cmd_with_seq(7)).expect("写端应立即发出");
        let got = rx
            .recv_timeout(Duration::from_millis(200))
            .expect("200ms 内对端应读到指令行");
        assert!(
            start.elapsed() < Duration::from_millis(200),
            "写端不能被阻塞的读端拖住：{:?}",
            start.elapsed()
        );
        let back: PlayerCommand = decode_line(&got).expect("完整 JSON 行");
        assert_eq!(back, cmd_with_seq(7));
        drop(writer);
        drop(conn);
        let _ = server.join();
        drop(reader_thread);
    }

    /// C3：内存直连不支持拆分，返回 Unsupported 且不破坏连接。
    #[test]
    fn test_try_split_memory_connection_unsupported() {
        let mut e = engine::Engine::new(
            engine::EngineConfig::default(),
            1,
            engine::m0_map(),
            engine::m0_rules(),
        )
        .expect("M0 引擎");
        let mut c = connect_memory(&mut e, engine::Session::bot_player(0)).expect("内存连接");
        let err = c.try_split().expect_err("内存连接应拒绝拆分");
        assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
        // 原连接仍可用。
        c.send(cmd_with_seq(1)).expect("内存连接仍可 send");
    }

    /// C3：对端关闭后写端 send 返回 Err（调用方据此置断线标志）。
    #[test]
    fn test_writer_error_sets_disconnected() {
        use std::net::TcpListener;
        use std::time::Duration;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let client_hs: Handshake =
                serde_json::from_str(line.trim_end()).expect("parse client handshake");
            let reply = serde_json::to_string(&client_hs).expect("serialize handshake");
            let mut writer = stream;
            let _ = writer.write_all(format!("{reply}\n").as_bytes());
            let _ = writer.flush();
            // 立即关闭（客户端写第一/第二条时应收到 RST/EPIPE）。
        });
        let mut conn =
            connect_with_timeout(&addr.to_string(), &hs(), Duration::from_secs(2))
                .expect("握手应成功");
        let (_reader, mut writer) = conn.try_split().expect("TCP 应可拆分");
        let _ = server.join();
        std::thread::sleep(Duration::from_millis(30));
        let mut failed = false;
        for seq in 1..=5u64 {
            if writer.send(cmd_with_seq(seq)).is_err() {
                failed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(failed, "对端关闭后写端应返回 Err");
    }

    /// PF5：bot_sdk 连接缓存——全量帧更新缓存，空 ore 帧沿用上次缓存。
    #[test]
    fn test_recv_obs_keeps_last_ore_on_empty_frame() {
        use protocol::EconomySummary;
        let obs = |tick: u64, ore: Vec<OreCellView>, ore_tick: u64| Observation {
            tick,
            you: 0,
            entities: vec![],
            economy: EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
            production: vec![],
            pending_placement: vec![],
            ore,
            ore_tick,
            spectator_economy: None,
            end_state: None,
            delta: None,
            allies: vec![],
            alive_players: vec![],
            eliminated: vec![],
        };
        let mut e = engine::Engine::new(
            engine::EngineConfig::default(),
            1,
            engine::m0_map(),
            engine::m0_rules(),
        )
        .expect("M0 引擎");
        let s = engine::Session::bot_player(0);
        let mut c = connect_memory(&mut e, s.clone()).expect("内存连接");
        e.push_observation(&s.obs_queue, obs(20, vec![OreCellView { x: 3, y: 4, amount: 500 }], 20));
        let full = c.recv_obs().expect("收帧").expect("有帧");
        assert_eq!(full.ore.len(), 1);
        e.push_observation(&s.obs_queue, obs(21, vec![], 20));
        let empty = c.recv_obs().expect("收帧").expect("有帧");
        assert_eq!(empty.ore, vec![OreCellView { x: 3, y: 4, amount: 500 }], "空帧沿用缓存");
        assert_eq!(empty.ore_tick, 20, "ore_tick 保持最近全量 tick");
        e.push_observation(&s.obs_queue, obs(40, vec![OreCellView { x: 5, y: 6, amount: 9 }], 40));
        let next = c.recv_obs().expect("收帧").expect("有帧");
        assert_eq!(next.ore[0].x, 5, "新的全量帧覆盖缓存");
        e.push_observation(&s.obs_queue, obs(41, vec![], 40));
        let empty2 = c.recv_obs().expect("收帧").expect("有帧");
        assert_eq!(empty2.ore[0].amount, 9, "继续沿用最新缓存");
        // 全量帧矿已采光（ore_tick == tick 且 ore 空）→ 清空缓存。
        e.push_observation(&s.obs_queue, obs(60, vec![], 60));
        let drained = c.recv_obs().expect("收帧").expect("有帧");
        assert!(drained.ore.is_empty(), "全量空帧必须清空旧矿缓存");
    }
}
