//! 指令日志与回放：追加写入、头部元数据、逐 tick 校验码、完整性拒绝。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **文件格式（行式 JSON）**：头部一行 meta JSON → 每 tick 一行
//!   `{"t":..,"cmds":[..],"no_ops":[..],"disconnected":[..],"crc":..}`（`disconnected`
//!   = 本 tick 生效的席位离场事件，空数组常态）。头部元数据**先落盘**（[`CommandLog::create`]），
//!   再逐 tick [`CommandLog::append_tick`] 追加；PF7 起每 [`LOG_FLUSH_INTERVAL`]（20）
//!   tick 批量 `flush` 一次，终局与 `Drop` 必 flush——崩溃/断电最多丢 1 秒日志。
//!   **格式扩键**（`disconnected`，2026-12 终局裁决修正）：格式变更即升
//!   [`LOG_FORMAT`]（= 3）与 crate 版本——旧格式日志在版本门禁处即拒
//!   （`MissingField`/`VersionMismatch`），不会误报 [`LogError::Truncated`]。
//! - **头部 8 字段缺一即拒**（[`LogError::MissingField`]）：`seed` /
//!   `engine_version` / `ruleset_hash` / `map_hash` / `tick_hz` / `coord_scale` /
//!   `unit_table_version`（数值换算表版本）/ `log_format`（**日志格式版本**
//!   [`LOG_FORMAT`]）。[`CommandLog::open`] 逐字段与期望比对：缺失 →
//!   `MissingField`，不符（含类型不符）→ [`LogError::VersionMismatch`]。
//!   **不「尽力兼容」**：版本/哈希/换算/seed/格式版本不匹配一律拒绝加载，
//!   绝不带病回放。**先判版本再判截断**：头部版本门禁先行于一切行级判定
//!   （旧行格式误报 `Truncated` 是诊断误导——旧格式日志必须报
//!   `MissingField`/`VersionMismatch`）。
//! - **每 tick 最小完整性标记**：`crc` = 该行内容（不含 `crc` 字段本身）的
//!   blake3 前 8 字节（大端 u64）。内容按规范序序列化（写读两侧同一 serde 口径）。
//! - **截断/不完整 → 拒绝加载**（[`LogError::Truncated`]），不得跑半截模拟出
//!   虚假复现：最后一行无换行（写入未完成）、行内容损坏、行序不连续（tick 必须
//!   为 0,1,2,…——「行数与内容不符」）都按截断拒绝。crc 不符 →
//!   [`LogError::ChecksumMismatch`]。全部在 `open` **全量校验，先拒绝后回放**。
//! - **回放只重放日志**（[`replay`]）：`seed + 指令日志 → 逐 tick 状态一致`。
//!   seed 取自日志头；逐 tick「submit → 离场事件重建 → step → 比对生效账本 →
//!   全状态哈希」，回放的终局 [`crate::verdict::EndState`] 与原局一致
//!   （含 `reason=disconnect`）。
//!   **回放元数据门禁**：构造引擎前逐项比对 `tick_hz` / `map_hash` /
//!   `ruleset_hash` / `coord_scale` / `unit_table_version`——换地图/规则/换算
//!   口径回放一律 [`LogError::VersionMismatch`]（静默错位 = 假绿）。
//! - **日志按生效 tick 记录完整账本**：[`CommandLog::append_tick`] 落盘的是
//!   [`crate::engine::TickRecord`] 整条最终账本——生效指令（`applied`，`player_id`
//!   → `seq` 规范序、含 cap 裁决后的最终生效集）**落盘原样** + **显式空操作**
//!   （`no_ops`，含 `player/seq/reason`）+ **离场事件**（`disconnected`，设计：
//!   「注入世界的结果必须记入指令日志（含显式空操作与离场事件）」「离场事件
//!   必须进指令日志/事件流，回放可见」）。**no_ops/disconnected 必须落盘**：
//!   日志是对局的完整权威记录，不只是回放输入。**回放消费 `cmds` 与
//!   `disconnected`**（[`replay`]）——指令重驱世界、离场事件重建席位败因集合
//!   （终局 `EndState` 与原局一致）；`no_ops` 不影响世界、不参与世界复现；
//!   `open` 结构校验（截断/crc/版本）对整行生效。**`disconnected` 不入世界哈希**
//!   （日志/事件流数据，与「日志游标不入哈希」同族）——逐 tick 哈希口径不变。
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

use protocol::{PlayerCommand, PlayerId, COORD_SCALE};

use crate::engine::{Engine, EngineConfig, TickRecord};
use crate::intake::NoOpRecord;
use crate::map::MapData;
use crate::ruleset::Ruleset;
use crate::session::Session;
use crate::teams::TeamAssignment;

/// 日志头部元数据（8 字段，缺一即 [`LogError::MissingField`]）。
/// 字段序列化顺序即头部键序（规约口径）；`log_format` 恒为**末字段**。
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
    /// 席位 → 队伍映射（规范形；空 = 每席一队 FFA）。回放据此重建队伍。
    #[serde(default)]
    pub teams: Vec<PlayerId>,
    /// **日志格式版本**（[`LOG_FORMAT`]）：显式字段，独立于 crate 版本的隐式
    /// 纪律。旧格式（= 1，行内无 `disconnected` 键）本来就会被拒——**先判版本
    /// 再判截断**：旧格式日志报 [`LogError::VersionMismatch`]，不得被行级判定
    /// 误报 [`LogError::Truncated`]。
    pub log_format: u32,
}

/// 日志格式版本（头部 `log_format` 字段的当前值）。
///
/// - **3**（当前）：头部新增 `teams`（多席位队伍配置；旧日志拒绝）。
/// - 2：tick 行 `{"t","cmds","no_ops","disconnected","crc"}`
///   （离场事件入账本，终局裁决 Task 17 修正）。
/// - 1：行内无 `disconnected` 键的旧格式（无 `log_format` 头字段——旧日志一律
///   [`LogError::MissingField`] / [`LogError::VersionMismatch`] 拒绝）。
///
/// **纪律（写死）**：日志格式或哈希域（[`crate::hash`]）变更必须**同步升
/// `LOG_FORMAT` 与 crate 版本**——两者是格式契约的显式门禁，不依赖
/// `engine_version` 的隐式纪律。
pub const LOG_FORMAT: u32 = 3;

/// PF7：日志批量 flush 间隔（tick）。终局与 `Drop` 时必 flush。
pub const LOG_FLUSH_INTERVAL: u64 = 20;

/// 数值换算表版本（日志头 `unit_table_version` 口径；HP/资金/坐标换算契约的
/// 版本号）。换算常量变更须升本值（与 `ruleset_hash` 双闸）。
pub const UNIT_TABLE_VERSION: u32 = 1;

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
/// `create` 追加写但不在内存保留条目（宿主用）；`create_with_memory` 额外保留
/// 逐 tick 内存副本（测试/回放校验用）；`open` 全量校验后只读（回放消费）。
#[derive(Debug)]
pub struct CommandLog {
    meta: LogMeta,
    /// 内存中的逐 tick 账本（`keep_ticks == false` 时恒空，宿主不双份保留）。
    ticks: Vec<TickRecord>,
    /// 是否在内存保留逐 tick 条目。
    keep_ticks: bool,
    /// 下一个期望的 tick 序号（不依赖 `ticks.len()`，不保留条目时也能校验连续）。
    next_tick: u64,
    /// 追加写句柄；`open` 打开的日志为 `None`（只读）。
    writer: Option<BufWriter<File>>,
}

impl CommandLog {
    /// 创建日志：头部 meta 一行**先落盘** + `flush`（追加写生命周期的起点）。
    /// 同名文件截断重建。**不在内存保留逐 tick 条目**（PF6：宿主路径只写不留）。
    pub fn create(path: &Path, meta: &LogMeta) -> io::Result<CommandLog> {
        Self::create_inner(path, meta, false)
    }

    /// 同 [`CommandLog::create`]，但额外在内存保留逐 tick 条目（测试/校验用）。
    pub fn create_with_memory(path: &Path, meta: &LogMeta) -> io::Result<CommandLog> {
        Self::create_inner(path, meta, true)
    }

    fn create_inner(path: &Path, meta: &LogMeta, keep_ticks: bool) -> io::Result<CommandLog> {
        let mut writer = BufWriter::new(File::create(path)?);
        let header = serde_json::to_string(meta).map_err(json_io_err)?;
        writeln!(writer, "{header}")?;
        writer.flush()?;
        Ok(CommandLog {
            meta: meta.clone(),
            ticks: Vec::new(),
            keep_ticks,
            next_tick: 0,
            writer: Some(writer),
        })
    }

    /// 追加一个 tick 的条目（**生效 tick** 口径）：调用方传
    /// [`crate::engine::TickRecord`] 整条最终账本——`record.tick`（生效 tick）+
    /// `record.applied`（`player_id` → `seq` 规范序、含 cap 裁决）+ `record.no_ops`
    /// （显式空操作，含丢弃原因）+ `record.disconnected`（离场事件，回放重建
    /// 席位败因集合），**落盘原样**（设计：指令日志含显式空操作与离场事件，
    /// 是对局的完整权威记录）。
    ///
    /// 每条 `writeln!` 带 `crc` 完整性标记；每 20 tick 批量 `flush`（终局/`Drop`
    /// 必 flush）；`record.tick` 必须从 0 连续递增（回放逐 tick 对齐的前置，违例属调用方错误）。
    pub fn append_tick(&mut self, record: &TickRecord) -> io::Result<()> {
        if record.tick != self.next_tick {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("tick 必须从 0 连续递增：期望 {}，得到 {}", self.next_tick, record.tick),
            ));
        }
        let writer = self.writer.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "open 打开的日志只读；追加须用 create")
        })?;
        let line = encode_tick_line(record)?;
        writeln!(writer, "{line}")?;
        self.next_tick += 1;
        if self.next_tick % LOG_FLUSH_INTERVAL == 0 {
            writer.flush()?;
        }
        if self.keep_ticks {
            self.ticks.push(record.clone());
        }
        Ok(())
    }

    /// 显式 flush（终局/收尾调用；`Drop` 也兜底 flush）。
    pub fn flush(&mut self) -> io::Result<()> {
        match self.writer.as_mut() {
            Some(w) => w.flush(),
            None => Ok(()),
        }
    }

    /// 加载日志：头部逐字段与 `expect` 比对 + 全部 tick 行完整性校验（crc、
    /// 行序连续、残行），**任何不合格直接拒绝**（[`LogError`]），不得跑半截模拟。
    pub fn open(path: &Path, expect: &LogMeta) -> Result<CommandLog, LogError> {
        let content = std::fs::read(path).map_err(LogError::Io)?;
        Self::parse_bytes(&content, expect)
    }

    /// 从内存字节解析日志（对局包/旁车加载复用同一严格口径）。
    pub fn parse_bytes(content: &[u8], expect: &LogMeta) -> Result<CommandLog, LogError> {
        let mut segments = content.split(|b| *b == b'\n').collect::<Vec<&[u8]>>();
        // 文件以 \n 收尾 → split 末段为空；非空末段 = 最后一行没写完（残行/截断）。
        let tail = segments.pop().unwrap_or(&[]);
        // **先判版本再判截断**：头部版本门禁（8 字段，含 `log_format`）先行于
        // 一切行级判定——旧格式日志必须报 `MissingField`/`VersionMismatch`，
        // 不得被行级判定误报 [`LogError::Truncated`]（诊断误导 = 静默分叉温床）。
        let header = segments.first().copied().ok_or(LogError::Truncated)?; // 空文件 = 无头部
        let meta = parse_header(header, expect)?;
        // 版本门禁通过后再判截断/逐行完整性。
        if !tail.is_empty() {
            return Err(LogError::Truncated);
        }

        let mut ticks = Vec::new();
        for (i, seg) in segments[1..].iter().enumerate() {
            let line = std::str::from_utf8(seg).map_err(|_| LogError::Truncated)?;
            ticks.push(decode_tick_line(line, i as u64)?);
        }
        let next_tick = ticks.len() as u64;
        Ok(CommandLog { meta, ticks, keep_ticks: true, next_tick, writer: None })
    }

    /// 逐 tick 账本（生效 tick → 生效指令 + 显式空操作，规范序）。
    ///
    /// `open` 已全量校验，条目恒为 `Ok`（`Result` 位按规约签名保留，供未来
    /// 惰性加载扩展）；`create`（宿主路径）不在内存保留条目故为空，
    /// `create_with_memory` / `open` 返回逐 tick 条目。
    pub fn ticks(&self) -> Vec<Result<TickRecord, LogError>> {
        self.ticks.iter().map(|rec| Ok(rec.clone())).collect()
    }

    /// 逐 tick 账本只读切片（`open`/`parse_bytes` 已全量校验）。
    pub fn tick_records(&self) -> &[TickRecord] {
        &self.ticks
    }

    /// 头部元数据只读访问。
    pub fn meta(&self) -> &LogMeta {
        &self.meta
    }
}

/// 解析日志首行头部字段（不做与期望值比较，不做截断/逐行校验）。
/// 供回放加载器先读取头部、再构造期望元数据做严格门禁。
pub fn read_log_meta(content: &[u8]) -> Result<LogMeta, LogError> {
    let head = content.split(|b| *b == b'\n').next().unwrap_or(&[]);
    if head.is_empty() {
        return Err(LogError::Truncated);
    }
    parse_header_fields(head)
}

impl Drop for CommandLog {
    fn drop(&mut self) {
        if let Some(w) = self.writer.as_mut() {
            let _ = w.flush();
        }
    }
}

/// 回放产物：逐 tick 全状态哈希 + 终局裁决（与原局一致的复现结果）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replay {
    /// 每 tick 步进后的全状态哈希（逐 tick 校验口径不变；`disconnected` 不入哈希）。
    pub hashes: Vec<[u8; 32]>,
    /// 终局裁决（[`crate::verdict::EndState`]，含 `reason=disconnect` 的离场终局；
    /// `None` = 跑完日志仍未终局）。由回放读回的离场事件重建败因集合后经唯一
    /// 评估点产生——与原局完全相等。
    pub end_state: Option<crate::EndState>,
}

/// 回放：`seed + 指令日志 → 逐 tick 状态哈希序列`（每 tick 步进后全状态哈希）。
///
/// 只重放日志、不重驱 Bot；seed 取自日志头。**构造引擎前逐项校验元数据**：
/// `tick_hz` / `map_hash == map.hash()` / `ruleset_hash == rules.hash()` /
/// `coord_scale` / `unit_table_version` 任一不符 → [`LogError::VersionMismatch`]
/// （换地图/规则/换算口径回放 = 假绿，必须拒绝）。逐 tick 走唯一生效路径
/// （`submit` → `step`），并**比对生效账本**：提交被拒或账本与日志不符 =
/// 该 tick 不可复现，[`LogError::ChecksumMismatch`] 中止（语义完整性第二道），
/// 不静默续跑出假哈希序列。**回放消费 `cmds` 与 `disconnected`**：指令重驱世界；
/// 离场事件经 [`Engine::mark_disconnected`] 重建席位败因集合（归入本 tick，
/// 与原局落 tick 同口径）→ 终局 [`Replay::end_state`] 与原局完全相等；
/// `no_ops` 是丢弃占位、不影响世界，不参与世界复现（账本比对只比 `applied`
/// 与 `disconnected`）。**跨 Hz 回放拒绝**（[`LogError::VersionMismatch`]）
/// ——指令会落到不同 tick 序列、逐 tick 校验静默错位，必须报警。`cfg` 其余
/// 参数（cap 等）须与原局一致，由宿主保证（不在头部）。
pub fn replay(
    log: &CommandLog,
    cfg: &EngineConfig,
    map: &MapData,
    rules: &Ruleset,
) -> Result<Replay, LogError> {
    if cfg.tick_hz != log.meta.tick_hz
        || log.meta.map_hash != map.hash()
        || log.meta.ruleset_hash != rules.hash()
        || log.meta.coord_scale != COORD_SCALE as u32
        || log.meta.unit_table_version != UNIT_TABLE_VERSION
    {
        return Err(LogError::VersionMismatch);
    }
    let seats = map
        .initial
        .iter()
        .map(|e| e.owner)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let teams = if log.meta.teams.is_empty() {
        TeamAssignment::ffa(seats)
    } else {
        TeamAssignment::new(log.meta.teams.clone()).map_err(|_| LogError::VersionMismatch)?
    };
    if teams.len() != seats {
        return Err(LogError::VersionMismatch);
    }
    // PF6：回放只需要最后一条账本做逐 tick 比对，不在内存保留整局记录。
    let replay_cfg = EngineConfig { keep_applied_log: false, ..*cfg };
    let mut engine =
        Engine::new_with_teams(replay_cfg, log.meta.seed, map.clone(), rules.clone(), teams)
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
        // 离场事件重建（与原局同口径：step 前上报 → 本 tick ③ 起生效于裁决、
        // 事件记入本 tick 账本）。账本比对兜底：伪造/重复/乱序的事件序列必然与
        // 引擎重建的规范序账本不符 → ChecksumMismatch。
        for &p in &rec.disconnected {
            engine.mark_disconnected(p);
        }
        engine.step();
        let applied = engine.last_tick_record().expect("step() 必归档一条 TickRecord");
        if applied.tick != rec.tick
            || applied.applied != rec.applied
            || applied.disconnected != rec.disconnected
        {
            return Err(LogError::ChecksumMismatch);
        }
        hashes.push(engine.state_hash());
    }
    Ok(Replay { hashes, end_state: engine.end_state().cloned() })
}

/// tick 行内容（校验码覆盖对象）：
/// `{"t":..,"cmds":[..],"no_ops":[..],"disconnected":[..]}`。
/// 字段顺序即规范序序列化键序（写读两侧同一 serde 口径）。
#[derive(Serialize, Deserialize)]
struct TickLineBody {
    t: u64,
    cmds: Vec<PlayerCommand>,
    no_ops: Vec<NoOpRecord>,
    /// 本 tick 生效的席位离场事件（席位号升序、每席位只记首次；空数组常态）。
    /// **必填键**（缺键 = 旧行格式，按 [`LogError::Truncated`] 拒绝，不尽力兼容）。
    disconnected: Vec<PlayerId>,
}

/// 行编码：`body = {"t":..,"cmds":[..],"no_ops":[..],"disconnected":[..]}`，
/// `crc` = body 字节的 blake3 前 8 字节（大端 u64）；整行 = body 原样合入
/// `crc` 字段（磁盘 body 前缀 == 规范序列化）。
fn encode_tick_line(record: &TickRecord) -> io::Result<String> {
    let body = serde_json::to_string(&TickLineBody {
        t: record.tick,
        cmds: record.applied.clone(),
        no_ops: record.no_ops.clone(),
        disconnected: record.disconnected.clone(),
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
    // ① crc 是行内最后一个键（写入序保证；cmds/no_ops/disconnected 无自由字符串
    //    字段——reason 为固定变体名、席位号为整数——分隔安全）。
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
    Ok(TickRecord {
        tick: parsed.t,
        applied: parsed.cmds,
        no_ops: parsed.no_ops,
        disconnected: parsed.disconnected,
    })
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
    let meta = parse_header_fields(line)?;
    if &meta != expect {
        return Err(LogError::VersionMismatch);
    }
    Ok(meta)
}

fn parse_header_fields(line: &[u8]) -> Result<LogMeta, LogError> {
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
    let log_format =
        get("log_format")?.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or(LogError::VersionMismatch)?;
    let teams = match obj.get("teams") {
        Some(v) => v
            .as_array()
            .ok_or(LogError::VersionMismatch)?
            .iter()
            .map(|x| {
                x.as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or(LogError::VersionMismatch)
            })
            .collect::<Result<Vec<PlayerId>, _>>()?,
        None => Vec::new(),
    };

    let meta = LogMeta {
        seed,
        engine_version: engine_version.to_string(),
        ruleset_hash: ruleset_hash.to_string(),
        map_hash: map_hash.to_string(),
        tick_hz,
        coord_scale,
        unit_table_version,
        teams,
        log_format,
    };
    Ok(meta)
}

fn json_io_err(e: serde_json::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}
