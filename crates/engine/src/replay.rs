//! 对局旁车（`*.replay.json`）、单文件对局包（`*.match.json`）与回放加载/播放。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use protocol::{Observation, PlayerId, Role, COORD_SCALE};
use serde::{Deserialize, Serialize};

use crate::engine::{Engine, EngineConfig, TickRecord};
use crate::host::ENGINE_VERSION;
use crate::log::{
    read_log_meta, replay, CommandLog, LogError, LogMeta, LOG_FORMAT, UNIT_TABLE_VERSION,
};
use crate::map::MapData;
use crate::ruleset::Ruleset;
use crate::session::Session;
use crate::teams::TeamAssignment;
use crate::verdict::{EndState, PlayerResult};

/// 旁车文件格式标识。
pub const REPLAY_META_FORMAT: &str = "show-me-your-ai/replay-meta";
/// 单文件对局包格式标识。
pub const MATCH_FILE_FORMAT: &str = "show-me-your-ai/match-file";
/// 旁车格式版本。
pub const REPLAY_META_VERSION: u32 = 1;
/// 对局包格式版本。
pub const MATCH_FILE_VERSION: u32 = 1;
/// 回放旁观观察帧使用的席位号（不与 0..=4 参赛席位冲突）。
pub const REPLAY_VIEWER_SLOT: PlayerId = 8;

/// 录制旁车（`*.replay.json`）：地图快照 + 来源路径。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayMeta {
    pub format: String,
    pub format_version: u32,
    pub created_unix: u64,
    pub map_path: String,
    pub map_toml: String,
}

impl ReplayMeta {
    pub fn new(map_path: String, map_toml: String, created_unix: u64) -> Self {
        ReplayMeta {
            format: REPLAY_META_FORMAT.to_string(),
            format_version: REPLAY_META_VERSION,
            created_unix,
            map_path,
            map_toml,
        }
    }

    /// 校验格式/版本、解析地图快照并比对日志头的地图哈希。
    pub fn validate(&self, expected_map_hash: &str) -> Result<MapData, ReplayError> {
        if self.format != REPLAY_META_FORMAT || self.format_version != REPLAY_META_VERSION {
            return Err(ReplayError::Format(format!(
                "旁车格式不符: {} v{}",
                self.format, self.format_version
            )));
        }
        let map = MapData::from_toml(&self.map_toml).map_err(|e| ReplayError::Map(e.to_string()))?;
        if map.hash() != expected_map_hash {
            return Err(ReplayError::MapHashMismatch);
        }
        Ok(map)
    }
}

/// 单文件对局包（`*.match.json`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchFile {
    pub format: String,
    pub format_version: u32,
    pub created_unix: u64,
    pub log_blake3: String,
    pub meta: ReplayMeta,
    pub log: String,
}

/// 回放加载/打包/播放错误（一律可读拒绝，不静默继续）。
#[derive(Debug)]
pub enum ReplayError {
    Io(std::io::Error),
    Json(String),
    Format(String),
    Map(String),
    /// 无旁车且 `maps_dir` 中找不到匹配 `map_hash` 的地图（载荷 = map_hash）。
    MapMissing(String),
    MapHashMismatch,
    Version {
        field: &'static str,
        log: String,
        current: String,
    },
    Log(LogError),
}

impl fmt::Display for ReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReplayError::Io(e) => write!(f, "回放文件 I/O 错误: {e}"),
            ReplayError::Json(e) => write!(f, "回放文件 JSON 错误: {e}"),
            ReplayError::Format(s) => write!(f, "回放文件格式错误: {s}"),
            ReplayError::Map(s) => write!(f, "地图快照解析失败: {s}"),
            ReplayError::MapMissing(h) => {
                write!(f, "找不到匹配的地图（map_hash={h}），请使用带地图快照的对局文件")
            }
            ReplayError::MapHashMismatch => write!(f, "地图快照与日志头 map_hash 不匹配"),
            ReplayError::Version { field, log, current } => {
                write!(f, "{field} 不匹配（日志 {log}，当前 {current}），拒绝回放")
            }
            ReplayError::Log(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ReplayError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ReplayError::Io(e) => Some(e),
            ReplayError::Log(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ReplayError {
    fn from(e: std::io::Error) -> Self {
        ReplayError::Io(e)
    }
}

impl From<LogError> for ReplayError {
    fn from(e: LogError) -> Self {
        ReplayError::Log(e)
    }
}

impl From<serde_json::Error> for ReplayError {
    fn from(e: serde_json::Error) -> Self {
        ReplayError::Json(e.to_string())
    }
}

fn validate_meta_shape(meta: &ReplayMeta) -> Result<(), ReplayError> {
    if meta.format != REPLAY_META_FORMAT || meta.format_version != REPLAY_META_VERSION {
        return Err(ReplayError::Format(format!(
            "旁车格式不符: {} v{}",
            meta.format, meta.format_version
        )));
    }
    Ok(())
}

/// 写录制旁车（旁车与日志同 stem，例如 `match.ndjson` → `match.replay.json`）。
pub fn write_replay_meta(path: &Path, meta: &ReplayMeta) -> Result<(), ReplayError> {
    validate_meta_shape(meta)?;
    let text = serde_json::to_string(meta)?;
    std::fs::write(path, text)?;
    Ok(())
}

/// 读录制旁车并校验格式/版本（地图哈希在 [`open_replay`] 里对日志头校验）。
pub fn read_replay_meta(path: &Path) -> Result<ReplayMeta, ReplayError> {
    let text = std::fs::read_to_string(path)?;
    let meta: ReplayMeta = serde_json::from_str(&text)?;
    validate_meta_shape(&meta)?;
    Ok(meta)
}

/// 日志文本的 blake3 十六进制摘要。
pub fn log_blake3(log: &str) -> String {
    blake3::hash(log.as_bytes()).to_hex().to_string()
}

/// 把 `*.ndjson` + `*.replay.json` 打包成单个 `*.match.json`。
pub fn pack_match_file(
    log_path: &Path,
    meta_path: &Path,
    out_path: &Path,
) -> Result<MatchFile, ReplayError> {
    let meta = read_replay_meta(meta_path)?;
    let log = std::fs::read_to_string(log_path)?;
    let match_file = MatchFile {
        format: MATCH_FILE_FORMAT.to_string(),
        format_version: MATCH_FILE_VERSION,
        created_unix: meta.created_unix,
        log_blake3: log_blake3(&log),
        meta,
        log,
    };
    let text = serde_json::to_string(&match_file)?;
    std::fs::write(out_path, text)?;
    Ok(match_file)
}

/// 读取并校验单个 `*.match.json`（格式/版本/blake3 完整性）。
pub fn unpack_match_file(path: &Path) -> Result<MatchFile, ReplayError> {
    let text = std::fs::read_to_string(path)?;
    let mf: MatchFile = serde_json::from_str(&text)?;
    if mf.format != MATCH_FILE_FORMAT || mf.format_version != MATCH_FILE_VERSION {
        return Err(ReplayError::Format(format!(
            "对局包格式不符: {} v{}",
            mf.format, mf.format_version
        )));
    }
    if log_blake3(&mf.log) != mf.log_blake3 {
        return Err(ReplayError::Log(LogError::ChecksumMismatch));
    }
    validate_meta_shape(&mf.meta)?;
    Ok(mf)
}

/// 加载后的对局（已通过全部严格门禁与完整预校验）。
#[derive(Debug)]
pub struct ReplayMatch {
    pub log: CommandLog,
    pub map: MapData,
    pub rules: Ruleset,
    pub teams: TeamAssignment,
    pub map_source: String,
}

fn find_map_by_hash(maps_dir: &Path, map_hash: &str) -> Result<(MapData, String), ReplayError> {
    let entries = match std::fs::read_dir(maps_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ReplayError::MapMissing(map_hash.to_string()))
        }
        Err(e) => return Err(ReplayError::Io(e)),
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("toml"))
        .collect();
    paths.sort();
    for p in paths {
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(map) = MapData::from_toml(&text) else {
            continue;
        };
        if map.hash() == map_hash {
            return Ok((map, p.to_string_lossy().to_string()));
        }
    }
    Err(ReplayError::MapMissing(map_hash.to_string()))
}

/// 打开对局文件（`*.match.json` 或 `*.ndjson` + 旁车/地图扫描）并做完整校验。
pub fn open_replay(
    path: &Path,
    rules: &Ruleset,
    maps_dir: &Path,
) -> Result<ReplayMatch, ReplayError> {
    let is_bundle = path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.ends_with(".match.json"));
    let (log_text, sidecar) = if is_bundle {
        let mf = unpack_match_file(path)?;
        (mf.log, Some(mf.meta))
    } else {
        let log_text = std::fs::read_to_string(path)?;
        let meta_path = path.with_extension("replay.json");
        let meta = if meta_path.exists() {
            Some(read_replay_meta(&meta_path)?)
        } else {
            None
        };
        (log_text, meta)
    };
    let header: LogMeta = read_log_meta(log_text.as_bytes())?;
    if header.engine_version != ENGINE_VERSION {
        return Err(ReplayError::Version {
            field: "engine_version",
            log: header.engine_version.clone(),
            current: ENGINE_VERSION.to_string(),
        });
    }
    if header.ruleset_hash != rules.hash() {
        return Err(ReplayError::Version {
            field: "ruleset_hash",
            log: header.ruleset_hash.clone(),
            current: rules.hash(),
        });
    }
    if header.tick_hz != rules.tick_hz {
        return Err(ReplayError::Version {
            field: "tick_hz",
            log: header.tick_hz.to_string(),
            current: rules.tick_hz.to_string(),
        });
    }
    if header.coord_scale != COORD_SCALE as u32 {
        return Err(ReplayError::Version {
            field: "coord_scale",
            log: header.coord_scale.to_string(),
            current: (COORD_SCALE as u32).to_string(),
        });
    }
    if header.unit_table_version != UNIT_TABLE_VERSION {
        return Err(ReplayError::Version {
            field: "unit_table_version",
            log: header.unit_table_version.to_string(),
            current: UNIT_TABLE_VERSION.to_string(),
        });
    }
    if header.log_format != LOG_FORMAT {
        return Err(ReplayError::Version {
            field: "log_format",
            log: header.log_format.to_string(),
            current: LOG_FORMAT.to_string(),
        });
    }

    let (map, map_source) = if let Some(meta) = &sidecar {
        let map = meta.validate(&header.map_hash)?;
        (map, meta.map_path.clone())
    } else {
        find_map_by_hash(maps_dir, &header.map_hash)?
    };
    if map.hash() != header.map_hash {
        return Err(ReplayError::MapHashMismatch);
    }

    let seats = map
        .initial
        .iter()
        .map(|e| e.owner)
        .collect::<BTreeSet<_>>()
        .len();
    let teams = if header.teams.is_empty() {
        TeamAssignment::ffa(seats)
    } else {
        TeamAssignment::new(header.teams.clone())
            .map_err(|e| ReplayError::Format(format!("队伍配置非法: {e}")))?
    };
    if teams.len() != seats {
        return Err(ReplayError::Version {
            field: "teams",
            log: format!("{:?}", header.teams),
            current: format!("{seats} 席"),
        });
    }

    let log = CommandLog::parse_bytes(log_text.as_bytes(), &header)?;
    let cfg = EngineConfig {
        tick_hz: rules.tick_hz,
        ..Default::default()
    };
    replay(&log, &cfg, &map, rules)?;
    Ok(ReplayMatch {
        log,
        map,
        rules: rules.clone(),
        teams,
        map_source,
    })
}

/// 日志回放播放器：按日志 tick 驱动一个独立 `Engine`，只读旁观观察。
pub struct ReplayPlayer {
    seed: u64,
    map: MapData,
    rules: Ruleset,
    teams: TeamAssignment,
    cfg: EngineConfig,
    ticks: Vec<TickRecord>,
    engine: Engine,
    pos: u64,
    mounted: BTreeSet<PlayerId>,
    poisoned: bool,
}

impl ReplayPlayer {
    /// 从已加载的 `ReplayMatch` 构造播放器（tick 0 初始世界）。
    pub fn new(m: ReplayMatch) -> Result<ReplayPlayer, ReplayError> {
        let seed = m.log.meta().seed;
        let cfg = EngineConfig {
            tick_hz: m.rules.tick_hz,
            keep_applied_log: false,
            ..Default::default()
        };
        let ticks = m.log.tick_records().to_vec();
        let engine = Engine::new_with_teams(
            cfg,
            seed,
            m.map.clone(),
            m.rules.clone(),
            m.teams.clone(),
        )
        .map_err(|e| ReplayError::Format(format!("初始化回放引擎失败: {e:?}")))?;
        Ok(ReplayPlayer {
            seed,
            map: m.map,
            rules: m.rules,
            teams: m.teams,
            cfg,
            ticks,
            engine,
            pos: 0,
            mounted: BTreeSet::new(),
            poisoned: false,
        })
    }

    pub fn total_ticks(&self) -> u64 {
        self.ticks.len() as u64
    }

    pub fn pos(&self) -> u64 {
        self.pos
    }

    pub fn tick_hz(&self) -> u32 {
        self.rules.tick_hz
    }

    pub fn end_state(&self) -> Option<&EndState> {
        self.engine.end_state()
    }

    /// 是否已到日志末尾且日志没有终局（中断/席位出局/tick 上限）。
    pub fn interrupted(&self) -> bool {
        self.pos >= self.total_ticks() && self.engine.end_state().is_none()
    }

    pub fn eliminated(&self) -> &BTreeMap<PlayerId, (u64, PlayerResult)> {
        self.engine.eliminated()
    }

    /// 是否因账本不可复现已中止（中止后 `step_forward` 一律报错）。
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    fn reset_engine(&mut self) -> Result<(), ReplayError> {
        self.engine = Engine::new_with_teams(
            self.cfg,
            self.seed,
            self.map.clone(),
            self.rules.clone(),
            self.teams.clone(),
        )
        .map_err(|e| ReplayError::Format(format!("重建回放引擎失败: {e:?}")))?;
        self.pos = 0;
        self.mounted.clear();
        self.poisoned = false;
        Ok(())
    }

    /// 前进一个日志 tick；到末尾返回 `Ok(false)`。
    pub fn step_forward(&mut self) -> Result<bool, ReplayError> {
        if self.poisoned {
            return Err(ReplayError::Log(LogError::ChecksumMismatch));
        }
        let Some(rec) = self.ticks.get(self.pos as usize).cloned() else {
            return Ok(false);
        };
        for cmd in &rec.applied {
            if self.mounted.insert(cmd.player) {
                self.engine.attach_session(Session::bot_player(cmd.player));
            }
            if self
                .engine
                .submit(&Session::bot_player(cmd.player), cmd.clone())
                .is_err()
            {
                self.poisoned = true;
                return Err(ReplayError::Log(LogError::ChecksumMismatch));
            }
        }
        for &p in &rec.disconnected {
            self.engine.mark_disconnected(p);
        }
        self.engine.step();
        let applied = self
            .engine
            .last_tick_record()
            .expect("step() 必归档一条 TickRecord");
        if applied.tick != rec.tick
            || applied.applied != rec.applied
            || applied.disconnected != rec.disconnected
        {
            self.poisoned = true;
            return Err(ReplayError::Log(LogError::ChecksumMismatch));
        }
        self.pos += 1;
        Ok(true)
    }

    /// 定位到指定 tick（0 = 初始世界；向后拖动会重建引擎快进）。
    pub fn seek(&mut self, target: u64) -> Result<(), ReplayError> {
        let target = target.min(self.total_ticks());
        if target < self.pos {
            self.reset_engine()?;
        }
        while self.pos < target {
            if !self.step_forward()? {
                break;
            }
        }
        Ok(())
    }

    /// 旁观上帝视角观察帧。
    pub fn observation(&self) -> Observation {
        self.engine
            .observation(REPLAY_VIEWER_SLOT, Role::Spectator)
    }

    /// 强制全量矿量的旁观观察帧（首帧/seek 后重建矿量缓存）。
    pub fn observation_full_ore(&self) -> Observation {
        self.engine
            .observation_full_ore(REPLAY_VIEWER_SLOT, Role::Spectator)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{load_data, m0_rules};
    use crate::log::{CommandLog, LogError};
    use protocol::{CommandKind, PlayerCommand};
    use crate::ruleset::Ruleset;
    use crate::session::Session;
    use crate::teams::TeamAssignment;
    use crate::engine::{Engine, EngineConfig};
    use crate::map::MapData;
    use serde_json::Value;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT_TMP: AtomicU32 = AtomicU32::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = NEXT_TMP.fetch_add(1, Ordering::SeqCst);
        let p = std::env::temp_dir().join(format!(
            "engine_replay_{tag}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn duel() -> (MapData, Ruleset) {
        load_data(&repo_root().join("data/maps/duel_64.toml")).unwrap()
    }

    fn write_short_log(
        dir: &Path,
        map: &MapData,
        rules: &Ruleset,
        resign_at: Option<u64>,
        ticks: u64,
    ) -> (PathBuf, crate::log::LogMeta) {
        let seed = 7u64;
        let cfg = EngineConfig {
            tick_hz: rules.tick_hz,
            keep_applied_log: false,
            ..Default::default()
        };
        let teams = TeamAssignment::new(vec![0, 1]).unwrap();
        let mut engine =
            Engine::new_with_teams(cfg, seed, map.clone(), rules.clone(), teams.clone()).unwrap();
        let s0 = Session::bot_player(0);
        engine.attach_session(s0.clone());
        engine.attach_session(Session::bot_player(1));
        let meta = crate::game_meta(seed, &cfg, map, rules, &teams);
        let log_path = dir.join("match.ndjson");
        let mut log = CommandLog::create_with_memory(&log_path, &meta).unwrap();
        for t in 0..ticks {
            if Some(t) == resign_at {
                engine
                    .submit(
                        &s0,
                        PlayerCommand {
                            player: 0,
                            seq: 1,
                            tick: t,
                            kind: CommandKind::Resign,
                        },
                    )
                    .unwrap();
            }
            engine.step();
            let rec = engine.last_tick_record().unwrap();
            log.append_tick(rec).unwrap();
            if engine.end_state().is_some() {
                break;
            }
        }
        log.flush().unwrap();
        (log_path, meta)
    }

    fn sidecar_for(map: &MapData) -> ReplayMeta {
        ReplayMeta::new(
            "data/maps/duel_64.toml".to_string(),
            map.to_toml("duel_64"),
            1_700_000_000,
        )
    }

    #[test]
    fn command_log_parse_bytes_matches_open_and_rejects_truncated() {
        let dir = temp_dir("log_parse");
        let (map, rules) = duel();
        let (path, meta) = write_short_log(&dir, &map, &rules, None, 3);
        let bytes = std::fs::read(&path).unwrap();
        let opened = CommandLog::open(&path, &meta).expect("open");
        let parsed = CommandLog::parse_bytes(&bytes, &meta).expect("parse_bytes");
        assert_eq!(opened.tick_records(), parsed.tick_records());
        assert_eq!(parsed.tick_records().len(), 3);
        let cut = &bytes[..bytes.len() - 5];
        assert!(matches!(
            CommandLog::parse_bytes(cut, &meta),
            Err(LogError::Truncated)
        ));
        assert!(matches!(
            CommandLog::parse_bytes(&bytes, &crate::m0_meta(7, &EngineConfig::default())),
            Err(LogError::VersionMismatch)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replay_meta_and_bundle_roundtrip_and_tamper_rejected() {
        let dir = temp_dir("bundle");
        let (map, rules) = duel();
        let (log_path, _) = write_short_log(&dir, &map, &rules, None, 3);
        let meta = sidecar_for(&map);
        let meta_path = log_path.with_extension("replay.json");
        write_replay_meta(&meta_path, &meta).unwrap();
        let read_back = read_replay_meta(&meta_path).unwrap();
        assert_eq!(read_back, meta);

        let bundle_path = log_path.with_extension("match.json");
        let packed = pack_match_file(&log_path, &meta_path, &bundle_path).unwrap();
        assert_eq!(packed.format, MATCH_FILE_FORMAT);
        assert_eq!(packed.format_version, MATCH_FILE_VERSION);
        let unpacked = unpack_match_file(&bundle_path).unwrap();
        assert_eq!(unpacked.meta, meta);
        assert_eq!(unpacked.log, std::fs::read_to_string(&log_path).unwrap());

        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&bundle_path).unwrap()).unwrap();
        let log_s = v["log"].as_str().unwrap().to_string();
        v["log"] = Value::String(format!("{log_s} "));
        std::fs::write(&bundle_path, serde_json::to_string(&v).unwrap()).unwrap();
        assert!(matches!(
            unpack_match_file(&bundle_path),
            Err(ReplayError::Log(LogError::ChecksumMismatch))
        ));

        let mut v2: Value = serde_json::from_str(&std::fs::read_to_string(&bundle_path).unwrap()).unwrap();
        v2["format_version"] = Value::from(2);
        std::fs::write(&bundle_path, serde_json::to_string(&v2).unwrap()).unwrap();
        assert!(unpack_match_file(&bundle_path).is_err());

        let bad_meta_path = dir.join("bad.replay.json");
        let mut good: Value = serde_json::from_str(&serde_json::to_string(&meta).unwrap()).unwrap();
        good["unexpected"] = Value::from(1);
        std::fs::write(&bad_meta_path, serde_json::to_string(&good).unwrap()).unwrap();
        assert!(read_replay_meta(&bad_meta_path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_replay_accepts_pair_bundle_and_legacy_log() {
        let dir = temp_dir("open");
        let (map, rules) = duel();
        let (log_path, _) = write_short_log(&dir, &map, &rules, None, 3);
        let meta = sidecar_for(&map);
        let meta_path = log_path.with_extension("replay.json");
        write_replay_meta(&meta_path, &meta).unwrap();

        let empty_maps = temp_dir("empty_maps");
        let m = open_replay(&log_path, &rules, &empty_maps).unwrap();
        assert_eq!(m.map.hash(), map.hash());
        assert_eq!(m.teams.as_slice(), &[0, 1]);
        assert_eq!(m.rules.hash(), rules.hash());
        assert!(m.map_source.contains("duel_64"));

        let bundle_path = log_path.with_extension("match.json");
        pack_match_file(&log_path, &meta_path, &bundle_path).unwrap();
        let moved_bundle = temp_dir("moved").join("copy.match.json");
        std::fs::copy(&bundle_path, &moved_bundle).unwrap();
        let m2 = open_replay(&moved_bundle, &rules, &empty_maps).unwrap();
        assert_eq!(m2.map.hash(), map.hash());
        assert_eq!(m2.log.tick_records().len(), 3);

        let legacy_dir = temp_dir("legacy");
        let legacy_log = legacy_dir.join("legacy.ndjson");
        std::fs::copy(&log_path, &legacy_log).unwrap();
        let m3 = open_replay(&legacy_log, &rules, &repo_root().join("data/maps")).unwrap();
        assert_eq!(m3.map.hash(), map.hash());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&empty_maps);
        let _ = std::fs::remove_dir_all(&legacy_dir);
        let _ = std::fs::remove_dir_all(moved_bundle.parent().unwrap());
    }

    #[test]
    fn open_replay_rejects_version_mismatch_missing_map_and_bad_meta() {
        let dir = temp_dir("reject");
        let (map, rules) = duel();
        let (log_path, _) = write_short_log(&dir, &map, &rules, None, 3);

        // 修改日志头 engine_version（头部无 crc，可直接改文本）。
        let text = std::fs::read_to_string(&log_path).unwrap();
        let fake_version = text.replacen(
            &format!("\"engine_version\":\"{}\"", crate::ENGINE_VERSION),
            "\"engine_version\":\"0.0.0\"",
            1,
        );
        assert_ne!(text, fake_version);
        let fake_log = dir.join("fakever.ndjson");
        std::fs::write(&fake_log, fake_version).unwrap();
        match open_replay(&fake_log, &rules, &dir) {
            Err(ReplayError::Version { field, .. }) => assert_eq!(field, "engine_version"),
            other => panic!("expected engine_version mismatch, got {other:?}"),
        }

        // 规则表不符。
        let empty_maps = temp_dir("empty_maps");
        match open_replay(&log_path, &m0_rules(), &empty_maps) {
            Err(ReplayError::Version { field, .. }) => assert_eq!(field, "ruleset_hash"),
            other => panic!("expected ruleset_hash mismatch, got {other:?}"),
        }
        // 无旁车且找不到地图。
        match open_replay(&log_path, &rules, &empty_maps) {
            Err(ReplayError::MapMissing(h)) => assert_eq!(h, map.hash()),
            other => panic!("expected MapMissing, got {other:?}"),
        }
        // 旁车地图哈希不符。
        let other_map = load_data(&repo_root().join("data/maps/field_96.toml"))
            .unwrap()
            .0;
        let wrong_meta = ReplayMeta::new(
            "data/maps/field_96.toml".to_string(),
            other_map.to_toml("field_96"),
            1,
        );
        write_replay_meta(&log_path.with_extension("replay.json"), &wrong_meta).unwrap();
        assert!(matches!(
            open_replay(&log_path, &rules, &empty_maps),
            Err(ReplayError::MapHashMismatch)
        ));

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&empty_maps);
    }

    fn open_test_match(tag: &str, resign_at: Option<u64>, ticks: u64) -> (PathBuf, ReplayMatch, MapData, Ruleset) {
        let dir = temp_dir(tag);
        let (map, rules) = duel();
        let (log_path, _) = write_short_log(&dir, &map, &rules, resign_at, ticks);
        let meta = sidecar_for(&map);
        write_replay_meta(&log_path.with_extension("replay.json"), &meta).unwrap();
        let m = open_replay(&log_path, &rules, &dir).unwrap();
        (dir, m, map, rules)
    }

    #[test]
    fn replay_player_step_seek_and_end_state_match_replay() {
        let (dir, m, map, rules) = open_test_match("player_end", Some(0), 5);
        let total = m.log.tick_records().len() as u64;
        let expected = replay(
            &m.log,
            &EngineConfig { tick_hz: rules.tick_hz, ..Default::default() },
            &map,
            &rules,
        )
        .unwrap()
        .end_state;
        assert!(expected.is_some(), "resign 日志必须有终局");

        let mut p = ReplayPlayer::new(m).unwrap();
        assert_eq!(p.pos(), 0);
        assert_eq!(p.total_ticks(), total);
        assert!(p.end_state().is_none());
        assert!(!p.interrupted());
        while p.step_forward().unwrap() {}
        assert_eq!(p.pos(), total);
        assert_eq!(p.end_state().cloned(), expected);
        assert!(!p.interrupted());
        assert_eq!(p.step_forward().unwrap(), false);

        p.seek(0).unwrap();
        assert_eq!(p.pos(), 0);
        assert!(p.end_state().is_none());
        p.seek(total + 99).unwrap();
        assert_eq!(p.pos(), total);
        assert_eq!(p.end_state().cloned(), expected);
        assert!(!p.interrupted());
        p.seek(total - 1).unwrap();
        assert_eq!(p.pos(), total - 1);
        p.seek(1).unwrap();
        assert_eq!(p.pos(), 1);
        assert_eq!(p.end_state().cloned(), expected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replay_player_observes_as_spectator_and_detects_interrupted() {
        let (dir, m, _map, _rules) = open_test_match("player_int", None, 3);
        let mut p = ReplayPlayer::new(m).unwrap();
        p.seek(p.total_ticks()).unwrap();
        assert!(p.interrupted());
        let obs = p.observation();
        let owners: BTreeSet<u8> = obs.entities.iter().map(|e| e.owner).collect();
        assert!(owners.contains(&0) && owners.contains(&1), "旁观应看到双方实体: {owners:?}");
        let full = p.observation_full_ore();
        assert_eq!(full.tick, obs.tick);
        // 未 seek 到末尾时不算「中断」。
        p.seek(0).unwrap();
        assert!(!p.interrupted());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replay_player_detects_ledger_mismatch() {
        let (dir, m, _map, _rules) = open_test_match("player_bad", None, 3);
        let mut p = ReplayPlayer::new(m).unwrap();
        // 同一 tick 放两条同 seq 指令：第二条 submit 被拒 → 账本不可复现。
        for _ in 0..2 {
            p.ticks[0].applied.push(PlayerCommand {
                player: 0,
                seq: 1,
                tick: 0,
                kind: CommandKind::Stop { units: vec![] },
            });
        }
        assert!(matches!(
            p.step_forward(),
            Err(ReplayError::Log(LogError::ChecksumMismatch))
        ));
        assert!(p.is_poisoned(), "账本不符后播放器应中止");
        // 中止后重复 step 直接拒绝（不再在已前进一步的引擎上重放同一 tick）。
        assert!(matches!(
            p.step_forward(),
            Err(ReplayError::Log(LogError::ChecksumMismatch))
        ));
        assert_eq!(p.pos(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
