//! tick 循环：⓪ 电力结算 → ① 指令应用 → ② 模拟步进 → ③ 终局评估（顺序写死，勿改）。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **N = 1**：`submit` 只入队（[`crate::intake`]），[`Engine::step`] 开头把
//!   「已生效 tick」（`tick_to_apply == world.tick`）的批次按 `player_id` → `seq`
//!   升序生效——指令顺序绝不依赖网络到达序。
//! - **生效上限 `cmd_cap_per_tick`，规范序丢更大 `seq`**：应用阶段每席位按
//!   `seq` 升序取最小 N 条生效，超出记空操作（`OverCap`）；`submit` 另设硬内存
//!   护栏 [`crate::intake`] 的 `ADMIT_HARD_CAP`（2048 条/tick/席位，被拒提交也
//!   计数，先到先拒）——超过硬护栏属违约洪泛，以权威日志为准。
//! - **空操作记录有界**（[`crate::intake::NO_OP_RECORD_CAP`]）：超出后停止记录并
//!   累计 [`Engine::no_ops_truncated`]——拒绝洪泛不得无界增长日志/内存。
//! - **`seq` 水位**：发送方严格递增；引擎水位只前进，`seq ≤` 水位的跨 tick 重传
//!   幂等丢弃（`DuplicateSeq`）。
//! - `step()` 顺序写死：⓪ 电力结算（start-of-tick 实体集合）→ ① 应用排队指令
//!   → ② 模拟步进（战斗结算 [`crate::combat::tick_combat`]（**先于**移动：① 设的
//!   攻击目标同 tick 起追击/开火）+ 移动积分 [`crate::move_::step_movement`] +
//!   矿车自动采集 [`crate::economy::mining::tick_miners`] +
//!   生产队列 [`crate::economy::production::tick_production`]（队列速度取 ⓪ 的
//!   [`PowerState`]）+ 推进 tick 计数与 RNG）→ ③ 终局评估（唯一评估点：tick 末
//!   稳定状态）。**⓪ 先于 ①② 是结构性事实**：放置（① 生效）/建成（② 生效）都在
//!   结算之后，天然自**下一 tick** 的 ⓪ 起计入供需（不追补）——设计「供需每 tick
//!   在模拟步进前结算一次，基于该 tick 开始时的实体集合」的机械保证。
//! - **每 tick 归档一条 [`TickRecord`]**（按生效 tick）：实际应用的指令序列 +
//!   空操作占位。Task 5 指令日志直接复用，回放只看日志。
//! - **逻辑时钟**由宿主注入（[`Engine::inject_now]`），引擎自身绝不读墙钟——
//!   测试与生产同路径，可复现。
//! - 定点溢出「debug 断言」语义落点：`step()` 结束时在执行算术的同一线程断言
//!   `protocol::take_overflow_event() == false`（debug 构建 panic，release 记警告）。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use protocol::{CommandKind, EntityId, PlayerCommand, PlayerId, MAX_SEATS};

use crate::economy::power::{settle_power, PowerState};
use crate::intake::{self, NoOpRecord, PendingMap};
use crate::map::{validate_map, MapData, MapError};
use crate::move_::MoveCache;
use crate::rng::RngState;
use crate::ruleset::Ruleset;
use crate::session::Session;
use crate::teams::{TeamAssignment, TeamError};
use crate::state::{PlayerState, WorldState};
use crate::verdict::{self, EndState, PlayerResult};

/// 引擎配置。默认值为协议常量：20 Hz、256 条/tick/席位、软超时 24000 tick。
/// **`tick_hz` 必须等于 [`crate::ruleset::Ruleset::tick_hz`]**（时基单真源；
/// 不一致 [`InitError::InvalidConfig`] 拒绝开局）。协议 scale 常量
/// （`COORD_SCALE`/`HP_SCALE`/`MONEY_SCALE`）在 v1 **冻结**——变更即规则破坏性
/// 变更，须同步升协议版本 / 换算表版本 / `ruleset_hash`。
/// **宽限不入引擎配置**——按席位角色取值（决议：human [`crate::session::HUMAN_PLAYER_GRACE_MS`] = 10ms、
/// Bot [`crate::session::BOT_PLAYER_GRACE_MS`] = 0ms，见 [`crate::session`]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineConfig {
    pub tick_hz: u32,
    pub cmd_cap_per_tick: u32,
    pub soft_timeout_ticks: u64,
    /// PF6：是否在内存保留整局 `applied_log`（`true` = 测试/回放校验全量；
    /// 宿主路径传 `false`，只保留最后一条）。非权威状态，不进哈希。
    pub keep_applied_log: bool,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            tick_hz: 20,
            cmd_cap_per_tick: 256,
            soft_timeout_ticks: 24_000,
            keep_applied_log: true,
        }
    }
}

/// 引擎构造失败（**拒绝开局**，不是警告）。
#[derive(Debug, Clone, PartialEq)]
pub enum InitError {
    /// 配置非法（如 `tick_hz == 0`：逻辑步长未定义）。
    InvalidConfig(&'static str),
    /// 地图校验失败（[`validate_map`]；地图/规则表不自洽一律拒开局）。
    Map(MapError),
    /// 队伍映射非法（长度与席位数不符等）。
    InvalidTeams(TeamError),
}

impl fmt::Display for InitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InitError::InvalidConfig(what) => write!(f, "引擎配置非法: {what}"),
            InitError::Map(e) => write!(f, "地图校验失败（拒绝开局）: {e}"),
            InitError::InvalidTeams(e) => write!(f, "队伍配置非法: {e}"),
        }
    }
}

impl std::error::Error for InitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            InitError::Map(e) => Some(e),
            _ => None,
        }
    }
}

/// 一个 tick 的指令应用记录（挂**生效 tick**，不记到达墙钟）。
/// Task 5 指令日志按 tick 逐条落盘整条记录：[`Self::applied`]（生效指令）+
/// [`Self::no_ops`]（显式空操作，含丢弃原因）+ [`Self::disconnected`]（离场事件）
/// ——日志是对局完整权威记录。
#[derive(Clone, Debug, PartialEq)]
pub struct TickRecord {
    pub tick: u64,
    /// 实际生效的指令序列（`player_id` 升序 → 席位内 `seq` 升序）。
    /// **`applied` = 注入世界的指令（含语义空转），非成功断言**（裁定）：
    /// 语义失败（资金不足/地形非法/生产前置等）也按规范序在此留痕（效果为空），
    /// 回放按同序重执行、同世界下同结果——确定性不受损。
    pub applied: Vec<PlayerCommand>,
    /// 同 tick 被丢弃的指令占位（空操作，按 `(player, seq)` 规范序）。
    pub no_ops: Vec<NoOpRecord>,
    /// **离场事件**（设计：「离场事件必须进指令日志/事件流，回放可见」）：
    /// 本 tick 账本内生效的席位断开/崩溃（[`Engine::mark_disconnected`] 上报、
    /// 席位号升序、每席位只记首次）。回放读回重建败因集合 → 终局 `EndState`
    /// 与原局一致。E8：败因集合本身经 [`crate::hash::hash_state_with_verdict`]
    /// 进引擎状态哈希（决策未来演进）；本字段只是当 tick 日志事件。
    pub disconnected: Vec<PlayerId>,
}

/// 权威引擎：唯一写世界的确定性模拟。
pub struct Engine {
    world: WorldState,
    /// 静态地图定义（[`MapState`] 的地形真源；放置/部署地形校验
    /// （[`crate::map::can_place`]）在指令应用阶段消费）。**非权威状态**
    ///（静态定义不随对局变化、不入状态哈希）。
    map_data: MapData,
    cfg: EngineConfig,
    /// 规则集（Task 8 起被电力/生产/战斗消费；权威数值经 ruleset_hash 对外承诺）。
    rules: Ruleset,
    /// 待生效指令：键 `(tick_to_apply, player, seq)`，自然序即应用序。
    pending: PendingMap,
    /// 每席位 `seq` 水位（只前进）：`seq ≤` 水位的跨 tick 重传幂等丢弃。
    seq_watermark: intake::SeqWatermark,
    /// 已挂载席位会话（Task 6）：slot → 会话。未挂载的 slot 提交一律
    /// [`crate::intake::SubmitError::WrongRole`]；挂载入口 [`crate::session`]。
    pub(crate) sessions: BTreeMap<PlayerId, Session>,
    /// 每 tick 应用记录（Task 5 日志按生效 tick 复用）。
    applied_log: Vec<TickRecord>,
    /// submit 期丢弃的空操作，step 时归档进当 tick 的 [`TickRecord`]。
    /// **每 tick 有界**（[`crate::intake::NO_OP_RECORD_CAP`]）：超出后停止记录并
    /// 累计 [`Engine::no_ops_truncated`]——拒绝洪泛不得无界增长日志/内存。
    pending_no_ops: Vec<NoOpRecord>,
    /// 因空操作记录上限被截断的**累计**条数（**非权威状态**，不入日志/哈希；
    /// 供宿主/测试观测违约洪泛规模）。
    no_ops_truncated: u64,
    /// 每 tick 每席位提交尝试计数（含被拒；[`crate::intake::AttemptCounter`]）——
    /// 被拒提交同样计入硬护栏，超限后直接拒收、不再记录。
    admit_attempts: intake::AttemptCounter,
    /// 逻辑时钟（毫秒）。`inject_now` 注入；引擎自身绝不读墙钟。
    now_ms: u64,
    /// 当前 tick 电力结算缓存（⓪ 相位（start-of-tick）派生；`None` = 构造后尚未经历结算）。
    /// **按席位**（`PlayerId` → [`PowerState`]，`BTreeMap` 键序稳定；只含拥有实体的
    /// 席位）、**非权威状态**（决议 4：不落 `WorldState`、不入状态哈希）——权威口径为
    /// 每 tick 步进前重算；消费方（生产 Task 12 / 观察 Task 18）经
    /// [`Engine::power`] 取当 tick 结算值。
    power: Option<BTreeMap<PlayerId, PowerState>>,
    /// 席位败因集合：**投降**（`Resign` 指令在 ① 指令应用阶段置入——随指令日志
    /// 逐 tick 复现，回放确定；「投降指令到达即记录入日志，但败因与其余同场生效」）。
    /// 终局裁决（[`crate::verdict`]）在 ③ 唯一评估点消费。
    resigned: BTreeSet<PlayerId>,
    /// 席位败因集合：**断开/崩溃**（宿主/Session 经 [`Engine::mark_disconnected`]
    /// 上报；离场事件随 [`TickRecord::disconnected`] 入指令日志、回放重建）。
    /// 终局裁决在 ③ 唯一评估点消费。
    disconnected: BTreeSet<PlayerId>,
    /// 待归档离场事件（[`Engine::mark_disconnected`] 上报 → 下一次 `step()` 记入
    /// 该 tick 的 [`TickRecord::disconnected`]，随 `append_tick` 落盘、回放可见）。
    pending_disconnected: Vec<PlayerId>,
    /// 终局裁决缓存（③ 唯一评估点产物，[`Engine::end_state`]）：`Some` 即终局
    /// **冻结**（不重裁、不翻案）；`None` = 对局未终。非权威状态（终局事件属
    /// 日志/事件流，不入 [`WorldState`]、不入状态哈希）。
    end_state: Option<EndState>,
    /// 队伍映射（**比赛配置**，整局固定）：不进 `WorldState`、不入状态哈希；
    /// 经握手/日志头传递，回放按日志头恢复。空映射在构造时按席位数展开成 FFA。
    teams: TeamAssignment,
    /// 多席位移动路径缓存（**派生状态**，不入世界哈希；1v1 不用）。
    move_cache: MoveCache,
    /// 已出局席位（席位 → (出局 tick, 该席个人结果)）。E8 起经
    /// [`crate::hash::hash_state_with_verdict`] 纳入引擎状态哈希（决定 ≥3 席时
    /// 指令是否生效）；不落 `WorldState`；观察/终局/指令闸门消费。
    eliminated: BTreeMap<PlayerId, (u64, PlayerResult)>,
}

impl Engine {
    /// 构造引擎（**开局路径**）：`validate_map` 校验地图/规则表自洽（失败
    /// [`InitError::Map`] **拒绝开局**）→ 由 `map` 建世界初值——矿脉储量
    /// （[`MapData::initial_state`]）、**地图初始实体**（[`MapData::initial_entities`]：
    /// `deploy`/`miner` 初值走 [`crate::deploy::initial_deploy_state`] /
    /// [`crate::economy::mining::initial_miner_state`] 建不变量）与**席位**
    /// （每初始实体 `owner` 建 [`PlayerState`]，资金 = [`Ruleset::starting_funds`]）
    /// ——RNG 播 `seed`、tick 从 0 开始、逻辑时钟 0。
    ///
    /// 回放（[`crate::log::replay`]）同样从本路径起跑：同 `seed` + 同 `map` +
    /// 同 `rules` 必得同一初值世界（确定性 = 种子 + 数据表共同决定）。
    pub fn new(
        cfg: EngineConfig,
        seed: u64,
        map: MapData,
        rules: Ruleset,
    ) -> Result<Engine, InitError> {
        Self::new_with_teams(cfg, seed, map, rules, TeamAssignment::default())
    }

    /// 同 [`Engine::new`]，显式队伍映射（空映射 = 每席一队 FFA）。
    /// 队伍是**比赛配置**：长度必须等于地图建立的席位数（0 席空图除外）。
    pub fn new_with_teams(
        cfg: EngineConfig,
        seed: u64,
        map: MapData,
        rules: Ruleset,
        teams: TeamAssignment,
    ) -> Result<Engine, InitError> {
        validate_map(&map, &rules).map_err(InitError::Map)?;
        let mut world = WorldState {
            tick: 0,
            rng: RngState(seed),
            players: BTreeMap::new(),
            queues: BTreeMap::new(),
            entities: BTreeMap::new(),
            map: map.initial_state(),
            pending_placement: Vec::new(),
            primary_producer: BTreeMap::new(),
            next_entity_id: 0,
        };
        for e in map.initial_entities(&rules) {
            // 席位建立（设计「每方开局拥有基地车（及数据表规定的起始单位/资金）」）。
            world.players.entry(e.owner).or_insert(PlayerState { funds: rules.starting_funds });
            world.entities.insert(e.id, e);
        }
        // id 分配水位：初始实体 id = `initial` 文件内序号，水位取最大 id + 1。
        world.next_entity_id =
            world.entities.keys().next_back().map(|&id| id.saturating_add(1)).unwrap_or(0);
        Self::new_with_world_and_teams(cfg, world, map, rules, teams)
    }

    /// 预置世界构造（FFA 队伍默认）。
    pub fn new_with_world(
        cfg: EngineConfig,
        world: WorldState,
        map: MapData,
        rules: Ruleset,
    ) -> Result<Engine, InitError> {
        Self::new_with_world_and_teams(cfg, world, map, rules, TeamAssignment::default())
    }

    /// 预置世界 + 显式队伍。与 [`Engine::new_with_world`] 同校验；队伍空 = FFA，
    /// 非空时长度必须等于 `world.players.len()`。
    pub fn new_with_world_and_teams(
        cfg: EngineConfig,
        world: WorldState,
        map: MapData,
        rules: Ruleset,
        teams: TeamAssignment,
    ) -> Result<Engine, InitError> {
        if cfg.tick_hz == 0 {
            return Err(InitError::InvalidConfig("tick_hz 必须 > 0"));
        }
        // 时基单真源：`EngineConfig::tick_hz` 与 `Ruleset::tick_hz` 必须一致
        //（协议/握手/日志头均以 rules.tick_hz 为口径；不一致 = 配置错误）。
        if cfg.tick_hz != rules.tick_hz {
            return Err(InitError::InvalidConfig(
                "cfg.tick_hz 必须等于 rules.tick_hz（时基单真源）",
            ));
        }
        // 多席位：上限 5（M0 空图/测试夹具可有 0/1 席）。
        let seats = world.players.len();
        if seats > MAX_SEATS as usize {
            return Err(InitError::InvalidConfig("席位超过上限 5（1 真人 + 4 AI）"));
        }
        let teams = if teams.is_empty() { TeamAssignment::ffa(seats) } else { teams };
        if teams.len() != seats {
            return Err(InitError::InvalidTeams(TeamError::LengthMismatch {
                teams: teams.len(),
                seats,
            }));
        }
        // 2 席以上必须至少 2 队；单队配置没有对手，既不会淘汰也无法超时终局。
        if seats >= 2 {
            let distinct: BTreeSet<PlayerId> = teams.as_slice().iter().copied().collect();
            if distinct.len() < 2 {
                return Err(InitError::InvalidTeams(TeamError::SingleTeam));
            }
        }
        validate_map(&map, &rules).map_err(InitError::Map)?;
        Ok(Engine {
            world,
            map_data: map,
            cfg,
            rules,
            pending: BTreeMap::new(),
            seq_watermark: BTreeMap::new(),
            sessions: BTreeMap::new(),
            applied_log: Vec::new(),
            pending_no_ops: Vec::new(),
            no_ops_truncated: 0,
            admit_attempts: BTreeMap::new(),
            now_ms: 0,
            power: None,
            resigned: BTreeSet::new(),
            disconnected: BTreeSet::new(),
            pending_disconnected: Vec::new(),
            end_state: None,
            teams,
            move_cache: MoveCache::default(),
            eliminated: BTreeMap::new(),
        })
    }

    /// 队伍映射（整局固定；观察/裁决/宿主读取）。
    pub fn teams(&self) -> &TeamAssignment {
        &self.teams
    }

    /// 已出局席位（派生状态；观察/终局/客户端失败判定读取）。
    pub fn eliminated(&self) -> &BTreeMap<PlayerId, (u64, PlayerResult)> {
        &self.eliminated
    }

    /// 提交指令入队（N = 1：不即时生效，下一 `step()` 的应用阶段按序生效）。
    ///
    /// **会话边界（Task 6）**：携带发起连接的席位会话 `session`，校验顺序写死——
    /// ① 会话必须**已挂载且与传入一致**（[`Engine::attach_session`]；防伪造身份
    /// /偷宽限）→ ② 角色/归属（[`crate::session::Session::check_submit`]：
    /// 旁观一律拒、A 席位冒用 B 的 `player` 字段一律拒）→ ③ 走 intake 入队。
    /// ①② 不过一律 [`crate::intake::SubmitError::WrongRole`]：不入队、不占水位、
    /// **不记空操作**（越权属协议违规，`Err` 即信号，由宿主处置——不为伪造席位
    /// 记账，防垃圾帧污染权威日志）。规则对人手与 Bot 同构。
    ///
    /// 入队失败一律丢弃并记空操作：[`crate::intake::SubmitError::TooLate`] /
    /// [`crate::intake::SubmitError::DuplicateSeq`]（同 tick 重复，或 `seq ≤`
    /// 席位水位的跨 tick 重传——幂等丢弃）/
    /// [`crate::intake::SubmitError::OverCap`]（**硬内存护栏拒收**：2048 条/
    /// tick/席位，先到先拒；超过硬护栏属违约洪泛，以权威日志为准）。
    /// 迟到宽限取**会话角色宽限**（human 10ms / Bot 0ms，见 [`crate::session`]）；
    /// `cmd.tick` 只是客户端对齐提示，判定不读它（设计：以引擎入队时刻为准）。
    pub fn submit(
        &mut self,
        session: &Session,
        cmd: PlayerCommand,
    ) -> Result<(), crate::intake::SubmitError> {
        let (player, seq) = (cmd.player, cmd.seq);
        // ①② 会话边界校验（先于 intake：越权不进队列、不占水位）。
        if self.sessions.get(&session.slot) != Some(session) {
            return Err(crate::intake::SubmitError::WrongRole);
        }
        session.check_submit(&cmd)?;
        // ③ 硬护栏：**被拒提交也计数**——同 tick 同席位超限后直接拒收、
        //    不再记录空操作（拒绝洪泛的内存/日志上界）。
        if !intake::note_attempt(&mut self.admit_attempts, self.world.tick, player) {
            return Err(crate::intake::SubmitError::OverCap);
        }
        match intake::admit(
            &mut self.pending,
            &self.seq_watermark,
            &self.cfg,
            self.now_ms,
            self.world.tick,
            session.grace_ms,
            cmd,
        ) {
            Ok(()) => Ok(()),
            Err(reason) => {
                // 空操作记录每 tick 有界：超出后只累计截断计数（不再 push）。
                if self.pending_no_ops.len() < intake::NO_OP_RECORD_CAP {
                    self.pending_no_ops.push(NoOpRecord { player, seq, reason });
                } else {
                    self.no_ops_truncated = self.no_ops_truncated.saturating_add(1);
                }
                Err(reason.into())
            }
        }
    }

    /// 推进一个逻辑 tick。顺序写死：
    /// ⓪ 电力结算（start-of-tick 实体集合）→ ① 应用已生效 tick 的排队指令
    /// （`player_id` → `seq` 升序；生效上限 `cmd_cap_per_tick`，规范序丢更大 `seq`
    /// 记空操作）→ ② 模拟步进（推进 tick 计数与 RNG）→ ③ 终局评估。
    pub fn step(&mut self) {
        // ⓪ 电力结算（Task 11）：每 tick 开头**按席位**结算一次，基于该 tick
        //    开始时的实体集合（⓪ 先于 ①② = 结构性事实：放置/建成都在结算之后
        //    生效，天然下一 tick 的 ⓪ 才计入，不追补）；按 `entity.owner` 归集
        //    （A 的电厂不给 B 供电）、建造中实体不计供需。结果非权威状态
        //    （决议 4：不落 WorldState、不入哈希），缓存于 [`Engine::power`]，
        //    ② 的队列推进消费同一份 ⓪ 结算值（低电调制不看本 tick 内变化）。
        let power = settle_power(&mut self.world, &self.rules);

        // ① 应用已生效指令：顺序由队列键序保证，与到达序无关；
        //    上限裁决同在 drain（规范序丢更大 seq），同时推进每席位 seq 水位。
        //    指令的语义效果由 Task 9-15 在 apply_command 内填充。
        let tick = self.world.tick;
        let (applied, mut no_ops) =
            intake::drain(&mut self.pending, &mut self.seq_watermark, tick, self.cfg.cmd_cap_per_tick);
        // 空操作归档序（与代码一致）：先 drain 期 cap 护栏丢弃（规范序），再追加
        // submit 期丢弃（各自规范序）。E11（审查 B17）：两类**共享**每 tick 上限
        // NO_OP_RECORD_CAP，超出部分停止记录并累计 no_ops_truncated。
        let cap = intake::NO_OP_RECORD_CAP;
        if no_ops.len() > cap {
            let extra = (no_ops.len() - cap) as u64;
            no_ops.truncate(cap);
            self.no_ops_truncated = self.no_ops_truncated.saturating_add(extra);
        }
        let mut submit_no_ops = std::mem::take(&mut self.pending_no_ops);
        submit_no_ops.sort_by_key(|n| (n.player, n.seq));
        let remaining = cap.saturating_sub(no_ops.len());
        if submit_no_ops.len() > remaining {
            let extra = (submit_no_ops.len() - remaining) as u64;
            submit_no_ops.truncate(remaining);
            self.no_ops_truncated = self.no_ops_truncated.saturating_add(extra);
        }
        no_ops.append(&mut submit_no_ops);
        // 旧 tick 的提交尝试计数已不可能再被提交：清理防跨 tick 无界增长。
        intake::prune_attempts(&mut self.admit_attempts, tick.saturating_add(1));
        // 离场事件归档：`mark_disconnected` 上报（两次 step 之间）归入**本 tick**
        // 账本（席位号升序、每席位只记首次——见 mark_disconnected 的 set 守卫），
        // 随 `append_tick` 落盘、回放可见（设计：离场事件必须进指令日志）。
        let mut disconnected = std::mem::take(&mut self.pending_disconnected);
        disconnected.sort_unstable();
        disconnected.dedup();
        for cmd in &applied {
            apply_command(
                &mut self.world,
                &self.map_data,
                &self.rules,
                &self.teams,
                &self.eliminated,
                &mut self.resigned,
                cmd,
            );
        }
        let record = TickRecord { tick, applied, no_ops, disconnected };
        if self.cfg.keep_applied_log {
            self.applied_log.push(record);
        } else {
            // 宿主路径只保留最后一条（整局账本由落盘日志承担，不再内存双份）。
            self.applied_log.clear();
            self.applied_log.push(record);
        }

        // ② 模拟步进（Task 15 起含战斗；移动 Task 14、施工驱动 Task 13、生产
        //    Task 12、矿车 Task 10 已接）：tick_combat 战斗结算（射程判定/冷却
        //    节奏/伤害定点结算/死亡处置与引用清理；**先于 step_movement**——
        //    ① 设的攻击目标同 tick 起追击/开火，与 Move 同 tick 起步同口径，
        //    详见 crate::combat 模块契约）；
        //    step_movement 移动积分器推进
        //    （沿 find_path 结果连续推进、到达即停；纯运动学、不读写矿车态——
        //    矿车自动行程由 tick_miners 把 TravelingTo* 的目标格写进 move_target
        //    后在此真实推进；追击移动目标由 tick_combat 逐 tick 重设后在此消费）；
        //    tick_construction 推进部署链施工（每 tick +1，
        //    达 `build_time` 转「建造厂（完成）」——完成的建筑自下一 tick 的 ⓪
        //    计入电力、且 ① 的生产前置从下一 tick 起放行）；
        //    tick_miners 驱动 MineOre 自动闭环（模拟步进阶段，与 ① 指令应用阶段分开；
        //    干预边界入口 apply_miner_order 属 ① 指令应用，见下 apply_command）；
        //    tick_production 推进「席位 × 类别」队列（取 ⓪ 结算值低电调制；完成
        //    出兵创建实体 / 进 pending_placement——实体/放置都在 ⓪ 之后出现，
        //    自下一 tick 的 ⓪ 计入电力）；随后推进 tick 计数与 RNG 一次——每 tick
        //    都动 RNG，空指令局哈希也逐 tick 前进。
        crate::combat::tick_combat_with_teams(&mut self.world, &self.rules, &self.teams);
        if self.world.players.len() > 2 {
            crate::move_::step_movement_with_cache(
                &mut self.world,
                &self.rules,
                &mut self.move_cache,
            );
        } else {
            crate::move_::step_movement(&mut self.world, &self.rules);
        }
        crate::deploy::tick_construction(&mut self.world, &self.rules);
        crate::economy::mining::tick_miners(&mut self.world, &self.rules);
        crate::economy::production::tick_production(&mut self.world, &self.rules, &power);
        // 建筑维修（每 tick 修少量 HP、按修复量扣款；资金不足暂停）。
        crate::economy::repair::tick_repairs(&mut self.world, &self.rules);
        self.power = Some(power);
        let _ = self.world.rng.next();
        self.world.tick += 1;

        // ③ 终局评估（唯一评估点：tick 末稳定状态，设计「### 终局裁决（唯一权威）」）：
        //    所有席位败因（rout / resign / disconnect）在此**齐套**后一次性裁决，
        //    不存在任何抢跑于本评估点的终局；timeout 仅在无任何席位败因且到达
        //    上限时走计分。裁决结果缓存**冻结**（终局不重裁、不翻案——后续 tick
        //    不改变已定裁决）；裁决逻辑单点在 [`crate::verdict::decision_table`]。
        if self.end_state.is_none() {
            self.end_state = verdict::update(
                &mut self.world,
                &self.rules,
                &self.resigned,
                &self.disconnected,
                self.cfg.soft_timeout_ticks,
                &self.teams,
                &mut self.eliminated,
            );
        }

        // 定点溢出「debug 断言」语义（Task 2 移交）：step() 结束时本线程
        // 溢出事件必须为 false。take 无条件清旗标（release 也清），debug 断言，
        // release 记警告——测试可断言「步进后旗标为 false」。
        let overflowed = protocol::take_overflow_event();
        debug_assert!(!overflowed, "step() 期间定点算术溢出（已饱和兜底，但溢出即口径破坏）");
        if overflowed {
            eprintln!("engine: step() 期间定点算术溢出（release 构建仅告警）");
        }
    }

    /// 权威状态哈希（blake3，覆盖全部权威字段 + E8 败因集合消歧）。
    pub fn state_hash(&self) -> [u8; 32] {
        crate::hash::hash_state_with_verdict(
            &self.world,
            &crate::hash::VerdictView {
                resigned: &self.resigned,
                disconnected: &self.disconnected,
                eliminated: &self.eliminated,
            },
        )
    }

    /// 注入逻辑时钟（毫秒）。测试专用钩子（宿主同用）：引擎自身绝不读墙钟。
    pub fn inject_now(&mut self, ms: u64) {
        self.now_ms = ms;
    }

    /// 只读世界状态（观察/测试/回放校验用）。
    pub fn world(&self) -> &WorldState {
        &self.world
    }

    /// 逐 tick 指令应用记录（Task 5 日志复用）。`keep_applied_log == false`
    /// （宿主配置）时只含最后一条。
    pub fn applied_log(&self) -> &[TickRecord] {
        &self.applied_log
    }

    /// 最近一个 tick 的账本记录（宿主每 tick 落盘用）。
    pub fn last_tick_record(&self) -> Option<&TickRecord> {
        self.applied_log.last()
    }

    /// 因空操作记录上限（[`crate::intake::NO_OP_RECORD_CAP`]）被截断的**累计**
    /// 条数（非权威状态、不入日志/哈希）。拒绝洪泛下日志/内存有界，
    /// 截断规模可由此观测（宿主告警/测试断言用）。
    pub fn no_ops_truncated(&self) -> u64 {
        self.no_ops_truncated
    }

    /// 只读规则集。
    pub fn rules(&self) -> &Ruleset {
        &self.rules
    }

    /// 当前 tick 电力结算缓存（`step()` ⓪ 相位派生；`None` = 构造后尚未结算）。
    ///
    /// **按席位**：`BTreeMap<PlayerId, [`PowerState`]>`（只含拥有实体的席位；
    /// 缺席位 = 无需求 = 充足档）。**非权威状态**（决议 4：`PowerState` 按 tick
    /// 派生、不落 `WorldState`、不入状态哈希）——权威口径 = 每 tick 步进前重算；
    /// 观察（Task 18 经济摘要按席位）与生产（Task 12 低电调制，按本席位值传
    /// `production_speed_permille`）从这里取当 tick 结算值。
    ///
    /// 返回**克隆的快照**（席位数 = 实体所属席位数，量级极小；调用方拿不到
    /// `&mut`，缓存本就是每 tick 被整体重算覆盖）。
    pub fn power(&self) -> Option<BTreeMap<PlayerId, PowerState>> {
        self.power.clone()
    }

    /// 席位**断开/崩溃**上报（宿主/Session 报告离场；设计「离场语义」的入口）。
    ///
    /// 两件事：① 置席位败因集合（**不抢跑裁决**——终局在下一个 ③ 唯一评估点
    /// 与其余败因齐套后一次性判定，离场方最多捞平局、永远不能赢）；② 记离场
    /// 事件入下一 tick 的 [`TickRecord::disconnected`]（随 `append_tick` 落盘，
    /// **回放可见**——「离场事件必须进指令日志/事件流」）。同一席位重复上报
    /// 幂等（set 守卫，只记首次）。上报本身不是评估点。
    /// E8：`disconnected` 集合经 [`crate::hash::hash_state_with_verdict`] 进引擎
    /// 状态哈希（决定未来演进），不再只是非权威日志数据。
    /// ⚠️ 实时局离场落哪个 tick 由墙钟/调度决定（by design：可复现只承诺
    /// 「日志 → 回放」层，落 tick 后以日志为准）——单测只测回放路径。
    pub fn mark_disconnected(&mut self, player: PlayerId) {
        if self.disconnected.insert(player) {
            self.pending_disconnected.push(player);
        }
    }

    /// 终局裁决（③ 唯一评估点产物缓存；[`crate::verdict::EndState`]）。
    ///
    /// `None` = 对局未终；`Some` = 已终局（冻结，不随后续 tick 改变）。每 tick
    /// 模拟步进结束后由 [`crate::verdict::evaluate`] 填充——引擎构造点/指令应用
    /// 中途都**不**裁决（唯一评估点纪律）。
    pub fn end_state(&self) -> Option<&EndState> {
        self.end_state.as_ref()
    }
}

/// 指令应用语义（① 派发单点）：按 [`CommandKind`] 路由到各状态机——
/// 部署链 [`crate::deploy::apply_deploy`] / [`crate::deploy::apply_cancel_deploy`]、
/// 矿车干预边界 [`crate::economy::mining::apply_miner_order`]（必办项② 接线）、
/// 生产 [`crate::economy::production::apply_enqueue`] / [`crate::economy::production::apply_place`]。
/// 应用只发生在 tick 边界（`step()` ①，`player_id` → `seq` 规范序）。
///
/// **归属过滤（实体寻址红线）**：实体类指令只对 `cmd.player` **自己**的实体生效
/// （越权/不存在的 `EntityId` 静默跳过——绝不冒充他人单位，也不为垃圾 id 报错
/// 中断整批）。语义校验失败（资金不足/地形非法/转移表源态不符/生产前置）整体
/// 拒绝、世界不动（[`crate::deploy::CmdError`] 口径）；指令仍按规范序记录在
/// [`TickRecord::applied`]——**`applied` = 注入世界的指令（含语义空转），非成功
/// 断言**（裁定：回放按同序重执行、同世界下同结果，确定性不受损；
/// 「被拒反馈给 Bot」属协议增强后置）。
///
/// 单位类指令（`Move`/`Attack`/`Stop`/`Mine`）对选择集内每个自有实体：先过
/// 干预边界（矿车自动采矿的接管/恢复，非矿车透明），再记
/// [`crate::state::Entity::order`] 当前指令（权威字段、入状态哈希）并按 Task 14/15
/// 接线移动/攻击目标（`Move` 设 [`crate::state::Entity::move_target`]、`Attack` 设
/// [`crate::state::Entity::attack_target`] 交战目标、`Stop` 清移动/攻击目标；
/// `Mine` 的移动目标由干预边界按「恢复自动/指定矿区」写定，矿车不清、非矿车透明清之；
/// 移动消费见 [`crate::move_`]、交战/追击消费见 [`crate::combat::tick_combat`]）。
/// `SetRally` 本任务
/// 无世界效果（出兵点随移动/寻路接线）；`Resign` 置席位败因集合（`resigned`，
/// 终局裁决（[`crate::verdict`]）在 ③ 唯一评估点消费——败因与其余同场生效，
/// 不抢跑）。
fn apply_command(
    world: &mut WorldState,
    map: &MapData,
    rules: &Ruleset,
    teams: &TeamAssignment,
    eliminated: &BTreeMap<PlayerId, (u64, PlayerResult)>,
    resigned: &mut BTreeSet<PlayerId>,
    cmd: &PlayerCommand,
) {
    let player = cmd.player;
    // 指令闸门：≥3 席世界里已出局席位不再生效（2 席出局即终局；实际对局无差异）。
    if world.players.len() > 2 && eliminated.contains_key(&player) {
        return;
    }
    let owns = |world: &WorldState, id: EntityId| {
        world.entities.get(&id).map_or(false, |e| e.owner == player)
    };
    match &cmd.kind {
        k @ (CommandKind::Move { .. }
        | CommandKind::Attack { .. }
        | CommandKind::Stop { .. }
        | CommandKind::Mine { .. }) => {
            // E1（审查 B1）：保序去重 + 归属过滤：长度上界 = 本席位实体数，
            // Bot 无法用重复 id 放大分配/哈希开销。
            let raw: &[EntityId] = match k {
                CommandKind::Move { units, .. }
                | CommandKind::Attack { units, .. }
                | CommandKind::Stop { units }
                | CommandKind::Mine { units, .. } => units,
                _ => unreachable!("本臂只匹配单位类指令"),
            };
            let mut seen = BTreeSet::new();
            let units: Vec<EntityId> = raw
                .iter()
                .copied()
                .filter(|id| seen.insert(*id) && owns(world, *id))
                .collect();
            let summary = crate::state::OrderSummary::from_command(k);
            for id in units {
                // 队伍纪律：攻击指令指向同队目标 → 静默无效（双保险，自动索敌也排除队友）。
                if let CommandKind::Attack { target, .. } = k {
                    if let Some(t) = world.entities.get(target) {
                        // 只拦队友；2 席 1v1 的自伤口径保持旧行为（不改变既有规则）。
                        if t.owner != player && teams.same_team(player, t.owner) {
                            continue;
                        }
                    }
                }
                // E3（审查 B3）：无武器单位（如矿车）忽略 Attack——不改 order、
                // 不清移动目标、不进入交战；与红警一致（框选含矿车右键敌人，矿车不动）。
                if let CommandKind::Attack { .. } = k {
                    let armed = world
                        .entities
                        .get(&id)
                        .and_then(|e| rules.items.get(&e.kind))
                        .is_some_and(|d| d.weapon.is_some());
                    if !armed {
                        continue;
                    }
                }
                // 干预边界（方案 A）：Move/Stop 接管、Mine 恢复/指定矿区。
                let _ = crate::economy::mining::apply_miner_order(world, rules, id, k);
                if let Some(e) = world.entities.get_mut(&id) {
                    // Task 14/15 移动与交战接线：Move 设移动目标（新 leg 清
                    // path_param、积余严格保留）；Attack 设攻击目标（权威字段，
                    // 追击/开火由 tick_combat 逐 tick 驱动、同 tick 起效）；
                    // Stop 清移动与攻击目标。**Mine 不清移动目标**：矿车自动
                    // 行程的 `move_target` 已由 `apply_miner_order` 按语义写定
                    //（恢复自动 = 清、指定矿区 = 设该格），此处若再清会把自动行程
                    // 打断；非矿车对 Mine 透明（沿用旧的清移动目标口径）。
                    match k {
                        CommandKind::Move { to, .. } => {
                            e.move_target = Some(to.clone());
                            e.move_int.path_param = 0;
                            e.attack_target = None;
                            e.auto_attack = false;
                        }
                        CommandKind::Attack { target, .. } => {
                            e.move_target = None;
                            e.move_int.path_param = 0;
                            e.attack_target = Some(*target);
                            // 玩家/有序攻击：允许追击（守备自动索敌则只原地开火）。
                            e.auto_attack = false;
                        }
                        CommandKind::Stop { .. } => {
                            e.move_target = None;
                            e.move_int.path_param = 0;
                            e.attack_target = None;
                            e.auto_attack = false;
                        }
                        CommandKind::Mine { .. } => {
                            if e.miner.is_none() {
                                e.move_target = None;
                                e.move_int.path_param = 0;
                            }
                            e.attack_target = None;
                            e.auto_attack = false;
                        }
                        _ => unreachable!("本臂只匹配单位类指令"),
                    }
                    // 当前指令摘要（权威字段入哈希；E1 起只存 OrderSummary，不存选择集）。
                    e.order = summary.clone();
                }
            }
        }
        CommandKind::Deploy { unit } => {
            if owns(world, *unit) {
                let _ = crate::deploy::apply_deploy(map, world, rules, *unit);
            }
        }
        CommandKind::CancelDeploy { unit } => {
            if owns(world, *unit) {
                let _ = crate::deploy::apply_cancel_deploy(world, rules, *unit);
            }
        }
        CommandKind::Build { item } | CommandKind::Train { item } => {
            let _ = crate::economy::production::apply_enqueue(world, rules, player, *item);
        }
        CommandKind::CancelProduction { category } => {
            let cat = match category {
                protocol::ProductionCategory::Building => crate::ruleset::ItemCategory::Building,
                protocol::ProductionCategory::Infantry => crate::ruleset::ItemCategory::Infantry,
                protocol::ProductionCategory::Vehicle => crate::ruleset::ItemCategory::Vehicle,
                protocol::ProductionCategory::Defense => crate::ruleset::ItemCategory::Defense,
            };
            let _ = crate::economy::production::apply_cancel_production(world, rules, player, cat);
        }
        CommandKind::SetPrimaryProducer { building } => {
            let _ = crate::economy::production::apply_set_primary(world, rules, player, *building);
        }
        CommandKind::Repair { building, on } => {
            let _ = crate::economy::repair::apply_repair(
                world, rules, player, *building, *on,
            );
        }
        CommandKind::Sell { building } => {
            let _ = crate::economy::repair::apply_sell(world, rules, player, *building);
        }
        CommandKind::Place { item, at } => {
            let _ = crate::economy::production::apply_place(
                world,
                map,
                rules,
                player,
                *item,
                at.clone(),
            );
        }
        // SetRally：**协议 v1 未实现**（设计预留出轨点/集结点，见
        // `protocol::CommandKind::SetRally` doc）——收到后无世界效果，不视为违规；
        // M4/debt，勿在 v1 测试中期待其生效。
        // Resign：置席位败因（随指令日志逐 tick 复现；「投降指令到达即记录入日志，
        // 但败因与其余同场生效」——终局只在 ③ 唯一评估点裁决）。
        CommandKind::SetRally { .. } => {}
        // SetSpeed：**宿主**节拍倍速（游戏速度），不是世界状态——引擎只登记 seq，
        // 无世界效果；生效在宿主 pacing（见 `crate::tcp_host`）。
        CommandKind::SetSpeed { .. } => {}
        CommandKind::Resign => {
            resigned.insert(player);
        }
    }
}
