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
use std::path::{Path, PathBuf};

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
}
