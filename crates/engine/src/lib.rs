//! `engine` —— 权威确定性模拟（20 Hz tick、定点状态、指令日志、状态哈希）。
//!
//! 本 crate 建立权威世界状态（[`state`]）、确定性 RNG（[`rng`]）、状态哈希（[`hash`]）、
//! tick 循环 + 指令入队（[`engine`]、[`intake`]）、指令日志/回放（[`log`]）、
//! 会话边界（[`session`]：角色权限、角色宽限、观察背压）与无头宿主装配（[`host`]）
//! 与 TCP 宿主（[`tcp_host`]：进程外 Bot 真实 socket 对战的宿主侧）；
//! 观察过滤（[`observe`]：按 slot 过滤的观察管线 + 经济摘要，官方/第三方 Bot
//! 同一过滤 API，公平性红线）、地图数据表/放置校验（[`map`]）、规则数据表/`ruleset_hash`（[`ruleset`]）、
//! 经济系统（[`economy`]：矿车自动采集、电力结算、生产队列/被毁退款）、
//! 战斗系统（[`combat`]：射程/冷却/伤害定点结算/死亡处置，Task 15）与
//! 终局裁决（[`verdict`]：**唯一权威规则集**——`has_build_means` 击溃谓词 +
//! [`verdict::decision_table::evaluate`] 决策表（rout/resign/disconnect 席位败因
//! 齐套裁决、双败平局、软超时计分），唯一评估点 = `step()` ③ tick 末稳定状态）。

pub mod combat;
pub mod deploy;
pub mod economy;
pub mod engine;
pub mod hash;
pub mod host;
pub mod intake;
pub mod lifecycle;
pub mod log;
pub mod map;
pub mod mapgen;
pub mod move_;
pub mod observe;
pub mod replay;
pub mod rng;
pub mod ruleset;
pub mod session;
pub mod state;
pub mod tcp_host;
pub mod teams;
pub mod verdict;

pub use combat::{apply_damage, damage_after_armor, tick_combat, tick_combat_with_teams};
pub use deploy::{
    advance_construction, apply_cancel_deploy, apply_deploy, complete_construction,
    initial_deploy_state, tick_construction, CmdError,
};
pub use economy::mining::{apply_miner_order, initial_miner_state, tick_miners};
pub use economy::power::{
    power_by_player, production_speed_permille, settle_power, PowerState,
    POWER_SUFFICIENT_PERMILLE, PRODUCTION_SPEED_FLOOR_PERMILLE,
};
pub use economy::production::{
    apply_enqueue, apply_place, apply_set_primary, on_building_destroyed, tick_production,
    MAX_QUEUE_PER_CATEGORY,
};
pub use economy::repair::{apply_repair, apply_sell, tick_repairs};
pub use engine::{Engine, EngineConfig, InitError, TickRecord};
pub use hash::{hash_state, hash_state_with_verdict, VerdictView};
pub use host::{
    game_meta, load_data, m0_map, m0_meta, m0_rules, m0_ruleset_hash, run_headless, HeadlessBot,
    HostError, RunSummary, ENGINE_VERSION, M0_MAP_HASH,
};
pub use intake::{DropReason, NoOpRecord, SubmitError};
pub use lifecycle::remove_entity;
pub use log::{replay, CommandLog, LogError, LogMeta, Replay, LOG_FORMAT};
pub use replay::{
    open_replay, pack_match_file, read_replay_meta, unpack_match_file, write_replay_meta,
    MatchFile, ReplayError, ReplayMatch, ReplayMeta, ReplayPlayer, MATCH_FILE_FORMAT,
    MATCH_FILE_VERSION, REPLAY_META_FORMAT, REPLAY_META_VERSION, REPLAY_VIEWER_SLOT,
};
pub use map::{
    can_place, can_place_ignoring, placement_check, validate_map, InitialEntity, MapData, MapError,
    PlaceError,
};
pub use mapgen::{generate, Layout, MapGenParams, MAPGEN_VERSION};
pub use move_::{cell_at, find_path, step_movement, step_movement_with_cache, MoveCache};
pub use observe::{build_observation, visible, VisionState, ORE_FULL_INTERVAL};
pub use protocol::*;
pub use rng::RngState;
pub use ruleset::{
    BuildMethod, Footprint, ItemCategory, ItemDef, MineOreDef, Ruleset, RulesetError, WeaponDef,
    DEFAULT_ARMOR_PERMILLE, DEFAULT_STARTING_FUNDS, DEFAULT_TICK_HZ,
};
pub use session::{ObsQueue, Session, BOT_PLAYER_GRACE_MS, HUMAN_PLAYER_GRACE_MS, OBS_QUEUE_CAP};
pub use state::{
    DeployState, Entity, MapState, MinerPhase, MinerState, MoveIntegrator, OrderSummary,
    PlayerState, QueueEntry, WorldState,
};
pub use tcp_host::{
    run_tcp_host, run_tcp_host_with_human_slots, run_tcp_host_with_options, HostOptions,
};
pub use teams::{TeamAssignment, TeamError};
pub use verdict::rout::has_build_means;
pub use verdict::{
    describe_end_state, evaluate, result_label, timeout_score, EndState, Outcome, PlayerResult,
    Reason, Verdict,
};
