//! 客户端回放控制器：只驱动引擎 `ReplayPlayer` 的时钟与旁观观察帧。

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use engine::{ReplayError, ReplayMatch, ReplayPlayer};
use macroquad::prelude::*;
use protocol::Observation;

use crate::art;
use crate::l10n::{self, Lang};

/// 回放倍速档位（千分比）。
pub const REPLAY_SPEEDS: [u64; 5] = [500, 1000, 2000, 4000, 8000];

/// 进度条 x 坐标 → 目标 tick（clamp 到 `0..=total_ticks`）。
pub fn tick_at_timeline_x(x: f32, timeline: (f32, f32, f32, f32), total_ticks: u64) -> u64 {
    if total_ticks == 0 || timeline.2 <= 0.0 {
        return 0;
    }
    let frac = ((x - timeline.0) / timeline.2).clamp(0.0, 1.0);
    ((frac as f64) * total_ticks as f64).round() as u64
}

/// tick → `mm:ss`（分钟可超过 59）。
pub fn format_tick_time(tick: u64, tick_hz: u32) -> String {
    let secs = if tick_hz == 0 { 0 } else { tick / u64::from(tick_hz) };
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

fn speed_label(permille: u64) -> String {
    if permille % 1000 == 0 {
        format!("{}×", permille / 1000)
    } else {
        format!("{:.1}×", permille as f64 / 1000.0)
    }
}

/// 底部回放控制条几何布局（避开左侧边栏）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlLayout {
    pub bar: (f32, f32, f32, f32),
    pub play: (f32, f32, f32, f32),
    pub slower: (f32, f32, f32, f32),
    pub faster: (f32, f32, f32, f32),
    pub step_back: (f32, f32, f32, f32),
    pub step_fwd: (f32, f32, f32, f32),
    pub exit: (f32, f32, f32, f32),
    pub timeline: (f32, f32, f32, f32),
}

pub fn controls_layout(screen: (f32, f32)) -> ControlLayout {
    let game_x = crate::ui::SIDEBAR_W;
    let avail = (screen.0 - game_x).max(0.0);
    let w = (avail - 24.0).clamp(0.0, 760.0);
    // 窄窗口（游戏区不足 404px）时按比例缩放按钮，避免溢出屏幕。
    let scale = if w >= 380.0 { 1.0 } else { (w / 380.0).max(0.0) };
    let x = game_x + (avail - w) / 2.0;
    let h = 58.0;
    let y = screen.1 - h - 14.0;
    let bar = (x, y, w, h);
    let sw = w.min(380.0);
    let timeline = (x + 12.0 * scale, y + 8.0, (sw - 24.0 * scale).max(0.0), 10.0);
    let by = y + 24.0;
    let bh = 28.0;
    let play = (x + 12.0 * scale, by, 64.0 * scale, bh);
    let step_back = (play.0 + 68.0 * scale, by, 44.0 * scale, bh);
    let step_fwd = (step_back.0 + 48.0 * scale, by, 44.0 * scale, bh);
    let slower = (step_fwd.0 + 52.0 * scale, by, 32.0 * scale, bh);
    let faster = (slower.0 + 36.0 * scale, by, 32.0 * scale, bh);
    let exit = (x + w - (12.0 + 84.0) * scale, by, 84.0 * scale, bh);
    ControlLayout {
        bar,
        play,
        slower,
        faster,
        step_back,
        step_fwd,
        exit,
        timeline,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayControl {
    PlayPause,
    Slower,
    Faster,
    StepBack,
    StepFwd,
    Exit,
    Timeline,
}

fn hit_rect(r: (f32, f32, f32, f32), mouse: (f32, f32)) -> bool {
    mouse.0 >= r.0 && mouse.0 <= r.0 + r.2 && mouse.1 >= r.1 && mouse.1 <= r.1 + r.3
}

/// 鼠标命中回放控制条（按钮优先，其次进度条）。
pub fn hit_control(layout: &ControlLayout, mouse: (f32, f32)) -> Option<ReplayControl> {
    if hit_rect(layout.play, mouse) {
        return Some(ReplayControl::PlayPause);
    }
    if hit_rect(layout.step_back, mouse) {
        return Some(ReplayControl::StepBack);
    }
    if hit_rect(layout.step_fwd, mouse) {
        return Some(ReplayControl::StepFwd);
    }
    if hit_rect(layout.slower, mouse) {
        return Some(ReplayControl::Slower);
    }
    if hit_rect(layout.faster, mouse) {
        return Some(ReplayControl::Faster);
    }
    if hit_rect(layout.exit, mouse) {
        return Some(ReplayControl::Exit);
    }
    if hit_rect(layout.timeline, mouse) {
        return Some(ReplayControl::Timeline);
    }
    None
}

/// 后台线程发布给渲染线程的一帧（旧帧可被新帧覆盖）。
#[derive(Debug)]
pub struct ReplayFrame {
    pub obs: Observation,
    pub seeked: bool,
}

enum WorkerCmd {
    Step(i64),
    Seek(u64),
}

struct SharedState {
    // 控制面（UI 写、worker 读）
    playing: bool,
    speed_permille: u64,
    commands: VecDeque<WorkerCmd>,
    stop: bool,
    // worker 发布给 UI 的状态
    pos: u64,
    end_note_key: Option<&'static str>,
    frame: Option<ReplayFrame>,
    error: Option<String>,
}

fn replay_end_note_key(p: &ReplayPlayer) -> Option<&'static str> {
    if p.pos() < p.total_ticks() || p.end_state().is_some() {
        return None;
    }
    if p.eliminated().is_empty() {
        Some("replay_interrupted")
    } else {
        Some("replay_seat_eliminated")
    }
}

fn tick_interval(speed_permille: u64, tick_hz: u32) -> Duration {
    let denom = (speed_permille.max(1) as f64) * (tick_hz.max(1) as f64);
    Duration::from_secs_f64(1000.0 / denom)
}

fn publish_frame(
    shared: &Arc<(Mutex<SharedState>, Condvar)>,
    p: &ReplayPlayer,
    frame: ReplayFrame,
) {
    let (lock, _cv) = &**shared;
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    g.pos = p.pos();
    g.end_note_key = replay_end_note_key(p);
    g.frame = Some(frame);
}

fn fail_replay(shared: &Arc<(Mutex<SharedState>, Condvar)>, err: String) {
    let (lock, cv) = &**shared;
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    g.error = Some(err);
    g.playing = false;
    cv.notify_all();
}

/// 回放在独立线程按真实时钟推进引擎（与 live 宿主同构），渲染线程只消费观察帧，
/// 避免单 tick 引擎计算卡住渲染帧。
fn replay_worker(mut player: ReplayPlayer, shared: Arc<(Mutex<SharedState>, Condvar)>) {
    enum Action {
        Stop,
        Paused,
        WaitPlaying(Duration),
        Commands(Vec<WorkerCmd>),
        Tick,
    }
    let (lock, cv) = &*shared;
    let hz = player.tick_hz();
    let mut next_deadline = Instant::now();
    let mut last_speed = 0u64;
    let mut last_playing = false;
    loop {
        let action = {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            if g.stop {
                Action::Stop
            } else if !g.commands.is_empty() {
                let cmds: Vec<WorkerCmd> = g.commands.drain(..).collect();
                g.playing = false;
                Action::Commands(cmds)
            } else if !g.playing {
                last_playing = false;
                Action::Paused
            } else {
                let now = Instant::now();
                if !last_playing || g.speed_permille != last_speed {
                    last_playing = true;
                    last_speed = g.speed_permille;
                    next_deadline = now + tick_interval(last_speed, hz);
                }
                if now >= next_deadline {
                    Action::Tick
                } else {
                    Action::WaitPlaying(next_deadline.saturating_duration_since(now))
                }
            }
        };
        match action {
            Action::Stop => break,
            Action::Paused => {
                let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                if !g.stop && g.commands.is_empty() && !g.playing {
                    let g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    drop(g);
                }
            }
            Action::WaitPlaying(dur) => {
                let g = lock.lock().unwrap_or_else(|e| e.into_inner());
                if !g.stop && g.commands.is_empty() && g.playing {
                    let (g, _) = cv.wait_timeout(g, dur).unwrap_or_else(|e| e.into_inner());
                    drop(g);
                }
            }
            Action::Commands(cmds) => {
                last_playing = false;
                for cmd in cmds {
                    let res = match cmd {
                        WorkerCmd::Step(delta) => {
                            let total = player.total_ticks() as i64;
                            let target = (player.pos() as i64 + delta).clamp(0, total) as u64;
                            player.seek(target)
                        }
                        WorkerCmd::Seek(target) => player.seek(target),
                    };
                    match res {
                        Ok(()) => publish_frame(
                            &shared,
                            &player,
                            ReplayFrame {
                                obs: player.observation_full_ore(),
                                seeked: true,
                            },
                        ),
                        Err(e) => {
                            fail_replay(&shared, e.to_string());
                            break;
                        }
                    }
                }
            }
            Action::Tick => {
                match player.step_forward() {
                    Ok(true) => publish_frame(
                        &shared,
                        &player,
                        ReplayFrame {
                            obs: player.observation(),
                            seeked: false,
                        },
                    ),
                    Ok(false) => {
                        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                        g.playing = false;
                    }
                    Err(e) => fail_replay(&shared, e.to_string()),
                }
                next_deadline += tick_interval(last_speed, hz);
                let now = Instant::now();
                if now > next_deadline + Duration::from_millis(500) {
                    next_deadline = now + tick_interval(last_speed, hz);
                }
            }
        }
    }
}

/// 客户端回放控制面：渲染线程只发控制命令/取最新帧，引擎推进在后台线程。
pub struct ReplayUi {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    worker: Option<JoinHandle<()>>,
    speed_idx: usize,
    drag_preview: Option<u64>,
    pending_seek: Option<u64>,
    total_ticks: u64,
    tick_hz: u32,
}

impl ReplayUi {
    pub fn new(m: ReplayMatch) -> Result<ReplayUi, ReplayError> {
        let player = ReplayPlayer::new(m)?;
        let total_ticks = player.total_ticks();
        let tick_hz = player.tick_hz();
        let initial = ReplayFrame {
            obs: player.observation_full_ore(),
            seeked: true,
        };
        let initial_note = replay_end_note_key(&player);
        let shared = Arc::new((
            Mutex::new(SharedState {
                playing: true,
                speed_permille: REPLAY_SPEEDS[1],
                commands: VecDeque::new(),
                stop: false,
                pos: 0,
                end_note_key: initial_note,
                frame: Some(initial),
                error: None,
            }),
            Condvar::new(),
        ));
        let worker_shared = shared.clone();
        let worker = thread::Builder::new()
            .name("replay-sim".to_string())
            .spawn(move || replay_worker(player, worker_shared))
            .map_err(|e| ReplayError::Format(format!("启动回放线程失败: {e}")))?;
        Ok(ReplayUi {
            shared,
            worker: Some(worker),
            speed_idx: 1,
            drag_preview: None,
            pending_seek: None,
            total_ticks,
            tick_hz,
        })
    }

    pub fn total_ticks(&self) -> u64 {
        self.total_ticks
    }

    pub fn pos(&self) -> u64 {
        let g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.pos
    }

    pub fn tick_hz(&self) -> u32 {
        self.tick_hz
    }

    pub fn is_playing(&self) -> bool {
        let g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.playing
    }

    pub fn speed_permille(&self) -> u64 {
        REPLAY_SPEEDS[self.speed_idx]
    }

    pub fn toggle_play(&mut self) {
        let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.playing = !g.playing;
        self.shared.1.notify_all();
    }

    pub fn set_playing(&mut self, on: bool) {
        let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if g.playing != on {
            g.playing = on;
            self.shared.1.notify_all();
        }
    }

    /// 拖动进度条时的预览 tick（只影响显示，不移动引擎；松手后再 seek）。
    pub fn set_drag_preview(&mut self, tick: Option<u64>) {
        self.drag_preview = tick.map(|t| t.min(self.total_ticks));
    }

    pub fn display_pos(&self) -> u64 {
        self.drag_preview
            .or(self.pending_seek)
            .unwrap_or_else(|| self.pos())
    }

    pub fn cycle_speed(&mut self, delta: isize) {
        let last = REPLAY_SPEEDS.len() as isize - 1;
        let idx = (self.speed_idx as isize + delta).clamp(0, last);
        self.speed_idx = idx as usize;
        let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.speed_permille = REPLAY_SPEEDS[self.speed_idx];
        self.shared.1.notify_all();
    }

    /// 单步前进/后退若干 tick（暂停播放；引擎在后台线程执行，立即返回）。
    pub fn step(&mut self, delta: i64) {
        self.pending_seek = None;
        let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.playing = false;
        g.commands.push_back(WorkerCmd::Step(delta));
        self.shared.1.notify_all();
    }

    /// 跳到目标 tick（暂停播放；向后重建由后台线程执行，立即返回）。
    pub fn seek(&mut self, target: u64) {
        let target = target.min(self.total_ticks);
        self.pending_seek = Some(target);
        let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.playing = false;
        g.commands.push_back(WorkerCmd::Seek(target));
        self.shared.1.notify_all();
    }

    /// 取走后台线程最新发布的观察帧（非阻塞；没有新帧返回 `None`）。
    pub fn take_frame(&mut self) -> Option<ReplayFrame> {
        let f = {
            let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            g.frame.take()
        };
        if f.as_ref().is_some_and(|x| x.seeked) {
            self.pending_seek = None;
        }
        f
    }

    /// 取走后台线程报告的回放错误（非阻塞）。
    pub fn take_error(&mut self) -> Option<String> {
        let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.error.take()
    }

    /// 到末尾且无终局时的提示文案 key（有人出局 vs 录制中断）。
    pub fn end_note_key(&self) -> Option<&'static str> {
        let g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.end_note_key
    }
}

impl Drop for ReplayUi {
    fn drop(&mut self) {
        {
            let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            g.stop = true;
            self.shared.1.notify_all();
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

fn c(hex: u32) -> Color {
    art::c(hex)
}

fn draw_button(
    font: Option<&Font>,
    rect: (f32, f32, f32, f32),
    label: &str,
    active: bool,
) {
    let fill = if active { 0x2c3642 } else { 0x161b21 };
    draw_rectangle(rect.0, rect.1, rect.2, rect.3, c(fill));
    draw_rectangle_lines(rect.0, rect.1, rect.2, rect.3, 1.0, c(0x55606e));
    let w = l10n::measure(font, label, 13.0).width;
    l10n::text(
        font,
        label,
        rect.0 + (rect.2 - w) / 2.0,
        rect.1 + rect.3 / 2.0 + 5.0,
        13.0,
        c(0xd8dde2),
    );
}

/// 绘制底部回放控制条（时间、进度条、按钮、倍速与末尾提示）。
pub fn draw_controls(ui: &ReplayUi, layout: &ControlLayout, lang: Lang, font: Option<&Font>) {
    let (bx, by, bw, bh) = layout.bar;
    draw_rectangle(bx, by, bw, bh, Color::new(0.05, 0.07, 0.08, 0.88));
    draw_rectangle_lines(bx, by, bw, bh, 1.0, c(0x46505c));

    let pos = ui.display_pos();
    let total = ui.total_ticks();
    let frac = if total == 0 { 0.0 } else { pos as f32 / total as f32 };
    let (tx, ty, tw, th) = layout.timeline;
    draw_rectangle(tx, ty, tw, th, c(0x242c34));
    draw_rectangle(tx, ty, tw * frac.clamp(0.0, 1.0), th, c(0xd8b23a));
    let thumb_x = tx + tw * frac.clamp(0.0, 1.0);
    draw_rectangle(thumb_x - 2.0, ty - 3.0, 4.0, th + 6.0, c(0xf1e3a0));

    draw_button(font, layout.play, l10n::ui(lang, if ui.is_playing() { "replay_pause" } else { "replay_play" }), ui.is_playing());
    draw_button(font, layout.step_back, l10n::ui(lang, "replay_step_back"), false);
    draw_button(font, layout.step_fwd, l10n::ui(lang, "replay_step_fwd"), false);
    draw_button(font, layout.slower, "-", false);
    draw_button(font, layout.faster, "+", false);
    let spd_x = layout.faster.0 + layout.faster.2 + 8.0;
    l10n::text(font, &speed_label(ui.speed_permille()), spd_x, layout.faster.1 + 19.0, 13.0, c(0xc8d2dc));
    draw_button(font, layout.exit, l10n::ui(lang, "replay_exit"), false);

    let pos_text = format!(
        "{}  {} / {}",
        l10n::fmt_lang(lang, "replay_pos", &[&pos.to_string(), &total.to_string()]),
        format_tick_time(pos, ui.tick_hz()),
        format_tick_time(total, ui.tick_hz()),
    );
    l10n::text(font, &pos_text, bx + 8.0, by - 8.0, 13.0, c(0x9aa6b2));
    if let Some(key) = ui.end_note_key() {
        let note = l10n::ui(lang, key);
        let nw = l10n::measure(font, note, 13.0).width;
        l10n::text(font, note, bx + bw - nw - 8.0, by - 8.0, 13.0, c(0xe0b45a));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::{CommandLog, EngineConfig, Session, TeamAssignment};
    use std::path::PathBuf;

    fn make_test_match() -> (ReplayMatch, PathBuf) {
        let map_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/maps/duel_64.toml");
        let (map, rules) = engine::load_data(&map_path).unwrap();
        let cfg = EngineConfig {
            tick_hz: rules.tick_hz,
            keep_applied_log: false,
            ..Default::default()
        };
        let teams = TeamAssignment::new(vec![0, 1]).unwrap();
        let seed = 7u64;
        let mut engine =
            engine::Engine::new_with_teams(cfg, seed, map.clone(), rules.clone(), teams.clone())
                .unwrap();
        engine.attach_session(Session::bot_player(0));
        engine.attach_session(Session::bot_player(1));
        let meta = engine::game_meta(seed, &cfg, &map, &rules, &teams);
        let dir = std::env::temp_dir().join(format!(
            "client_replay_ui_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("match.ndjson");
        let mut log = CommandLog::create_with_memory(&log_path, &meta).unwrap();
        for _ in 0..5 {
            engine.step();
            log.append_tick(engine.last_tick_record().unwrap()).unwrap();
        }
        log.flush().unwrap();
        let rmeta = engine::ReplayMeta::new(
            "data/maps/duel_64.toml".to_string(),
            map.to_toml("duel_64"),
            1_700_000_000,
        );
        engine::write_replay_meta(&log_path.with_extension("replay.json"), &rmeta).unwrap();
        let empty_maps = dir.join("maps");
        std::fs::create_dir_all(&empty_maps).unwrap();
        let m = engine::open_replay(&log_path, &rules, &empty_maps).unwrap();
        (m, dir)
    }

    fn wait_frame(ui: &mut ReplayUi, timeout: std::time::Duration) -> ReplayFrame {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(f) = ui.take_frame() {
                return f;
            }
            if std::time::Instant::now() >= deadline {
                panic!("等待回放帧超时");
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn replay_ui_advances_with_light_observation_and_controls_preview() {
        let (m, dir) = make_test_match();
        let mut ui = ReplayUi::new(m).unwrap();
        assert_eq!(ui.speed_permille(), 1000, "回放默认 1×");
        let first = ui.take_frame().expect("初始帧应立即可用");
        assert!(first.seeked);
        assert!(!first.obs.ore.is_empty(), "首帧应带全量矿量");
        let first_tick = first.obs.tick;

        ui.cycle_speed(10); // 8×，加快测试等待
        let second = wait_frame(&mut ui, std::time::Duration::from_secs(2));
        assert!(!second.seeked);
        assert!(second.obs.tick > first_tick, "应推进到后续 tick");
        assert!(
            second.obs.ore.is_empty(),
            "普通推进帧不应每 tick 重发全图矿量（应走 observation()）"
        );

        // 暂停后主线程不再收到新帧。
        ui.set_playing(false);
        std::thread::sleep(std::time::Duration::from_millis(30));
        while ui.take_frame().is_some() {}
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(ui.take_frame().is_none(), "暂停后不应继续推进");

        let pos_before = ui.pos();
        assert!(pos_before >= 1);
        ui.set_drag_preview(Some(3));
        assert_eq!(ui.display_pos(), 3);
        assert_eq!(ui.pos(), pos_before, "预览不应真实移动引擎");
        ui.set_drag_preview(None);
        assert_eq!(ui.display_pos(), pos_before);

        // 定位/单步命令必须立即返回（不阻塞渲染线程），结果异步送达。
        let t0 = std::time::Instant::now();
        ui.seek(0);
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(50),
            "seek 不应在渲染线程同步执行: {:?}",
            t0.elapsed()
        );
        let f0 = wait_frame(&mut ui, std::time::Duration::from_secs(2));
        assert!(f0.seeked);
        assert_eq!(f0.obs.tick, first_tick);
        assert_eq!(ui.pos(), 0);

        ui.step(1);
        let f1 = wait_frame(&mut ui, std::time::Duration::from_secs(2));
        assert!(f1.seeked);
        assert_eq!(ui.pos(), 1);

        // 倍速应夹紧在两端，不循环。
        ui.cycle_speed(10);
        assert_eq!(ui.speed_permille(), *REPLAY_SPEEDS.last().unwrap());
        ui.cycle_speed(1);
        assert_eq!(ui.speed_permille(), *REPLAY_SPEEDS.last().unwrap());
        ui.cycle_speed(-10);
        assert_eq!(ui.speed_permille(), REPLAY_SPEEDS[0]);
        ui.cycle_speed(-1);
        assert_eq!(ui.speed_permille(), REPLAY_SPEEDS[0]);

        drop(ui);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn timeline_mapping_and_time_format() {
        let bar = (100.0, 0.0, 200.0, 10.0);
        assert_eq!(tick_at_timeline_x(100.0, bar, 100), 0);
        assert_eq!(tick_at_timeline_x(200.0, bar, 100), 50);
        assert_eq!(tick_at_timeline_x(300.0, bar, 100), 100);
        assert_eq!(tick_at_timeline_x(50.0, bar, 100), 0);
        assert_eq!(tick_at_timeline_x(999.0, bar, 100), 100);
        assert_eq!(tick_at_timeline_x(150.0, bar, 0), 0);

        assert_eq!(format_tick_time(0, 20), "00:00");
        assert_eq!(format_tick_time(20, 20), "00:01");
        assert_eq!(format_tick_time(1234, 20), "01:01");
        assert_eq!(format_tick_time(1, 0), "00:00");
    }

    #[test]
    fn controls_layout_buttons_inside_bar_without_overlap() {
        for screen in [(1280.0, 720.0), (1920.0, 1080.0), (800.0, 600.0), (640.0, 480.0)] {
            let l = controls_layout(screen);
            let (bx, by, bw, bh) = l.bar;
            assert!(bx >= crate::ui::SIDEBAR_W, "bar 不压左侧栏: {bx}");
            assert!(bx + bw <= screen.0);
            assert!(by + bh <= screen.1);
            let rects = [
                ("play", l.play),
                ("slower", l.slower),
                ("faster", l.faster),
                ("step_back", l.step_back),
                ("step_fwd", l.step_fwd),
                ("exit", l.exit),
                ("timeline", l.timeline),
            ];
            for (name, r) in rects {
                assert!(
                    r.0 >= bx && r.1 >= by && r.0 + r.2 <= bx + bw && r.1 + r.3 <= by + bh,
                    "{name} 必须在 bar 内: {r:?} bar={:?}",
                    l.bar
                );
            }
            for i in 0..rects.len() {
                for j in (i + 1)..rects.len() {
                    let (na, a) = rects[i];
                    let (nb, b) = rects[j];
                    let overlap = a.0 < b.0 + b.2
                        && b.0 < a.0 + a.2
                        && a.1 < b.1 + b.3
                        && b.1 < a.1 + a.3;
                    assert!(!overlap, "{na} 与 {nb} 重叠: {a:?} {b:?}");
                }
            }
            let center = |r: (f32, f32, f32, f32)| (r.0 + r.2 / 2.0, r.1 + r.3 / 2.0);
            assert_eq!(hit_control(&l, center(l.play)), Some(ReplayControl::PlayPause));
            assert_eq!(hit_control(&l, center(l.slower)), Some(ReplayControl::Slower));
            assert_eq!(hit_control(&l, center(l.faster)), Some(ReplayControl::Faster));
            assert_eq!(hit_control(&l, center(l.step_back)), Some(ReplayControl::StepBack));
            assert_eq!(hit_control(&l, center(l.step_fwd)), Some(ReplayControl::StepFwd));
            assert_eq!(hit_control(&l, center(l.exit)), Some(ReplayControl::Exit));
            assert_eq!(hit_control(&l, center(l.timeline)), Some(ReplayControl::Timeline));
            assert_eq!(hit_control(&l, (0.0, 0.0)), None);
        }
    }
}
