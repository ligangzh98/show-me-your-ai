//! 本地 AI（LLM）档案：**只负责配置持久化与校验，不含任何游戏逻辑**。
//!
//! # 语义契约（设计 §5.2）
//!
//! - 档案存**用户配置目录**（macOS `~/Library/Application Support/show-me-your-ai/`、
//!   Linux `$XDG_CONFIG_HOME/show-me-your-ai/`、无 HOME 兜底 `./out/`）——永不进仓库。
//! - 写盘 **0600 + 原子写**（同目录 `*.json.tmp` → `rename`）；目录不存在则建（unix 0700）。
//! - 名称去首尾空白后 1–24 个字符、无控制字符、档案内唯一；重名 = 覆盖。
//! - 读取失败/损坏/版本不符 → **空列表 + 警告**，不删除原文件（留给用户排查）。
//! - 档案上限 [`MAX_PROFILES`]；超限拒绝保存且不改动内存状态。

use std::fs;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// 档案数量上限。
pub const MAX_PROFILES: usize = 20;

/// 一份本地 AI 配置（用户可保存多份，开局前从列表里选）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmProfile {
    pub name: String,
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub api_key: String,
    /// 勾选「记住密钥」= 保存这份档案（含密钥）；不勾 = 只在本局临时用。
    #[serde(default)]
    pub remember_key: bool,
    #[serde(default = "default_cadence")]
    pub cadence_secs: u64,
}

fn default_cadence() -> u64 {
    3
}

/// 档案集合（内存视图）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileStore {
    pub profiles: Vec<LlmProfile>,
    pub selected: Option<String>,
}

/// 落盘格式（`version` 门禁；未知版本按「读取失败」处理）。
#[derive(Serialize, Deserialize)]
struct ProfileFile {
    version: u32,
    #[serde(default)]
    selected: Option<String>,
    #[serde(default)]
    profiles: Vec<LlmProfile>,
}

/// 目标平台（路径规则不同；测试用纯函数注入）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Mac,
    Linux,
}

/// 平台路径规则（纯函数，便于单测）。
pub fn profiles_path_for(os: Os, home: &str, xdg: Option<&str>) -> PathBuf {
    match os {
        Os::Mac => PathBuf::from(format!(
            "{home}/Library/Application Support/show-me-your-ai/llm_profiles.json"
        )),
        Os::Linux => {
            let base = xdg
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("{home}/.config"));
            PathBuf::from(format!("{base}/show-me-your-ai/llm_profiles.json"))
        }
    }
}

/// 当前平台 + 环境变量解析出的档案路径。
pub fn profiles_path() -> PathBuf {
    let os = if cfg!(target_os = "macos") {
        Os::Mac
    } else {
        Os::Linux
    };
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() => {
            let xdg = std::env::var("XDG_CONFIG_HOME").ok();
            profiles_path_for(os, &home, xdg.as_deref())
        }
        // 无 HOME（沙箱/异常环境）：退回仓库产物目录。
        _ => PathBuf::from("out/llm_profiles.json"),
    }
}

/// 档案名校验：去空白后 1–24 个字符、无控制字符。
pub fn validate_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("名称不能为空".to_string());
    }
    if name.chars().count() > 24 {
        return Err("名称最多 24 个字符".to_string());
    }
    if name.chars().any(char::is_control) {
        return Err("名称不能包含控制字符".to_string());
    }
    Ok(name.to_string())
}

impl ProfileStore {
    /// 读取档案；文件不存在不算错误（空列表、无警告）。
    pub fn load(path: &Path) -> (Self, Option<String>) {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => return (Self::default(), Some(format!("配置读取失败：{e}"))),
        };
        match serde_json::from_str::<ProfileFile>(&text) {
            Ok(f) if f.version == 1 => (
                ProfileStore { profiles: f.profiles, selected: f.selected },
                None,
            ),
            Ok(f) => (Self::default(), Some(format!("配置版本不支持：{}", f.version))),
            Err(e) => (Self::default(), Some(format!("配置读取失败：{e}"))),
        }
    }

    /// 原子写：`*.json.tmp` → `rename`；unix 下文件 0600、目录 0700。
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败：{e}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
        let file = ProfileFile {
            version: 1,
            selected: self.selected.clone(),
            profiles: self.profiles.clone(),
        };
        let text = serde_json::to_string_pretty(&file).map_err(|e| format!("序列化配置失败：{e}"))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, text).map_err(|e| format!("写配置失败：{e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("设置配置权限失败：{e}"))?;
        }
        fs::rename(&tmp, path).map_err(|e| format!("保存配置失败：{e}"))
    }

    /// 保存/覆盖一份档案（重名覆盖，超上限拒绝）。
    pub fn upsert(&mut self, p: LlmProfile) -> Result<(), String> {
        let name = validate_name(&p.name)?;
        let mut p = p;
        p.name = name;
        if let Some(slot) = self.profiles.iter_mut().find(|x| x.name == p.name) {
            *slot = p;
            return Ok(());
        }
        if self.profiles.len() >= MAX_PROFILES {
            return Err(format!("最多保存 {MAX_PROFILES} 份档案"));
        }
        self.profiles.push(p);
        Ok(())
    }

    /// 删除一份档案；返回是否真的删了。
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.profiles.len();
        self.profiles.retain(|p| p.name != name);
        if self.selected.as_deref() == Some(name) {
            self.selected = self.profiles.first().map(|p| p.name.clone());
        }
        self.profiles.len() != before
    }

    /// 当前选中的档案。
    pub fn selected_profile(&self) -> Option<&LlmProfile> {
        let want = self.selected.as_deref()?;
        self.profiles.iter().find(|p| p.name == want)
    }
}

// ---------------------------------------------------------------------------
// 开局编排（旁观闸门 + 开局看门狗）
// ---------------------------------------------------------------------------

/// 开局看门狗：拉起两个 Bot 后，这么久没看到 `tick >= 1` 的帧就回菜单。
pub const START_WATCHDOG: Duration = Duration::from_secs(20);

/// 开局看门狗判定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchVerdict {
    /// 继续等（或对局已经在跑）。
    Continue,
    /// 超时：两个 Bot 没把对局推起来。
    Timeout,
    /// 子进程提前退出（退出码）。
    ChildExited(i32),
}

/// 纯函数：给定「已等多久 / 是否见到帧 / 子进程是否退出」给出判定。
pub fn watch_verdict(elapsed: Duration, saw_frame: bool, child_exit: Option<i32>) -> WatchVerdict {
    if saw_frame {
        return WatchVerdict::Continue;
    }
    if let Some(code) = child_exit {
        return WatchVerdict::ChildExited(code);
    }
    if elapsed >= START_WATCHDOG {
        return WatchVerdict::Timeout;
    }
    WatchVerdict::Continue
}

/// 替身 Bot 的启动参数（密钥不在这里：走环境变量）。
///
/// **契约**：`main.py` 需要的旗标一个都不能少——漏 `--base-url`/`--model`
/// 会让 Bot 立刻 `exit 2`，表现为「开局 20 秒无帧」。
pub fn llm_bot_argv(
    addr: &str,
    meta: &str,
    map: &str,
    base_url: &str,
    model: &str,
    cadence: u64,
    log: &str,
    mode: &str,
) -> Vec<String> {
    vec![
        "bots/llm_commander/main.py".to_string(),
        "--addr".to_string(),
        addr.to_string(),
        "--slot".to_string(),
        "1".to_string(),
        "--meta".to_string(),
        meta.to_string(),
        "--map".to_string(),
        map.to_string(),
        "--base-url".to_string(),
        base_url.to_string(),
        "--model".to_string(),
        model.to_string(),
        "--cadence".to_string(),
        cadence.to_string(),
        "--log".to_string(),
        log.to_string(),
        "--mode".to_string(),
        mode.to_string(),
    ]
}

/// 取文本最后 `n` 行（用于把子进程日志尾巴塞进错误信息）。
pub fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

/// 检测失败时把 stderr 尾巴并进错误文本（成功报告不动）。
pub fn decorate_check_error(mut report: CheckReport, stderr: &str) -> CheckReport {
    let tail = tail_lines(stderr, 4);
    if !report.ok && !tail.trim().is_empty() {
        let flat: String = tail.chars().take(300).collect::<String>().replace('\n', " | ");
        report.error = if report.error.is_empty() {
            format!("检测失败：{flat}")
        } else {
            format!("{}（{flat}）", report.error)
        };
    }
    report
}

// ---------------------------------------------------------------------------
// 检测（开局前的真实链路探活）
// ---------------------------------------------------------------------------

/// 检测结果（`--check` 的一行 JSON 解码后）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckReport {
    pub ok: bool,
    pub model: String,
    pub latency_ms: u64,
    pub step: String,
    pub error: String,
    pub hint: String,
}

/// 检测状态（菜单徽标与开始闸门都只认这个）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckState {
    /// 没有可用的表单内容。
    NotConfigured,
    /// 有配置，但从未检测 / 字段改过。
    Unchecked,
    /// 后台检测进行中。
    Checking,
    /// 通过：显示模型名与延迟。
    Ready { model: String, latency_ms: u64 },
    /// 失败：给原因与排查提示。
    Failed { error: String, hint: String },
}

/// 解析 `--check` 的一行输出；**永不 panic**。
///
/// 非 JSON / 缺字段 / 空对象一律视为「检测输出无法解析」（`step = "client"`）。
pub fn parse_check_line(line: &str) -> CheckReport {
    #[derive(Deserialize, Default)]
    struct Raw {
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        model: String,
        #[serde(default)]
        latency_ms: u64,
        #[serde(default)]
        step: String,
        #[serde(default)]
        error: String,
        #[serde(default)]
        hint: String,
    }
    let Ok(raw) = serde_json::from_str::<Raw>(line.trim()) else {
        return CheckReport {
            ok: false,
            step: "client".to_string(),
            error: "检测输出无法解析".to_string(),
            ..Default::default()
        };
    };
    // `{}` 这类「解析成功但什么都没说」同样归为解析失败：不给假失败原因。
    if !raw.ok && raw.step.is_empty() {
        return CheckReport {
            ok: false,
            step: "client".to_string(),
            error: "检测输出无法解析".to_string(),
            ..Default::default()
        };
    }
    CheckReport {
        ok: raw.ok,
        model: raw.model,
        latency_ms: raw.latency_ms,
        step: raw.step,
        error: raw.error,
        hint: raw.hint,
    }
}

/// `--check` 子进程参数（脚本路径 + 两个值旗标）。
pub fn check_argv(base_url: &str, model: &str) -> Vec<String> {
    vec![
        "bots/llm_commander/main.py".to_string(),
        "--check".to_string(),
        "--base-url".to_string(),
        base_url.to_string(),
        "--model".to_string(),
        model.to_string(),
    ]
}

/// 密钥走环境变量（不进 argv，`ps` 看不到）。
pub fn check_env(api_key: &str) -> Vec<(String, String)> {
    if api_key.is_empty() {
        Vec::new()
    } else {
        vec![("LLM_API_KEY".to_string(), api_key.to_string())]
    }
}

/// 检测子进程超时（记住：菜单帧循环绝不阻塞）。
pub const CHECK_WATCHDOG: Duration = Duration::from_secs(25);

/// 是否已超过检测看门狗期限。
pub fn check_expired(elapsed: Duration) -> bool {
    elapsed >= CHECK_WATCHDOG
}

/// 检测结果（异步返回）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    Report(CheckReport),
    Timeout,
}

/// 后台检测句柄：每帧 `poll` 一次，超时则杀子进程。
pub struct CheckHandle {
    pub rx: Receiver<CheckOutcome>,
    pub started: Instant,
    pub child: Child,
    /// 这次检测针对的 `(base_url, model)`；表单改过就丢弃结果。
    pub subject: (String, String),
}

impl CheckHandle {
    /// 轮询结果；返回 `Some` 时调用方应丢弃本句柄（子进程已收尾或已杀）。
    pub fn poll(&mut self) -> Option<CheckOutcome> {
        if let Ok(out) = self.rx.try_recv() {
            let _ = self.child.wait();
            return Some(out);
        }
        if check_expired(self.started.elapsed()) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            return Some(CheckOutcome::Timeout);
        }
        None
    }
}

/// 起一次检测（`python3 bots/llm_commander/main.py --check …`）。
pub fn start_check(base_url: &str, model: &str, api_key: &str) -> Result<CheckHandle, String> {
    let mut cmd = Command::new("python3");
    cmd.args(check_argv(base_url, model))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in check_env(api_key) {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动检测失败（找不到 python3？）：{e}"))?;
    let Some(stdout) = child.stdout.take() else {
        return Err("检测子进程没有 stdout".to_string());
    };
    let stderr = child.stderr.take();
    let (tx, rx) = channel();
    thread::spawn(move || {
        let mut line = String::new();
        let mut reader = std::io::BufReader::new(stdout);
        let _ = reader.read_line(&mut line);
        // python 打出结果后立即退出；这里读到 EOF 只为了收崩溃栈。
        let mut err_text = String::new();
        if let Some(mut e) = stderr {
            let _ = e.read_to_string(&mut err_text);
        }
        let report = decorate_check_error(parse_check_line(&line), &err_text);
        let _ = tx.send(CheckOutcome::Report(report));
    });
    Ok(CheckHandle {
        rx,
        started: Instant::now(),
        child,
        subject: (base_url.trim().to_string(), model.trim().to_string()),
    })
}

impl CheckState {
    /// 把一次检测结果落到状态上。
    pub fn apply(&mut self, out: CheckOutcome) {
        *self = match out {
            CheckOutcome::Report(r) if r.ok => CheckState::Ready {
                model: r.model,
                latency_ms: r.latency_ms,
            },
            CheckOutcome::Report(r) => CheckState::Failed {
                error: if r.error.is_empty() { "检测失败".to_string() } else { r.error },
                hint: r.hint,
            },
            CheckOutcome::Timeout => CheckState::Failed {
                error: "检测超时".to_string(),
                hint: "端点没有在 25 秒内回应".to_string(),
            },
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);

    fn tempdir() -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "smai-llm-store-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn prof(name: &str, base_url: &str, model: &str) -> LlmProfile {
        LlmProfile {
            name: name.to_string(),
            base_url: base_url.to_string(),
            model: model.to_string(),
            api_key: String::new(),
            remember_key: true,
            cadence_secs: 3,
        }
    }

    #[test]
    fn test_validate_name_trims_and_limits() {
        assert_eq!(validate_name("  qwen  ").unwrap(), "qwen");
        assert!(validate_name("").is_err());
        assert!(validate_name("   ").is_err());
        assert!(validate_name(&"x".repeat(25)).is_err());
        assert!(validate_name(&"x".repeat(24)).is_ok());
    }

    #[test]
    fn test_validate_name_rejects_control() {
        assert!(validate_name("a\nb").is_err());
        assert!(validate_name("a\tb").is_err());
        assert!(validate_name("a\u{7}b").is_err());
    }

    #[test]
    fn test_upsert_replaces_same_name_and_caps_list() {
        let mut s = ProfileStore::default();
        s.upsert(prof("a", "http://h/v1", "m")).unwrap();
        s.upsert(prof("a", "http://h2/v1", "m2")).unwrap();
        assert_eq!(s.profiles.len(), 1);
        assert_eq!(s.profiles[0].base_url, "http://h2/v1");

        for i in 0..MAX_PROFILES - 1 {
            s.upsert(prof(&format!("p{i}"), "http://h/v1", "m")).unwrap();
        }
        assert_eq!(s.profiles.len(), MAX_PROFILES);
        assert!(s.upsert(prof("overflow", "http://h/v1", "m")).is_err());
        assert_eq!(s.profiles.len(), MAX_PROFILES, "超限时不得改动内存状态");
    }

    #[test]
    fn test_remove_clears_selection() {
        let mut s = ProfileStore::default();
        s.upsert(prof("a", "http://h/v1", "m")).unwrap();
        s.upsert(prof("b", "http://h/v1", "m")).unwrap();
        s.selected = Some("a".into());
        assert!(s.remove("a"));
        assert!(!s.remove("a"));
        assert_eq!(s.selected.as_deref(), Some("b"));
    }

    #[test]
    fn test_save_load_round_trip_with_unicode_name() {
        let dir = tempdir();
        let path = dir.join("llm_profiles.json");
        let mut s = ProfileStore::default();
        s.upsert(prof("本地 Qwen", "http://127.0.0.1:11434/v1", "qwen2.5:14b"))
            .unwrap();
        s.selected = Some("本地 Qwen".into());
        s.save(&path).unwrap();

        let (back, warn) = ProfileStore::load(&path);
        assert!(warn.is_none());
        assert_eq!(back, s);
        assert_eq!(back.selected_profile().unwrap().model, "qwen2.5:14b");
    }

    #[test]
    fn test_load_corrupt_json_returns_empty_with_warning() {
        let dir = tempdir();
        let path = dir.join("llm_profiles.json");
        fs::write(&path, "{ not json").unwrap();
        let (s, warn) = ProfileStore::load(&path);
        assert!(s.profiles.is_empty());
        assert!(warn.unwrap().contains("配置读取失败"));
        assert!(path.exists(), "损坏文件不得被删除");
    }

    #[test]
    fn test_load_rejects_unknown_version() {
        let dir = tempdir();
        let path = dir.join("llm_profiles.json");
        fs::write(&path, r#"{"version":9,"profiles":[]}"#).unwrap();
        let (s, warn) = ProfileStore::load(&path);
        assert!(s.profiles.is_empty());
        assert!(warn.unwrap().contains("版本"));
    }

    #[test]
    fn test_load_missing_file_is_silent() {
        let dir = tempdir();
        let (s, warn) = ProfileStore::load(&dir.join("nope.json"));
        assert!(s.profiles.is_empty());
        assert!(warn.is_none());
    }

    #[test]
    fn test_save_fails_when_parent_is_file() {
        let dir = tempdir();
        let blocker = dir.join("blocker");
        fs::write(&blocker, "x").unwrap();
        let path = blocker.join("llm_profiles.json");
        assert!(ProfileStore::default().save(&path).is_err());
    }

    #[test]
    fn test_profiles_path_shapes() {
        assert_eq!(
            profiles_path_for(Os::Mac, "/Users/me", None),
            PathBuf::from(
                "/Users/me/Library/Application Support/show-me-your-ai/llm_profiles.json"
            )
        );
        assert_eq!(
            profiles_path_for(Os::Linux, "/home/me", Some("/cfg")),
            PathBuf::from("/cfg/show-me-your-ai/llm_profiles.json")
        );
        assert_eq!(
            profiles_path_for(Os::Linux, "/home/me", None),
            PathBuf::from("/home/me/.config/show-me-your-ai/llm_profiles.json")
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_save_sets_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir();
        let path = dir.join("llm_profiles.json");
        ProfileStore::default().save(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // ---- 检测状态机（Task 2）--------------------------------------------

    #[test]
    fn test_parse_check_line_ok_and_fail() {
        let ok =
            parse_check_line(r#"{"ok":true,"model":"qwen2.5:14b","latency_ms":318,"json_ok":true}"#);
        assert!(ok.ok);
        assert_eq!(ok.model, "qwen2.5:14b");
        assert_eq!(ok.latency_ms, 318);

        let bad = parse_check_line(
            r#"{"ok":false,"step":"connect","error":"refused","hint":"ollama serve"}"#,
        );
        assert!(!bad.ok);
        assert_eq!(bad.step, "connect");
        assert_eq!(bad.hint, "ollama serve");
    }

    #[test]
    fn test_parse_check_line_garbage_is_a_failure_not_a_panic() {
        for line in ["", "not json", "{}", "[1,2]"] {
            let r = parse_check_line(line);
            assert!(!r.ok, "line={line:?}");
            assert_eq!(r.step, "client", "line={line:?}");
        }
    }

    #[test]
    fn test_check_argv_and_env() {
        assert_eq!(
            check_argv("http://127.0.0.1:11434/v1", "qwen2.5:14b"),
            vec![
                "bots/llm_commander/main.py".to_string(),
                "--check".to_string(),
                "--base-url".to_string(),
                "http://127.0.0.1:11434/v1".to_string(),
                "--model".to_string(),
                "qwen2.5:14b".to_string(),
            ]
        );
        assert!(check_env("").is_empty());
        assert_eq!(
            check_env("sk-1"),
            vec![("LLM_API_KEY".to_string(), "sk-1".to_string())]
        );
    }

    #[test]
    fn test_check_expired_after_watchdog() {
        assert!(!check_expired(Duration::from_millis(24_000)));
        assert!(check_expired(Duration::from_millis(25_000)));
    }

    #[test]
    fn test_check_state_applies_outcomes() {
        let mut s = CheckState::NotConfigured;
        s.apply(CheckOutcome::Report(parse_check_line(
            r#"{"ok":true,"model":"m","latency_ms":12}"#,
        )));
        assert!(matches!(s, CheckState::Ready { .. }));
        s.apply(CheckOutcome::Timeout);
        assert!(matches!(s, CheckState::Failed { .. }));
    }

    // ---- 开局编排（Task 5）----------------------------------------------

    #[test]
    fn test_llm_bot_argv_shape() {
        let a = llm_bot_argv(
            "127.0.0.1:9",
            "out/m.handshake.json",
            "data/maps/field_96.toml",
            "http://127.0.0.1:11434/v1",
            "qwen2.5:14b",
            3,
            "out/llm/x.log",
            "full",
        );
        assert_eq!(a[0], "bots/llm_commander/main.py");
        assert!(a.windows(2).any(|w| w == ["--log", "out/llm/x.log"]));
        assert!(a.windows(2).any(|w| w == ["--slot", "1"]));
        assert!(a.windows(2).any(|w| w == ["--addr", "127.0.0.1:9"]));
        // 契约：Bot 必需的旗标一个都不能少（曾漏过 --base-url/--model）。
        assert!(a.windows(2).any(|w| w == ["--base-url", "http://127.0.0.1:11434/v1"]));
        assert!(a.windows(2).any(|w| w == ["--model", "qwen2.5:14b"]));
        assert!(a.windows(2).any(|w| w == ["--mode", "full"]));
    }

    #[test]
    fn test_llm_bot_argv_carries_hybrid_mode() {
        let a = llm_bot_argv(
            "127.0.0.1:9",
            "m.json",
            "map.toml",
            "http://h/v1",
            "m",
            5,
            "l.log",
            "hybrid",
        );
        assert!(a.windows(2).any(|w| w == ["--mode", "hybrid"]));
        assert!(a.windows(2).any(|w| w == ["--cadence", "5"]));
    }

    #[test]
    fn test_llm_bot_argv_has_every_flag_the_bot_requires() {
        let a = llm_bot_argv(
            "127.0.0.1:9",
            "m.json",
            "map.toml",
            "http://h/v1",
            "m",
            3,
            "l.log",
            "full",
        );
        for flag in [
            "--addr", "--slot", "--meta", "--map", "--base-url", "--model", "--cadence", "--log",
            "--mode",
        ] {
            let at = a.iter().position(|x| x == flag).unwrap_or_else(|| panic!("缺 {flag}"));
            assert!(!a[at + 1].is_empty(), "{flag} 的值不能为空");
            assert!(!a[at + 1].starts_with("--"), "{flag} 缺值");
        }
    }

    #[test]
    fn test_watch_verdict() {
        assert_eq!(
            watch_verdict(Duration::from_secs(3), true, None),
            WatchVerdict::Continue
        );
        assert_eq!(
            watch_verdict(Duration::from_secs(21), false, None),
            WatchVerdict::Timeout
        );
        assert_eq!(
            watch_verdict(Duration::from_secs(2), false, Some(2)),
            WatchVerdict::ChildExited(2)
        );
        // 已有帧就不再看门狗（对局已经在跑）。
        assert_eq!(
            watch_verdict(Duration::from_secs(60), true, Some(2)),
            WatchVerdict::Continue
        );
    }

    #[test]
    fn test_tail_lines_returns_last_n() {
        assert_eq!(tail_lines("a\nb\nc\nd\n", 2), "c\nd");
        assert_eq!(tail_lines("only", 3), "only");
        assert_eq!(tail_lines("", 3), "");
    }

    #[test]
    fn test_check_error_keeps_stderr_tail() {
        let r = CheckReport {
            ok: false,
            step: "client".into(),
            error: "检测输出无法解析".into(),
            ..Default::default()
        };
        let d = decorate_check_error(r, "Traceback: No module named commander\n");
        assert!(d.error.contains("Traceback"), "{}", d.error);
        assert!(!d.ok);
        // 成功的报告不因 stderr 里的噪声变红。
        let ok = CheckReport { ok: true, model: "m".into(), latency_ms: 1, ..Default::default() };
        assert_eq!(decorate_check_error(ok.clone(), "noise").error, ok.error);
    }

    #[cfg(unix)]
    #[test]
    fn test_poll_kills_child_on_timeout() {
        let child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let (_tx, rx) = std::sync::mpsc::channel();
        let mut h = CheckHandle {
            rx,
            started: Instant::now() - Duration::from_secs(26),
            child,
            subject: (String::new(), String::new()),
        };
        assert_eq!(h.poll(), Some(CheckOutcome::Timeout));
    }
}
