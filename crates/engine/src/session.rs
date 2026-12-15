//! 会话边界：席位会话（角色/归属/宽限）+ 观察背压队列。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **会话 = 连接身份**：连接经 [`protocol::verify_handshake`] 逐字段校验后，
//!   宿主为该连接挂载 [`Session`]（[`Engine::attach_session`]）。[`Engine::submit`]
//!   逐席位校验（见 [`Session::check_submit`]）：① 会话必须已挂载且与传入一致
//!   （防伪造身份/偷宽限）；② `cmd.player == session.slot`——**A 席位冒用 B 的
//!   `player` 字段一律拒**（B 挂载与否都拒）；③ `role == Player`——**旁观一律拒**。
//!   规则对人手与 Bot **同构**（宽限差异只影响迟到判定，不影响校验规则）。
//! - **宽限按角色取值**（设计明文「Bot 无额外宽限」）：human [`Role::Player`] 10ms
//!   （[`HUMAN_PLAYER_GRACE_MS`]，消化本机 IPC/调度抖动）、Bot [`Role::Player`] 0ms
//!   （[`BOT_PLAYER_GRACE_MS`]，严守截止保公平）、[`Role::Spectator`] 不适用
//!   （不能发指令）。宽限判定在 [`crate::intake`]，入参取自会话
//!   （[`Session::grace_ms`]）——同构规则下唯一按角色区分的口径。
//! - **`seq` 水位不在本模块**：跨 tick 幂等去重在 [`crate::intake`]（Task 4），
//!   Session 只做角色/slot 校验。
//! - **观察背压**（[`ObsQueue`] + [`Engine::push_observation`]）：**宿主侧有界
//!   发送缓冲**（每席位一队列、挂 [`Session::obs_queue`]）——宿主（无头宿主 /
//!   未来 TCP 宿主）每 tick 经 [`Engine::push_observation`] 推帧，满则**淘汰
//!   最旧帧并返回 false**（帧是全量快照，最新帧对消费者价值最高），
//!   **绝不等待慢消费者**——帧可丢、tick 不能等，模拟永不阻塞。
//!   消费侧出队（[`ObsQueue::pop`]）：内存连接 `recv_obs`（bot_sdk）、无头宿主
//!   bot 循环、未来 TCP 宿主发送线程。
//! - 越权提交（`WrongRole`）**不入权威账本**：不入队、不占水位、不记空操作。
//!   `Err(SubmitError::WrongRole)` 即协议违规信号，由宿主处置（计违规/断连）；
//!   不为伪造席位记账，防垃圾帧污染权威日志。

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use protocol::{Observation, PlayerCommand, PlayerId, Role};

use crate::engine::Engine;
use crate::intake::SubmitError;

/// 人类 `Player` 席位宽限（毫秒）：消化本机 IPC/调度抖动（须 ≤ 一个逻辑 tick
/// 的一小部分；20 Hz 下 10ms = 1/5 tick）。只解决抖动丢点，不改变校验规则。
pub const HUMAN_PLAYER_GRACE_MS: u64 = 10;
/// Bot `Player` 席位宽限（毫秒）：0——设计明文「Bot 无额外宽限」（或更严），
/// 避免慢 Bot 拖公平。截止后 +1ms 即 [`crate::intake::DropReason::TooLate`]。
pub const BOT_PLAYER_GRACE_MS: u64 = 0;

/// 观察队列容量：满则淘汰最旧帧并返回 false（背压语义 = 丢帧不等）。4 帧在
/// 20 Hz 下 = 200ms 余量，只需覆盖消费线程的短暂停顿——刻意不放大。
pub const OBS_QUEUE_CAP: usize = 4;

/// 席位会话：连接完成握手校验后挂载到引擎的身份（角色 + 席位 + 角色宽限）。
///
/// [`Engine::submit`] 携带本会话并校验（[`Session::check_submit`]）：已挂载且
/// 一致、`cmd.player == slot`、`role == Player`。`grace_ms` 按角色取值——
/// [`Session::human_player`] 10ms、[`Session::bot_player`] 0ms、
/// [`Session::spectator`] 不适用（不能发指令）。
#[derive(Clone, Debug)]
pub struct Session {
    /// 席位角色：参赛（[`Role::Player`]）或旁观（[`Role::Spectator`]，只读）。
    pub role: Role,
    /// 席位号。指令的 `player` 字段必须等于本值（冒用一律拒）。
    pub slot: PlayerId,
    /// 角色宽限（毫秒）：human 10 / Bot 0，[`Engine::submit`] 的迟到判定用。
    pub grace_ms: u64,
    /// 是否真人席位（人类参赛 = true；Bot 与旁观 = false）。宿主侧调速权限与
    /// realtime 宽限窗口据此区分真人与 Bot。
    pub is_human: bool,
    /// 该席位观察队列句柄（**宿主侧有界发送缓冲**，[`Arc`] 共享）：宿主每 tick
    /// [`Engine::push_observation`] 推帧（满则淘汰最旧帧）、消费侧 [`ObsQueue::pop`]
    /// 出队（内存连接 `recv_obs` / 无头宿主 bot 循环 / 未来 TCP 宿主发送线程）。
    /// 每席位一队列、挂会话侧；同席位 [`Clone`] 共享同一队列。**不参与身份相等**
    /// （见 [`PartialEq`]）：队列是传输句柄，重连换队列不改变会话身份。
    pub obs_queue: Arc<ObsQueue>,
}

/// 身份相等 = 角色 + 席位 + 宽限 + 是否真人（[`Engine::submit`] 的「已挂载且与
/// 传入一致」校验口径）；[`Session::obs_queue`] 是传输句柄，**不参与相等**
/// （克隆共享同一 [`Arc`]，重连换队列不改变会话身份）。
impl PartialEq for Session {
    fn eq(&self, other: &Self) -> bool {
        self.role == other.role
            && self.slot == other.slot
            && self.grace_ms == other.grace_ms
            && self.is_human == other.is_human
    }
}

impl Session {
    /// 人类参赛席位（宽限 [`HUMAN_PLAYER_GRACE_MS`] = 10ms；新建席位观察队列）。
    pub fn human_player(slot: PlayerId) -> Session {
        Session {
            role: Role::Player,
            slot,
            grace_ms: HUMAN_PLAYER_GRACE_MS,
            is_human: true,
            obs_queue: Arc::new(ObsQueue::new()),
        }
    }
    /// Bot 参赛席位（宽限 [`BOT_PLAYER_GRACE_MS`] = 0ms，无额外宽限）。
    /// 官方电脑 AI 与第三方 Bot 同构造、同权限、同宽限（公平性关键）。
    pub fn bot_player(slot: PlayerId) -> Session {
        Session {
            role: Role::Player,
            slot,
            grace_ms: BOT_PLAYER_GRACE_MS,
            is_human: false,
            obs_queue: Arc::new(ObsQueue::new()),
        }
    }
    /// 旁观席位（只读，不能发指令；宽限不适用，恒 0）。
    pub fn spectator(slot: PlayerId) -> Session {
        Session {
            role: Role::Spectator,
            slot,
            grace_ms: 0,
            is_human: false,
            obs_queue: Arc::new(ObsQueue::new()),
        }
    }

    /// 席位校验（Session 只做角色/slot 校验；seq 水位在 [`crate::intake`]）：
    /// ① `role == Player`——旁观一律 [`SubmitError::WrongRole`]；
    /// ② `cmd.player == slot`——A 席位冒用 B 的 `player` 字段一律拒。
    pub(crate) fn check_submit(&self, cmd: &PlayerCommand) -> Result<(), SubmitError> {
        if self.role != Role::Player {
            return Err(SubmitError::WrongRole);
        }
        if cmd.player != self.slot {
            return Err(SubmitError::WrongRole);
        }
        Ok(())
    }
}

/// 有界观察队列（背压保护，**宿主侧有界发送缓冲**）：宿主侧写
/// （[`Engine::push_observation`]）、消费侧读（[`Self::pop`]——内存连接
/// `recv_obs` / 无头宿主 bot 循环 / TCP 宿主发送线程）。内部
/// `Mutex<VecDeque>` 环形缓冲，容量 [`OBS_QUEUE_CAP`]——锁只护 O(1) 队列操作，
/// 与消费者速度无关。满则淘汰最旧帧（帧为全量快照，最新帧价值最高）。
/// 挂席位 [`Session::obs_queue`]（每席位一队列）。
#[derive(Debug)]
pub struct ObsQueue {
    buf: Mutex<VecDeque<Observation>>,
    /// PF7：push 后唤醒等待中的发送线程（替代 1ms 轮询）。
    cv: Condvar,
}

impl ObsQueue {
    /// 空队列（容量 [`OBS_QUEUE_CAP`]）。
    pub fn new() -> ObsQueue {
        ObsQueue {
            buf: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
        }
    }

    /// 入队一帧（宿主生产路径）：队列满则淘汰最旧帧；返回是否未发生淘汰。
    pub fn push(&self, obs: Observation) -> bool {
        let mut buf = self
            .buf
            .lock()
            .expect("ObsQueue 锁中毒（持有者 panic），按 bug 处理");
        let dropped = buf.len() >= OBS_QUEUE_CAP;
        if dropped {
            buf.pop_front();
        }
        buf.push_back(obs);
        self.cv.notify_one();
        !dropped
    }

    /// 等待取一帧（PF7）：队列空则阻塞至多 `timeout`，被 push 唤醒即返回。
    /// 超时且仍空返回 `None`（调用方据此检查 shutdown）。
    pub fn wait_pop(&self, timeout: Duration) -> Option<Observation> {
        let mut buf = self
            .buf
            .lock()
            .expect("ObsQueue 锁中毒（持有者 panic），按 bug 处理");
        if let Some(obs) = buf.pop_front() {
            return Some(obs);
        }
        let (mut buf, _) = self
            .cv
            .wait_timeout(buf, timeout)
            .expect("ObsQueue 锁中毒（持有者 panic），按 bug 处理");
        buf.pop_front()
    }

    /// 取最旧一帧（FIFO）；队列空返回 `None`。非阻塞。
    pub fn pop(&self) -> Option<Observation> {
        self.buf
            .lock()
            .expect("ObsQueue 锁中毒（持有者 panic），按 bug 处理")
            .pop_front()
    }

    /// 当前缓冲帧数（≤ [`OBS_QUEUE_CAP`]）。
    pub fn len(&self) -> usize {
        self.buf
            .lock()
            .expect("ObsQueue 锁中毒（持有者 panic），按 bug 处理")
            .len()
    }

    /// 队列是否已空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 终局帧入队（**不被背压丢弃**）：队列满时淘汰最旧帧再追加，
    /// 保证最后一条（携带 `EndState`）一定进入发送路径。仅宿主收尾使用。
    pub fn push_final(&self, obs: Observation) {
        let mut buf = self
            .buf
            .lock()
            .expect("ObsQueue 锁中毒（持有者 panic），按 bug 处理");
        while buf.len() >= OBS_QUEUE_CAP {
            buf.pop_front();
        }
        buf.push_back(obs);
        self.cv.notify_one();
    }
}

impl Default for ObsQueue {
    fn default() -> ObsQueue {
        ObsQueue::new()
    }
}

impl Engine {
    /// 挂载席位会话（连接完成 [`protocol::verify_handshake`] 后由宿主调用）。
    /// 同席位重复挂载 = 覆盖（重连语义）。
    pub fn attach_session(&mut self, session: Session) {
        self.sessions.insert(session.slot, session);
    }

    /// 观察背压：把一帧观察写入该席位的有界队列 [`ObsQueue`]（宿主侧生产入口：
    /// 无头宿主 [`crate::host::run_headless`] 与 TCP 宿主每 tick 推帧；消费方
    /// 见 [`ObsQueue`]）。队列满则**淘汰最旧帧**再追加，绝不等待慢消费者——
    /// **模拟永不阻塞**（帧可丢、tick 不能等）。帧为全量快照，最新帧对消费者
    /// 价值最高；将来启用增量帧时，淘汰后下一帧必须强制全量。返回值语义 =
    /// 「未发生淘汰」（true = 未淘汰，false = 淘汰了最旧帧）。`&self`：观察写入
    /// 不进引擎可变状态。
    pub fn push_observation(&self, q: &ObsQueue, obs: Observation) -> bool {
        q.push(obs)
    }

    /// 终局帧推送（宿主收尾专用）：与 [`Self::push_observation`] 同为非阻塞
    /// 写，但**满则淘汰最旧帧**（[`ObsQueue::push_final`]）——终局 `EndState`
    /// 绝不被背压丢帧吞掉。终局后世界不再推进，淘汰旧帧无语义损失。
    pub fn push_final_observation(&self, q: &ObsQueue, obs: Observation) {
        q.push_final(obs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::EconomySummary;

    fn obs(tick: u64) -> Observation {
        Observation {
            tick,
            you: 0,
            entities: vec![],
            economy: EconomySummary {
                funds: 0,
                power_supply: 0,
                power_demand: 0,
            },
            production: vec![],
            pending_placement: vec![],
            ore: vec![],
            ore_tick: tick,
            spectator_economy: None,
            end_state: None,
            delta: None,
            allies: Vec::new(),
            alive_players: Vec::new(),
            eliminated: Vec::new(),
        }
    }

    /// PF7：发送线程阻塞在条件变量等待时，push 一帧须在 50ms 内将其唤醒。
    #[test]
    fn test_obs_queue_condvar_wakes_writer() {
        use std::sync::mpsc;
        use std::time::Instant;
        let q = Arc::new(ObsQueue::new());
        let (tx, rx) = mpsc::channel();
        let q2 = q.clone();
        let handle = std::thread::spawn(move || {
            let got = q2.wait_pop(Duration::from_secs(1));
            let _ = tx.send(got);
        });
        std::thread::sleep(Duration::from_millis(10));
        let start = Instant::now();
        q.push(obs(7));
        let got = rx
            .recv_timeout(Duration::from_millis(50))
            .expect("push 后发送线程须在 50ms 内被唤醒");
        assert!(start.elapsed() < Duration::from_millis(50), "唤醒耗时 {:?}", start.elapsed());
        assert_eq!(got.expect("应取到帧").tick, 7);
        handle.join().expect("等待线程");
    }

    /// H6：普通观察帧队列满时也淘汰最旧帧（帧为全量快照，最新帧价值最高）。
    #[test]
    fn test_obs_queue_drops_oldest_when_full() {
        use crate::engine::{Engine, EngineConfig};
        use crate::host::{m0_map, m0_rules};
        let engine = Engine::new(EngineConfig::default(), 1, m0_map(), m0_rules()).expect("引擎");
        let q = ObsQueue::new();
        for tick in 0..=5u64 {
            let ok = engine.push_observation(&q, obs(tick));
            assert_eq!(
                ok,
                tick < OBS_QUEUE_CAP as u64,
                "前 4 次入队 true，后 2 次淘汰旧帧返回 false"
            );
        }
        assert_eq!(q.len(), OBS_QUEUE_CAP);
        let mut ticks = Vec::new();
        while let Some(o) = q.pop() {
            ticks.push(o.tick);
        }
        assert_eq!(ticks, vec![2, 3, 4, 5], "满则淘汰最旧帧，保留最新 4 帧");
    }

    /// 终局帧与普通帧同口径淘汰最旧：`push_final` 满时淘汰最旧帧，最后一条一定入队。
    #[test]
    fn test_push_final_evicts_oldest_not_dropped() {
        let q = ObsQueue::new();
        for tick in 0..OBS_QUEUE_CAP as u64 {
            q.push_final(obs(tick));
        }
        assert_eq!(q.len(), OBS_QUEUE_CAP);
        q.push_final(obs(99));
        assert_eq!(q.len(), OBS_QUEUE_CAP, "终局帧不扩容、不越界");
        let mut ticks = Vec::new();
        while let Some(o) = q.pop() {
            ticks.push(o.tick);
        }
        assert_eq!(ticks, vec![1, 2, 3, 99], "淘汰最旧帧，终局帧保留在队尾");
    }
}
