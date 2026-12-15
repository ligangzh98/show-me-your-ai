//! 平台相关的小工具：可执行文件后缀、Python 3 解释器探测。
//!
//! 平台判断全部走参数注入的纯函数，单测在任意平台都能跑两种分支。

use std::process::Command;
use std::sync::OnceLock;

use crate::l10n;

/// 平台可执行文件名（Windows 补 `.exe`）。
pub fn exe_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// 解析出的 Python 启动命令：程序 + 前置参数（例如 `py` 启动器需要 `-3`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PythonCmd {
    pub program: String,
    pub pre_args: Vec<String>,
}

/// 候选顺序（纯函数，便于测试）：环境变量 `SHOWME_PYTHON` → 平台默认列表。
pub fn python_candidates(is_windows: bool, env_override: Option<&str>) -> Vec<PythonCmd> {
    let mut v = Vec::new();
    if let Some(p) = env_override.filter(|s| !s.trim().is_empty()) {
        v.push(PythonCmd { program: p.trim().to_string(), pre_args: vec![] });
    }
    if is_windows {
        v.push(PythonCmd { program: "py".into(), pre_args: vec!["-3".into()] });
        v.push(PythonCmd { program: "python".into(), pre_args: vec![] });
    }
    v.push(PythonCmd { program: "python3".into(), pre_args: vec![] });
    v
}

/// 版本输出是否为 Python 3（Python 2 把版本写到 stderr，两边都看）。
pub fn is_python3(stdout: &str, stderr: &str) -> bool {
    stdout.contains("Python 3") || stderr.contains("Python 3")
}

fn probe(cmd: &PythonCmd) -> bool {
    let Ok(out) = Command::new(&cmd.program)
        .args(&cmd.pre_args)
        .arg("--version")
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    is_python3(
        &String::from_utf8_lossy(&out.stdout),
        &String::from_utf8_lossy(&out.stderr),
    )
}

/// 进程内只探测一次：依次执行 `<cmd> --version`，第一个退出码 0 且输出含
/// "Python 3" 的胜出。
pub fn python() -> Result<&'static PythonCmd, String> {
    static PICKED: OnceLock<Result<PythonCmd, String>> = OnceLock::new();
    let res = PICKED.get_or_init(|| {
        let is_windows = cfg!(windows);
        let env_override = std::env::var("SHOWME_PYTHON").ok();
        for c in python_candidates(is_windows, env_override.as_deref()) {
            if probe(&c) {
                return Ok(c);
            }
        }
        Err(l10n::t("python_not_found").to_string())
    });
    res.as_ref().map_err(|e| e.clone())
}

/// 构造 Command：program + pre_args，调用方继续 `.arg(...)`。
/// 同时强制子 Python 进程使用 UTF-8 标准流（Windows 中文系统默认 cp936 会
/// 让管道输出无法被 Rust 按 UTF-8 读取）。
pub fn python_command() -> Result<Command, String> {
    let p = python()?;
    let mut c = Command::new(&p.program);
    c.args(&p.pre_args)
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8");
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exe_name_suffix() {
        let want = if cfg!(windows) { "tcp_host.exe" } else { "tcp_host" };
        assert_eq!(exe_name("tcp_host"), want);
    }

    #[test]
    fn test_python_candidates_windows_default() {
        assert_eq!(
            python_candidates(true, None),
            vec![
                PythonCmd { program: "py".into(), pre_args: vec!["-3".into()] },
                PythonCmd { program: "python".into(), pre_args: vec![] },
                PythonCmd { program: "python3".into(), pre_args: vec![] },
            ]
        );
    }

    #[test]
    fn test_python_candidates_unix_default() {
        assert_eq!(
            python_candidates(false, None),
            vec![PythonCmd { program: "python3".into(), pre_args: vec![] }]
        );
    }

    #[test]
    fn test_python_candidates_override_first() {
        let c = python_candidates(true, Some("C:\\Py\\python.exe"));
        assert_eq!(
            c[0],
            PythonCmd { program: "C:\\Py\\python.exe".into(), pre_args: vec![] }
        );
        assert_eq!(
            &c[1..],
            &[
                PythonCmd { program: "py".into(), pre_args: vec!["-3".into()] },
                PythonCmd { program: "python".into(), pre_args: vec![] },
                PythonCmd { program: "python3".into(), pre_args: vec![] },
            ]
        );
    }

    #[test]
    fn test_python_candidates_blank_override_ignored() {
        assert_eq!(
            python_candidates(false, Some("  ")),
            vec![PythonCmd { program: "python3".into(), pre_args: vec![] }]
        );
    }

    #[test]
    fn test_probe_accepts_only_python3() {
        assert!(is_python3("Python 3.12.1", ""));
        assert!(!is_python3("Python 2.7.18", ""));
        assert!(!is_python3("", ""));
        // Python 2 把版本写在 stderr：两个都看，但仍只接受 Python 3。
        assert!(is_python3("", "Python 3.11.2"));
        assert!(!is_python3("", "Python 2.7.18"));
    }
}
