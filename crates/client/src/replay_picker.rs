//! 回放选择模态：扫描 `out/matches/` 的对局包/原始日志，或粘贴任意路径导入。

use std::path::{Path, PathBuf};

use macroquad::prelude::*;

use crate::art;
use crate::l10n::{self, Lang};

const PANEL: u32 = 0x14181c;
const PANEL_DARK: u32 = 0x0c0e10;
const EDGE: u32 = 0x46505c;
const TEXT: u32 = 0xc8d2dc;
const DIM: u32 = 0x8a97a6;
const ACCENT: u32 = 0xd8b23a;

/// 路径输入最大字符数。
pub const MAX_PATH_INPUT_CHARS: usize = 1024;
const VISIBLE_ROWS: usize = 8;
const ROW_H: f32 = 34.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayKind {
    Bundle,
    Log,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayEntry {
    pub path: PathBuf,
    pub kind: ReplayKind,
    pub name: String,
    pub size: u64,
}

/// 扫描目录：收录 `*.match.json` 与**没有同名对局包**的 `*.ndjson`，按名降序。
pub fn scan_replay_entries(dir: &Path) -> Vec<ReplayEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    paths.sort();
    let mut entries = Vec::new();
    for path in paths {
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let kind = if name.ends_with(".match.json") {
            ReplayKind::Bundle
        } else if name.ends_with(".ndjson") {
            let stem = name.strip_suffix(".ndjson").unwrap_or(name);
            let bundle = path.with_file_name(format!("{stem}.match.json"));
            if bundle.exists() {
                continue;
            }
            ReplayKind::Log
        } else {
            continue;
        };
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let name = name.to_string();
        entries.push(ReplayEntry {
            path,
            kind,
            name,
            size,
        });
    }
    entries.sort_by(|a, b| b.name.cmp(&a.name));
    entries
}

/// 清理路径输入：去控制字符、trim、字符数上限。
pub fn sanitize_path_input(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_PATH_INPUT_CHARS)
        .collect()
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub struct ReplayPicker {
    pub open: bool,
    pub entries: Vec<ReplayEntry>,
    pub scroll: usize,
    pub path_input: String,
}

impl Default for ReplayPicker {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplayPicker {
    pub fn new() -> Self {
        ReplayPicker {
            open: false,
            entries: Vec::new(),
            scroll: 0,
            path_input: String::new(),
        }
    }

    pub fn open_refresh(&mut self, dir: &Path) {
        self.entries = scan_replay_entries(dir);
        self.scroll = 0;
        self.path_input.clear();
        self.open = true;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerAction {
    None,
    Close,
    Open(PathBuf),
}

fn c(hex: u32) -> Color {
    art::c(hex)
}

fn inside(r: (f32, f32, f32, f32), mouse: (f32, f32)) -> bool {
    mouse.0 >= r.0 && mouse.0 <= r.0 + r.2 && mouse.1 >= r.1 && mouse.1 <= r.1 + r.3
}

fn draw_button(
    font: Option<&Font>,
    r: (f32, f32, f32, f32),
    label: &str,
    enabled: bool,
    hover: bool,
) {
    let fill = if !enabled {
        0x161a1e
    } else if hover {
        0x2a323c
    } else {
        0x1c2228
    };
    draw_rectangle(r.0, r.1, r.2, r.3, c(fill));
    draw_rectangle_lines(r.0, r.1, r.2, r.3, 1.0, c(EDGE));
    let tw = l10n::measure(font, label, 14.0).width;
    l10n::text(
        font,
        label,
        r.0 + (r.2 - tw) / 2.0,
        r.1 + r.3 / 2.0 + 5.0,
        14.0,
        c(if enabled { TEXT } else { DIM }),
    );
}

/// 模态尺寸与可见行数：按屏幕高度动态收缩（最多 8 行）。
fn modal_rect(sw: f32, sh: f32) -> (f32, f32, f32, f32, usize) {
    let w = 780.0_f32.min(sw - 40.0);
    let max_h = (sh - 40.0).max(120.0);
    let fixed = 186.0; // 标题 54 + 提示/输入/按钮/下边距 132
    let rows = (((max_h - fixed) / ROW_H).floor() as usize).clamp(1, VISIBLE_ROWS);
    let h = fixed + rows as f32 * ROW_H;
    ((sw - w) / 2.0, (sh - h) / 2.0, w, h, rows)
}

/// 模态这一帧的绘制与输入（独占输入，由菜单循环调用）。
pub fn frame(picker: &mut ReplayPicker, font: Option<&Font>, lang: Lang) -> PickerAction {
    let (sw, sh) = (screen_width(), screen_height());
    let (mx, my) = mouse_position();
    let pressed = is_mouse_button_pressed(MouseButton::Left);
    let (px, py, pw, ph, rows) = modal_rect(sw, sh);
    let mouse = (mx, my);

    // 背景遮罩 + 面板
    draw_rectangle(0.0, 0.0, sw, sh, Color::new(0.0, 0.0, 0.0, 0.55));
    draw_rectangle(px, py, pw, ph, c(PANEL));
    draw_rectangle_lines(px, py, pw, ph, 2.0, c(EDGE));

    let title = l10n::ui(lang, "replay_title");
    l10n::text(font, title, px + 24.0, py + 34.0, 22.0, c(ACCENT));

    let close_r = (px + pw - 46.0, py + 12.0, 32.0, 28.0);
    let close_hover = inside(close_r, mouse);
    draw_button(font, close_r, "×", true, close_hover);
    if pressed && close_hover {
        picker.open = false;
        return PickerAction::Close;
    }
    if is_key_pressed(KeyCode::Escape) {
        picker.open = false;
        return PickerAction::Close;
    }

    // 列表区
    let list_top = py + 54.0;
    let list_h = rows as f32 * ROW_H;
    let list_r = (px + 20.0, list_top, pw - 40.0, list_h);
    draw_rectangle(list_r.0, list_r.1, list_r.2, list_r.3, c(PANEL_DARK));
    draw_rectangle_lines(list_r.0, list_r.1, list_r.2, list_r.3, 1.0, c(0x2a323c));
    if picker.entries.is_empty() {
        l10n::text(
            font,
            l10n::ui(lang, "replay_empty"),
            px + 36.0,
            list_top + 30.0,
            14.0,
            c(DIM),
        );
    } else {
        // 滚轮 / PageUp/PageDown
        let total = picker.entries.len();
        let max_scroll = total.saturating_sub(rows);
        if inside(list_r, mouse) {
            let (_, wy) = mouse_wheel();
            if wy != 0.0 {
                if wy > 0.0 {
                    picker.scroll = picker.scroll.saturating_sub(1);
                } else {
                    picker.scroll = (picker.scroll + 1).min(max_scroll);
                }
            }
        }
        if is_key_pressed(KeyCode::PageUp) {
            picker.scroll = picker.scroll.saturating_sub(rows);
        }
        if is_key_pressed(KeyCode::PageDown) {
            picker.scroll = (picker.scroll + rows).min(max_scroll);
        }
        picker.scroll = picker.scroll.min(max_scroll);
        for (row, entry) in picker
            .entries
            .iter()
            .skip(picker.scroll)
            .take(rows)
            .enumerate()
        {
            let r = (list_r.0 + 6.0, list_top + row as f32 * ROW_H + 2.0, list_r.2 - 12.0, ROW_H - 4.0);
            let hover = inside(r, mouse);
            if hover {
                draw_rectangle(r.0, r.1, r.2, r.3, c(0x222b33));
            }
            let kind_label = l10n::ui(
                lang,
                match entry.kind {
                    ReplayKind::Bundle => "replay_kind_bundle",
                    ReplayKind::Log => "replay_kind_log",
                },
            );
            l10n::text(font, kind_label, r.0 + 8.0, r.1 + 21.0, 12.5, c(ACCENT));
            l10n::text(font, &entry.name, r.0 + 104.0, r.1 + 21.0, 14.0, c(TEXT));
            let size = format_size(entry.size);
            let sw_sz = l10n::measure(font, &size, 12.5).width;
            l10n::text(font, &size, r.0 + r.2 - sw_sz - 8.0, r.1 + 21.0, 12.5, c(DIM));
            if hover && pressed {
                return PickerAction::Open(entry.path.clone());
            }
        }
        if total > rows {
            let info = format!("{}–{} / {}", picker.scroll + 1, (picker.scroll + rows).min(total), total);
            let iw = l10n::measure(font, &info, 12.0).width;
            l10n::text(font, &info, list_r.0 + list_r.2 - iw - 8.0, list_top - 6.0, 12.0, c(DIM));
        }
    }

    // 路径输入区
    let hint_y = list_top + list_h + 26.0;
    l10n::text(font, l10n::ui(lang, "replay_import_hint"), px + 24.0, hint_y, 13.5, c(DIM));
    let input_r = (px + 24.0, hint_y + 12.0, pw - 48.0, 34.0);
    draw_rectangle(input_r.0, input_r.1, input_r.2, input_r.3, c(PANEL_DARK));
    draw_rectangle_lines(input_r.0, input_r.1, input_r.2, input_r.3, 1.5, c(ACCENT));
    let shown = if picker.path_input.is_empty() {
        l10n::ui(lang, "replay_path_placeholder").to_string()
    } else {
        picker.path_input.clone()
    };
    let col = if picker.path_input.is_empty() { DIM } else { TEXT };
    let mut show = shown;
    let m = l10n::measure(font, &show, 14.0);
    if m.width > input_r.2 - 16.0 {
        let chars = show.chars().count().max(1);
        let keep = ((input_r.2 - 16.0) / (m.width / chars as f32)).floor() as usize;
        show = show.chars().skip(chars.saturating_sub(keep)).collect();
    }
    l10n::text(font, &show, input_r.0 + 8.0, input_r.1 + 23.0, 14.0, c(col));

    // 键盘输入（始终聚焦路径框）
    while let Some(ch) = get_char_pressed() {
        if !ch.is_control() && picker.path_input.chars().count() < MAX_PATH_INPUT_CHARS {
            picker.path_input.push(ch);
        }
    }
    if is_key_pressed(KeyCode::Backspace) {
        picker.path_input.pop();
    }
    let paste_key = is_key_down(KeyCode::LeftControl)
        || is_key_down(KeyCode::RightControl)
        || is_key_down(KeyCode::LeftSuper)
        || is_key_down(KeyCode::RightSuper);
    if paste_key && is_key_pressed(KeyCode::V) {
        if let Some(txt) = macroquad::miniquad::window::clipboard_get() {
            picker.path_input = sanitize_path_input(&txt);
        }
    }
    if paste_key && (is_key_pressed(KeyCode::A) || is_key_pressed(KeyCode::U)) {
        picker.path_input.clear();
    }

    let path_clean = sanitize_path_input(&picker.path_input);
    let import_r = (px + pw - 24.0 - 160.0, hint_y + 12.0 + 42.0, 160.0, 34.0);
    let import_hover = inside(import_r, mouse);
    let import_enabled = !path_clean.is_empty();
    draw_button(
        font,
        import_r,
        l10n::ui(lang, "replay_import"),
        import_enabled,
        import_hover,
    );
    if (is_key_pressed(KeyCode::Enter) || (pressed && import_hover && import_enabled))
        && !path_clean.is_empty()
    {
        return PickerAction::Open(PathBuf::from(path_clean));
    }
    PickerAction::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let p = std::env::temp_dir().join(format!(
            "client_replay_picker_{tag}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn scan_replay_entries_prefers_bundle_and_hides_duplicate_ndjson() {
        let dir = temp_dir("scan");
        std::fs::write(dir.join("a.match.json"), b"bundle-a").unwrap();
        std::fs::write(dir.join("a.ndjson"), b"dup-a").unwrap();
        std::fs::write(dir.join("b.ndjson"), b"raw-b").unwrap();
        std::fs::write(dir.join("b.handshake.json"), b"{}").unwrap();
        std::fs::write(dir.join("b.replay.json"), b"{}").unwrap();
        std::fs::write(dir.join("c.match.json"), b"bundle-c-longer").unwrap();
        std::fs::create_dir_all(dir.join("d.match.json")).unwrap();

        let entries = scan_replay_entries(&dir);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["c.match.json", "b.ndjson", "a.match.json"],
            "按文件名降序；有同名对局包的 ndjson 被隐藏"
        );
        assert_eq!(entries[0].kind, ReplayKind::Bundle);
        assert_eq!(entries[0].size, b"bundle-c-longer".len() as u64);
        assert_eq!(entries[1].kind, ReplayKind::Log);
        assert_eq!(entries[1].size, b"raw-b".len() as u64);
        assert_eq!(entries[2].kind, ReplayKind::Bundle);

        assert!(scan_replay_entries(&dir.join("missing")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn picker_modal_fits_window_and_limits_rows() {
        let (px, py, pw, ph, rows) = modal_rect(1280.0, 720.0);
        assert_eq!(rows, VISIBLE_ROWS);
        assert_eq!(rows, 8);
        assert!(px >= 0.0 && py >= 0.0 && px + pw <= 1280.0 && py + ph <= 720.0);

        let (px, py, pw, ph, rows) = modal_rect(1280.0, 400.0);
        assert!(rows < VISIBLE_ROWS && rows >= 1);
        assert!(px >= 0.0 && py >= 0.0 && px + pw <= 1280.0 && py + ph <= 400.0);
    }

    #[test]
    fn sanitize_path_input_strips_controls_and_trims() {
        assert_eq!(
            sanitize_path_input("  /tmp/a.match.json \n\t"),
            "/tmp/a.match.json"
        );
        assert_eq!(sanitize_path_input("/tmp/a\nb\rc"), "/tmp/abc");
        let long = format!("/tmp/{}", "x".repeat(2000));
        let clean = sanitize_path_input(&long);
        assert_eq!(clean.chars().count(), MAX_PATH_INPUT_CHARS);
    }
}
