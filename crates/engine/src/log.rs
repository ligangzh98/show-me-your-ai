//! 指令日志与回放：追加写入、头部元数据、逐 tick 校验码、完整性拒绝。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **文件格式（行式 JSON）**：头部一行 meta JSON → 每 tick 一行
//!   `{"t":..,"cmds":[..],"no_ops":[..],"crc":..}`。头部元数据**先落盘**（[`CommandLog::create`]），
//!   再逐 tick [`CommandLog::append_tick`] 追加 + `flush`——崩溃/断电最多留残行。
//! - **头部 7 字段缺一即拒**（[`LogError::MissingField`]）：`seed` /
//!   `engine_version` / `ruleset_hash` / `map_hash` / `tick_hz` / `coord_scale` /
//!   `unit_table_version`（数值换算表版本）。[`CommandLog::open`] 逐字段与期望
//!   比对：缺失 → `MissingField`，不符（含类型不符）→ [`LogError::VersionMismatch`]。
//!   **不「尽力兼容」**：版本/哈希/换算/seed 不匹配一律拒绝加载，绝不带病回放。
//! - **每 tick 最小完整性标记**：`crc` = 该行内容（不含 `crc` 字段本身）的
//!   blake3 前 8 字节（大端 u64）。内容按规范序序列化（写读两侧同一 serde 口径）。
//! - **截断/不完整 → 拒绝加载**（[`LogError::Truncated`]），不得跑半截模拟出
//!   虚假复现：最后一行无换行（写入未完成）、行内容损坏、行序不连续（tick 必须
//!   为 0,1,2,…——「行数与内容不符」）都按截断拒绝。crc 不符 →
//!   [`LogError::ChecksumMismatch`]。全部在 `open` **全量校验，先拒绝后回放**。
//! - **回放只重放日志**（[`replay`]）：`seed + 指令日志 → 逐 tick 状态一致`。
//!   seed 取自日志头；逐 tick「submit → step → 比对生效账本 → 全状态哈希」。
//!   **跨 Hz 回放拒绝**（[`LogError::VersionMismatch`]）——静默错位 = 假绿。
//! - **日志按生效 tick 记录完整账本**：[`CommandLog::append_tick`] 落盘的是
//!   [`crate::engine::TickRecord`] 整条最终账本——生效指令（`applied`，`player_id`
//!   → `seq` 规范序、含 cap 裁决后的最终生效集）**落盘原样** + **显式空操作**
//!   （`no_ops`，含 `player/seq/reason`，设计：「注入世界的结果必须记入指令日志
//!   （含显式空操作与离场事件）」）。**no_ops 必须落盘**：日志是对局的完整权威
//!   记录，不只是回放输入。**回放只消费 `cmds`**（[`replay`]）——空操作不影响
//!   世界、不参与世界复现；`open` 结构校验（截断/crc/版本）对整行生效。
//! - **已知边界（写死，勿当 bug）**：① 校验码是行内独立码、非链式（规约如此），
//!   行边界整行砍掉尾部与「更短的合法日志」不可区分——崩溃/断电截断必留残行，
//!   残行即拒；② `EngineConfig` 除 `tick_hz`（头部有）外不在头部，回放配置
//!   一致性由宿主保证；③ 违约日志（如手工伪造重复 seq）在回放账本比对处一律
//!   报错中止（[`LogError::ChecksumMismatch`] 语义完整性第二道），不静默续跑。

use std::fmt;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use protocol::PlayerCommand;

use crate::engine::{Engine, EngineConfig, TickRecord};
use crate::intake::NoOpRecord;
use crate::ruleset::Ruleset;
use crate::session::Session;
use crate::state::MapState;

/// 日志头部元数据（7 字段，缺一即 [`LogError::MissingField`]）。
/// 字段序列化顺序即头部键序（规约口径）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LogMeta {
    pub seed: u64,
    pub engine_version: String,
    pub ruleset_hash: String,
    pub map_hash: String,
    pub tick_hz: u32,
    /// 数值换算坐标比例（协议 `COORD_SCALE` 口径）。
    pub coord_scale: u32,
    /// 数值换算表版本（HP/资金/坐标换算契约的版本号）。
    pub unit_table_version: u32,
}

/// 日志读写/回放失败。加载期任何不完整/不匹配一律拒绝（不「尽力兼容」）。
#[derive(Debug)]
pub enum LogError {
    /// 末尾截断/不完整/行内容损坏/行序不连续（行数与内容不符）。
    Truncated,
    /// 元数据与期望不符（版本/哈希/换算/seed），或跨 Hz 回放。
    VersionMismatch,
    /// 头部缺字段（载荷 = 字段名）。
    MissingField(&'static str),
    /// 校验码不符；或回放账本不可复现（语义完整性不符）。
    ChecksumMismatch,
    /// 文件系统层错误。
    Io(std::io::Error),
}

impl fmt::Display for LogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LogError::Truncated => write!(f, "日志截断/不完整，拒绝加载（不得跑半截模拟）"),
            LogError::VersionMismatch => write!(f, "日志元数据与期望不匹配，拒绝加载/回放"),
            LogError::MissingField(name) => write!(f, "日志头部缺字段: {name}"),
            LogError::ChecksumMismatch => write!(f, "日志校验码不符或账本不可复现，拒绝加载/中止回放"),
            LogError::Io(e) => write!(f, "日志 I/O 错误: {e}"),
        }
    }
}

impl std::error::Error for LogError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LogError::Io(e) => Some(e),
            _ => None,
        }
    }
}

/// 指令日志：头部 meta + 逐 tick 行。
/// `create` 追加写（每 tick 追加 + `flush`）；`open` 全量校验后只读（回放消费）。
#[derive(Debug)]
pub struct CommandLog {
    meta: LogMeta,
    /// 已落盘的逐 tick 账本（生效 tick → 生效指令 + 显式空操作，规范序）。
    ticks: Vec<TickRecord>,
    /// 追加写句柄；`open` 打开的日志为 `None`（只读）。
    writer: Option<BufWriter<File>>,
}

impl CommandLog {
    /// 创建日志：头部 meta 一行**先落盘** + `flush`（追加写生命周期的起点）。
    /// 同名文件截断重建。
    pub fn create(path: &Path, meta: &LogMeta) -> io::Result<CommandLog> {
        let mut writer = BufWriter::new(File::create(path)?);
        let header = serde_json::to_string(meta).map_err(json_io_err)?;
        writeln!(writer, "{header}")?;
        writer.flush()?;
        Ok(CommandLog { meta: meta.clone(), ticks: Vec::new(), writer: Some(writer) })
    }

    /// 追加一个 tick 的条目（**生效 tick** 口径）：调用方传
    /// [`crate::engine::TickRecord`] 整条最终账本——`record.tick`（生效 tick）+
    /// `record.applied`（`player_id` → `seq` 规范序、含 cap 裁决）+ `record.no_ops`
    /// （显式空操作，含丢弃原因），**落盘原样**（设计：指令日志含显式空操作，
    /// 是对局的完整权威记录）。
    ///
    /// 每条 `writeln!` + `flush`，行内带 `crc` 完整性标记；`record.tick` 必须从 0
    /// 连续递增（回放逐 tick 对齐的前置，违例属调用方错误）。
    pub fn append_tick(&mut self, record: &TickRecord) -> io::Result<()> {
        if record.tick != self.ticks.len() as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("tick 必须从 0 连续递增：期望 {}，得到 {}", self.ticks.len(), record.tick),
            ));
        }
        let writer = self.writer.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "open 打开的日志只读；追加须用 create")
        })?;
        let line = encode_tick_line(record)?;
        writeln!(writer, "{line}")?;
        writer.flush()?;
        self.ticks.push(record.clone());
        Ok(())
    }

    /// 加载日志：头部逐字段与 `expect` 比对 + 全部 tick 行完整性校验（crc、
    /// 行序连续、残行），**任何不合格直接拒绝**（[`LogError`]），不得跑半截模拟。
    pub fn open(path: &Path, expect: &LogMeta) -> Result<CommandLog, LogError> {
        let content = std::fs::read(path).map_err(LogError::Io)?;
        let mut segments = content.split(|b| *b == b'\n').collect::<Vec<&[u8]>>();
        // 文件以 \n 收尾 → split 末段为空；非空末段 = 最后一行没写完（残行/截断）。
        let tail = segments.pop().unwrap_or(&[]);
        if !tail.is_empty() {
            return Err(LogError::Truncated);
        }
        let mut lines = segments.into_iter();
        let header = lines.next().ok_or(LogError::Truncated)?; // 空文件 = 无头部
        let meta = parse_header(header, expect)?;

        let mut ticks = Vec::new();
        for (i, seg) in lines.enumerate() {
            let line = std::str::from_utf8(seg).map_err(|_| LogError::Truncated)?;
            ticks.push(decode_tick_line(line, i as u64)?);
        }
        Ok(CommandLog { meta, ticks, writer: None })
    }

    /// 逐 tick 账本（生效 tick → 生效指令 + 显式空操作，规范序）。
    ///
    /// `open` 已全量校验，条目恒为 `Ok`（`Result` 位按规约签名保留，供未来
    /// 惰性加载扩展）；`create` 追加路径返回已写入的条目。
    pub fn ticks(&self) -> Vec<Result<TickRecord, LogError>> {
        self.ticks.iter().map(|rec| Ok(rec.clone())).collect()
    }
}

/// 回放：`seed + 指令日志 → 逐 tick 状态哈希序列`（每 tick 步进后全状态哈希）。
///
/// 只重放日志、不重驱 Bot；seed 取自日志头。逐 tick 走唯一生效路径
/// （`submit` → `step`），并**比对生效账本**：提交被拒或账本与日志不符 =
/// 该 tick 不可复现，[`LogError::ChecksumMismatch`] 中止（语义完整性第二道），
/// 不静默续跑出假哈希序列。**回放只消费 `cmds`**：`no_ops` 是丢弃占位、不
/// 影响世界，不参与世界复现（账本比对也只比 `applied`）。**跨 Hz 回放拒绝**
/// （[`LogError::VersionMismatch`]）——指令会落到不同 tick 序列、逐 tick 校验
/// 静默错位，必须报警。`cfg` 其余参数（cap 等）须与原局一致，由宿主保证
/// （不在头部）。
pub fn replay(
    log: &CommandLog,
    cfg: &EngineConfig,
    map: &MapState,
    rules: &Ruleset,
) -> Result<Vec<[u8; 32]>, LogError> {
    if cfg.tick_hz != log.meta.tick_hz {
        return Err(LogError::VersionMismatch);
    }
    let mut engine = Engine::new(*cfg, log.meta.seed, map.clone(), rules.clone())
        .map_err(|e| LogError::Io(io::Error::new(io::ErrorKind::InvalidInput, e.to_string())))?;
    // 回放走唯一生效路径 `submit`（Task 6：submit 校验挂载会话）：日志只含合法
    // 参赛席位的生效指令，回放为每个出现的席位挂载 Bot 会话（宽限 0ms；回放逻辑
    // 时钟恒 0，不会触发迟到判定）——会话只做角色/slot 校验，不改变任何生效语义。
    let mut mounted = std::collections::BTreeSet::new();
    let mut hashes = Vec::with_capacity(log.ticks.len());
    for rec in &log.ticks {
        for cmd in &rec.applied {
            if mounted.insert(cmd.player) {
                engine.attach_session(Session::bot_player(cmd.player));
            }
            engine
                .submit(&Session::bot_player(cmd.player), cmd.clone())
                .map_err(|_| LogError::ChecksumMismatch)?;
        }
        engine.step();
        let applied = engine.applied_log().last().expect("step() 必归档一条 TickRecord");
        if applied.tick != rec.tick || applied.applied != rec.applied {
            return Err(LogError::ChecksumMismatch);
        }
        hashes.push(engine.state_hash());
    }
    Ok(hashes)
}

/// tick 行内容（校验码覆盖对象）：`{"t":..,"cmds":[..],"no_ops":[..]}`。
/// 字段顺序即规范序序列化键序（写读两侧同一 serde 口径）。
#[derive(Serialize, Deserialize)]
struct TickLineBody {
    t: u64,
    cmds: Vec<PlayerCommand>,
    no_ops: Vec<NoOpRecord>,
}

/// 行编码：`body = {"t":..,"cmds":[..],"no_ops":[..]}`，`crc` = body 字节的
/// blake3 前 8 字节（大端 u64）；整行 = body 原样合入 `crc` 字段（磁盘 body
/// 前缀 == 规范序列化）。
fn encode_tick_line(record: &TickRecord) -> io::Result<String> {
    let body = serde_json::to_string(&TickLineBody {
        t: record.tick,
        cmds: record.applied.clone(),
        no_ops: record.no_ops.clone(),
    })
    .map_err(json_io_err)?;
    let crc = crc_of(body.as_bytes());
    let prefix = body.strip_suffix('}').expect("serde_json 对象序列化以 } 收尾");
    Ok(format!("{prefix},\"crc\":{crc}}}"))
}

/// 行解码：拆 body/crc → crc 校验 → 规范序反序列化 → 行序连续校验。
/// 缺完整性标记/残行/损坏 → [`LogError::Truncated`]；crc 不符 →
/// [`LogError::ChecksumMismatch`]；行序不连续 → [`LogError::Truncated`]
/// （「行数与内容不符」）。
fn decode_tick_line(line: &str, expect_t: u64) -> Result<TickRecord, LogError> {
    // ① crc 是行内最后一个键（写入序保证；cmds/no_ops 无自由字符串字段
    //    ——reason 为固定变体名——分隔安全）。
    let split = line.rfind(",\"crc\":").ok_or(LogError::Truncated)?;
    let suffix = &line[split + ",\"crc\":".len()..];
    let crc_str = suffix.strip_suffix('}').ok_or(LogError::Truncated)?;
    let crc: u64 = crc_str.parse().map_err(|_| LogError::Truncated)?;
    // ② crc：body 原样字节（不含 crc 字段）的 blake3 前 8 字节。
    let body = format!("{}}}", &line[..split]);
    if crc_of(body.as_bytes()) != crc {
        return Err(LogError::ChecksumMismatch);
    }
    // ③ 规范序反序列化（严格整数通道随 `PlayerCommand`/`NoOpRecord`）。
    let parsed: TickLineBody = serde_json::from_str(&body).map_err(|_| LogError::Truncated)?;
    // ④ 行序连续性：第 i 行必须是 tick i。
    if parsed.t != expect_t {
        return Err(LogError::Truncated);
    }
    Ok(TickRecord { tick: parsed.t, applied: parsed.cmds, no_ops: parsed.no_ops })
}

/// 校验码：内容字节的 blake3 前 8 字节，大端解释为 u64。
fn crc_of(bytes: &[u8]) -> u64 {
    let h = blake3::hash(bytes);
    u64::from_be_bytes(h.as_bytes()[0..8].try_into().expect("blake3 哈希恒为 32 字节"))
}

/// 头部解析：逐字段存在性（[`LogError::MissingField`]）→ 逐字段与 `expect`
/// 比对（不符/类型不符 → [`LogError::VersionMismatch`]）；非 JSON 对象/损坏 →
/// [`LogError::Truncated`]。多余字段忽略（版本门禁由 `engine_version` 承担）。
fn parse_header(line: &[u8], expect: &LogMeta) -> Result<LogMeta, LogError> {
    let s = std::str::from_utf8(line).map_err(|_| LogError::Truncated)?;
    let v: Value = serde_json::from_str(s).map_err(|_| LogError::Truncated)?;
    let obj = v.as_object().ok_or(LogError::Truncated)?;

    let get = |key: &'static str| obj.get(key).ok_or(LogError::MissingField(key));

    let seed = get("seed")?.as_u64().ok_or(LogError::VersionMismatch)?;
    let engine_version = get("engine_version")?.as_str().ok_or(LogError::VersionMismatch)?;
    let ruleset_hash = get("ruleset_hash")?.as_str().ok_or(LogError::VersionMismatch)?;
    let map_hash = get("map_hash")?.as_str().ok_or(LogError::VersionMismatch)?;
    let tick_hz = get("tick_hz")?.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or(LogError::VersionMismatch)?;
    let coord_scale =
        get("coord_scale")?.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or(LogError::VersionMismatch)?;
    let unit_table_version = get("unit_table_version")?
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or(LogError::VersionMismatch)?;

    let meta = LogMeta {
        seed,
        engine_version: engine_version.to_string(),
        ruleset_hash: ruleset_hash.to_string(),
        map_hash: map_hash.to_string(),
        tick_hz,
        coord_scale,
        unit_table_version,
    };
    if &meta != expect {
        return Err(LogError::VersionMismatch);
    }
    Ok(meta)
}

fn json_io_err(e: serde_json::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}
