//! 客户端回放控制器：只驱动引擎 `ReplayPlayer` 的时钟与旁观观察帧。

use engine::{EndState, ReplayError, ReplayMatch, ReplayPlayer};
use macroquad::prelude::*;
use protocol::Observation;

use crate::art;
use crate::l10n::{self, Lang};

/// 回放倍速档位（千分比）。
pub const REPLAY_SPEEDS: [u64; 5] = [500, 1000, 2000, 4000, 8000];

/// 按实时 `dt` 与倍速累计应推进的 tick 数（余数留在 `acc`；不超过 `remaining`）。
pub fn ticks_to_advance(
    acc: &mut f64,
    dt_secs: f64,
    speed_permille: u64,
    tick_hz: u32,
    remaining: u64,
    playing: bool,
) -> u64 {
    if !playing || remaining == 0 {
        return 0;
    }
    let hz = tick_hz.max(1) as f64;
    let rate = (speed_permille.max(1) as f64) * hz / 1000.0;
    *acc += dt_secs.max(0.0) * rate;
    if *acc < 1.0 {
        return 0;
    }
    let mut n = (*acc + 1e-9).floor() as u64;
    if n >= remaining {
        n = remaining;
        *acc = 0.0;
    } else {
        *acc -= n as f64;
        if *acc < 0.0 {
            *acc = 0.0;
        }
    }
    n
}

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

/// 回放时钟/控制状态（引擎推进全部委托 `ReplayPlayer`）。
pub struct ReplayUi {
    player: ReplayPlayer,
    playing: bool,
    speed_idx: usize,
    acc: f64,
    initialized: bool,
    drag_preview: Option<u64>,
}

#[derive(Debug)]
pub enum ReplayStep {
    Unchanged,
    Frame { obs: Observation, seeked: bool },
}

impl ReplayUi {
    pub fn new(m: ReplayMatch) -> Result<ReplayUi, ReplayError> {
        Ok(ReplayUi {
            player: ReplayPlayer::new(m)?,
            playing: true,
            speed_idx: 1,
            acc: 0.0,
            initialized: false,
            drag_preview: None,
        })
    }

    pub fn total_ticks(&self) -> u64 {
        self.player.total_ticks()
    }

    pub fn pos(&self) -> u64 {
        self.player.pos()
    }

    pub fn tick_hz(&self) -> u32 {
        self.player.tick_hz()
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn speed_permille(&self) -> u64 {
        REPLAY_SPEEDS[self.speed_idx]
    }

    pub fn toggle_play(&mut self) {
        self.playing = !self.playing;
    }

    pub fn set_playing(&mut self, on: bool) {
        self.playing = on;
    }

    /// 拖动进度条时的预览 tick（只影响显示，不移动引擎；松手后再 seek）。
    pub fn set_drag_preview(&mut self, tick: Option<u64>) {
        self.drag_preview = tick.map(|t| t.min(self.player.total_ticks()));
    }

    pub fn display_pos(&self) -> u64 {
        self.drag_preview.unwrap_or_else(|| self.player.pos())
    }

    pub fn cycle_speed(&mut self, delta: isize) {
        let last = REPLAY_SPEEDS.len() as isize - 1;
        let idx = (self.speed_idx as isize + delta).clamp(0, last);
        self.speed_idx = idx as usize;
    }

    /// 每帧推进：首次调用返回初始世界帧（seeked=true），之后按播放状态推进。
    pub fn advance(&mut self, dt_secs: f64) -> Result<ReplayStep, ReplayError> {
        if !self.initialized {
            self.initialized = true;
            return Ok(ReplayStep::Frame {
                obs: self.player.observation_full_ore(),
                seeked: true,
            });
        }
        if !self.playing {
            return Ok(ReplayStep::Unchanged);
        }
        let remaining = self.player.total_ticks().saturating_sub(self.player.pos());
        if remaining == 0 {
            self.playing = false;
            return Ok(ReplayStep::Unchanged);
        }
        let speed = self.speed_permille();
        let hz = self.player.tick_hz();
        let n = ticks_to_advance(&mut self.acc, dt_secs, speed, hz, remaining, true);
        if n == 0 {
            return Ok(ReplayStep::Unchanged);
        }
        let target = self.player.pos() + n;
        self.player.seek(target)?;
        if self.player.pos() >= self.player.total_ticks() {
            self.playing = false;
        }
        Ok(ReplayStep::Frame {
            obs: self.player.observation(),
            seeked: false,
        })
    }

    /// 单步前进/后退若干 tick（会暂停播放）。
    pub fn step(&mut self, delta: i64) -> Result<ReplayStep, ReplayError> {
        let total = self.player.total_ticks() as i64;
        let target = (self.player.pos() as i64 + delta).clamp(0, total) as u64;
        self.seek(target)
    }

    /// 跳到目标 tick（暂停播放；向后由引擎重建快进）。
    pub fn seek(&mut self, target: u64) -> Result<ReplayStep, ReplayError> {
        self.playing = false;
        self.acc = 0.0;
        self.initialized = true;
        self.drag_preview = None;
        self.player.seek(target)?;
        Ok(ReplayStep::Frame {
            obs: self.player.observation_full_ore(),
            seeked: true,
        })
    }

    pub fn end_state(&self) -> Option<&EndState> {
        self.player.end_state()
    }

    /// 到末尾且无终局时的提示文案 key（有人出局 vs 录制中断）。
    pub fn end_note_key(&self) -> Option<&'static str> {
        if self.pos() < self.total_ticks() || self.player.end_state().is_some() {
            return None;
        }
        if self.player.eliminated().is_empty() {
            Some("replay_interrupted")
        } else {
            Some("replay_seat_eliminated")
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

    #[test]
    fn replay_ui_advances_with_light_observation_and_controls_preview() {
        let (m, dir) = make_test_match();
        let mut ui = ReplayUi::new(m).unwrap();
        assert_eq!(ui.speed_permille(), 1000, "回放默认 1×");
        let first_tick;
        match ui.advance(0.0).unwrap() {
            ReplayStep::Frame { obs, seeked } => {
                assert!(seeked);
                assert!(!obs.ore.is_empty(), "首帧应带全量矿量");
                first_tick = obs.tick;
            }
            ReplayStep::Unchanged => panic!("首帧必须有观察"),
        }
        match ui.advance(0.05).unwrap() {
            ReplayStep::Frame { obs, seeked } => {
                assert!(!seeked);
                assert!(obs.tick > first_tick, "应推进到后续 tick");
                assert!(
                    obs.ore.is_empty(),
                    "普通推进帧不应每 tick 重发全图矿量（应走 observation()）"
                );
            }
            ReplayStep::Unchanged => panic!("应推进 1 tick"),
        }

        let pos_before = ui.pos();
        assert_eq!(pos_before, 1, "1× 下 0.05s 应推进恰好 1 tick");
        ui.set_playing(false);
        ui.set_drag_preview(Some(3));
        assert_eq!(ui.display_pos(), 3);
        assert_eq!(ui.pos(), pos_before, "预览不应真实移动引擎");
        ui.set_drag_preview(None);
        assert_eq!(ui.display_pos(), pos_before);

        // 倍速应夹紧在两端，不循环。
        ui.cycle_speed(10);
        assert_eq!(ui.speed_permille(), *REPLAY_SPEEDS.last().unwrap());
        ui.cycle_speed(1);
        assert_eq!(ui.speed_permille(), *REPLAY_SPEEDS.last().unwrap());
        ui.cycle_speed(-10);
        assert_eq!(ui.speed_permille(), REPLAY_SPEEDS[0]);
        ui.cycle_speed(-1);
        assert_eq!(ui.speed_permille(), REPLAY_SPEEDS[0]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clock_ticks_to_advance_and_timeline() {
        let mut acc = 0.0;
        assert_eq!(ticks_to_advance(&mut acc, 0.5, 1000, 20, 100, false), 0);
        assert_eq!(ticks_to_advance(&mut acc, 0.1, 1000, 20, 100, true), 2);
        assert!(acc.abs() < 1e-9);
        let mut acc2 = 0.0;
        let mut total = 0;
        total += ticks_to_advance(&mut acc2, 0.03, 1000, 20, 100, true);
        total += ticks_to_advance(&mut acc2, 0.03, 1000, 20, 100, true);
        total += ticks_to_advance(&mut acc2, 0.04, 1000, 20, 100, true);
        assert_eq!(total, 2, "累计余数跨帧应得到 2 tick");
        let mut acc3 = 0.0;
        assert_eq!(ticks_to_advance(&mut acc3, 10.0, 8000, 20, 5, true), 5);
        let mut acc4 = 0.0;
        assert_eq!(ticks_to_advance(&mut acc4, 1.0, 0, 0, 3, true), 0);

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
