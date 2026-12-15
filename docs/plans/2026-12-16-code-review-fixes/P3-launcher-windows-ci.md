# P3 启动器、子进程生命周期、Windows 兼容、脚本与 CI

> 读本文件前先读 [README.md](README.md) §5。本阶段不改引擎规则、不升引擎版本。
> 文件所有权：`crates/client/src/{main,menu,llm,l10n}.rs`（main.rs 在本阶段结束后交给 P4）、新建 `crates/client/src/platform.rs`、`crates/client/src/launcher.rs`、`scripts/**`、`.github/workflows/ci.yml`、根 `Cargo.toml`。
> 当前开发机是 Windows，所以 L1–L4 最优先：它们修好之前，启动器与 `run_multi_matches.py` 在本机都跑不起来。

**冷启动只需读**：`crates/client/src/main.rs:223-260`（`Net`）、`:440-830`（`resolve_bin`、`kill_children`、`prepare_game`、`spawn_llm_bot`、`wait_first_frame`）、
`crates/client/src/menu.rs:1060-1080`（`pick_port`）、`:1500-1540`（开局闸门）、`crates/client/src/llm.rs:60-160, 415-460`。

**测试方式**：所有平台判断抽成纯函数（参数注入 OS / 环境变量），在 `#[cfg(test)]` 里测。不开窗口。

---

## Task L1：可执行文件名加平台后缀（审查 B4 第一部分）

**问题**：
- `crates/client/src/main.rs:443-458 resolve_bin` 用 `dir.join(name).exists()`，Windows 上文件叫 `tcp_host.exe`，永远找不到，启动器必报"找不到 tcp_host"。
- `scripts/run_multi_matches.py:44,346` 与 `scripts/run_llm_match.py:104` 同样用 `(BIN / "tcp_host").exists()`，脚本直接以退出码 2 退出。

**设计**：
新建 `crates/client/src/platform.rs`：
```rust
/// 平台可执行文件名（Windows 补 .exe）。
pub fn exe_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}
```
`resolve_bin` 里所有 `name` 改用 `exe_name(name)`（`dir.join(exe_name(name))`、`format!("target/release/{}", exe_name(name))`）。

Python 侧新建 `scripts/_platform.py`：
```python
"""脚本共用的平台适配。只用标准库。"""
import os, sys
EXE = ".exe" if os.name == "nt" else ""
def exe(name: str) -> str:
    return name + EXE
def python_cmd() -> list[str]:
    """启动子 Python 进程时用当前解释器，避免 Windows 上 python3 是应用商店占位符。"""
    return [sys.executable]
```
`run_multi_matches.py`、`run_llm_match.py`、`spectate.py` 里所有 `BIN / "tcp_host"`、`BIN / "official"` 改为 `BIN / exe("tcp_host")`；
所有 `["python3", ...]` 改为 `python_cmd() + [...]`。脚本以 `python scripts/xxx.py` 运行时 `sys.path[0]` 就是 `scripts/`，`from _platform import exe, python_cmd` 可直接导入。

**测试**：
- Rust：`platform.rs` 单测 `exe_name("tcp_host")` 在 `cfg!(windows)` 下以 `.exe` 结尾，否则不变。
- Python：在 `run_multi_matches.py` 加 `--self-check` 参数（若已有类似参数就复用），只做"二进制路径是否存在 + 打印"，不启动对局；CI（L11）里跑它。

**建议 commit**：`fix(client,scripts): Windows 下可执行文件补 .exe 后缀`

---

## Task L2：Python 解释器探测（审查 B4 第二部分）

**问题**：客户端写死 `Command::new("python3")`：`main.rs:589`（Python 示例对手）、`main.rs:774`（LLM Bot）、`llm.rs:423`（LLM 检测）。
Windows 上 `python3` 通常是应用商店占位程序，会立即退出或弹出商店，表现为"子进程提前退出 / 检测失败"。

**设计**（`platform.rs`）：
```rust
/// 解析出的 Python 启动命令：程序 + 前置参数（例如 py 启动器需要 "-3"）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PythonCmd { pub program: String, pub pre_args: Vec<String> }

/// 候选顺序（纯函数，便于测试）：环境变量 SHOWME_PYTHON → 平台默认列表。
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

/// 进程内只探测一次：依次执行 `<cmd> --version`，第一个退出码 0 且输出含 "Python 3" 的胜出。
pub fn python() -> Result<&'static PythonCmd, String> { /* OnceLock<Result<PythonCmd,String>> */ }

/// 构造 Command：program + pre_args，调用方继续 .arg(...)。
pub fn python_command() -> Result<std::process::Command, String>;
```
三个调用点改为 `platform::python_command()?`。错误文案："找不到 Python 3：请安装 Python 3，或设置环境变量 SHOWME_PYTHON 指向 python.exe"（走 `l10n`，见 L10）。

**注意**：用 `py -3` 启动时，`Child::kill()` 只杀掉 `py.exe` 启动器，真正的 `python.exe` 可能残留。L5 的 Job Object 会把整个进程树一起收掉，所以 L2 与 L5 必须都完成后才能认为 Windows 子进程管理是完整的。

**测试**：`python_candidates` 单测四种组合（Windows/非 Windows × 有/无覆盖），断言顺序。`python()` 本身不测（依赖本机环境）。

**建议 commit**：`fix(client): 按平台探测 Python 3 解释器，支持 SHOWME_PYTHON 覆盖`

---

## Task L3：脚本子进程按 UTF-8 解码，超时后清理宿主（审查 B4 第三部分、B9 脚本部分）

**问题**：
- `scripts/run_llm_match.py:116,138,160` 三处 `Popen(..., text=True)` 没写 `encoding`。Windows 中文环境默认 cp936，
  `tcp_host`/`official` 输出 UTF-8 中文，`pump()` 读线程遇非法 GBK 序列抛 `UnicodeDecodeError` 后退出，管道无人读，
  宿主阻塞在 `println!`，最后等到 180 秒超时。
- 同文件 `:174-179` 的 `finally` 只清理 `procs[1:]`，`host.wait` 超时后宿主进程与端口泄漏。
- `run_multi_matches.py` 有同类 `Popen` 调用，一并检查。

**设计**：
1. 所有 `Popen(..., text=True)` 加 `encoding="utf-8", errors="replace"`。
2. 启动 Python 子进程时 `env = {**os.environ, "PYTHONUTF8": "1", "PYTHONIOENCODING": "utf-8"}`。
3. `finally` 清理全部进程（含宿主）：
   ```python
   finally:
       for p in procs:
           if p.poll() is None:
               p.terminate()
       for p in procs:
           try:
               p.wait(timeout=3)
           except subprocess.TimeoutExpired:
               p.kill()
   ```
4. 把 1–3 封装为 `_platform.py` 里的 `spawn(cmd, **kw)` 与 `reap(procs)`，两个脚本共用。

**测试**：`_platform.py` 底部加 `if __name__ == "__main__": _selftest()`，自测内容：用 `python_cmd() + ["-c", "print('中文')"]` 起子进程，经 `spawn` 读回 "中文"；`reap` 对已退出进程不报错。CI 里跑（L11）。

**建议 commit**：`fix(scripts): 子进程统一 UTF-8 解码，异常/超时时清理全部子进程`

---

## Task L4：菜单"检测中"分支不让出帧导致死循环（审查 B5）

**问题**：`crates/client/src/menu.rs:1525-1534`，`BlockReason::Checking` 与 `BlockReason::NeedCheck` 两个分支直接 `continue`，没有 `next_frame().await`。
选了"本地 AI"但未检测就点"开始"或按 Enter：输入状态不再刷新，`start` 一直为真，每轮都进入同一分支，
macroquad 单线程执行器被占满，窗口冻结最长 25 秒（检测看门狗时长），CPU 100%，每轮的绘制命令持续堆积。
旁边的 `CheckFailed` 分支（`:1520-1524`）是正确写法。

**设计**：两个分支在 `continue` 前补 `next_frame().await;`。

**测试**：菜单主循环无法单测；把"开局闸门的决策"抽成纯函数（若尚未抽出）：
`fn start_gate(reason: Option<BlockReason>) -> GateAction`，`GateAction::{Start, OpenModal, WaitCheck, StartCheck}`，
然后循环里 `match start_gate(..)`，每个非 `Start` 分支都统一走 `next_frame().await; continue;`。单测覆盖四种输入。
同时用 `Select-String -Path crates/client/src -Pattern 'continue;' -Context 2,0` 复查 `menu.rs`、`main.rs` 的 async 循环里是否还有其它"不让出帧的 continue"。

**建议 commit**：`fix(client): 菜单检测中分支让出帧，修复窗口冻结`

---

## Task L5：子进程守卫——任何退出路径都收掉宿主与 Bot（审查 B9，Windows 部分需 Q4）

**问题**：
- `prepare_game`（`main.rs:472` 起）在 `children.push(host)` 之后有多处 `?` 直接返回，不调 `kill_children`：
  `:581`（meta 路径非 UTF-8）、`:600`（python3 启动失败）、`:603`（找不到 official）、`:619`（official 启动失败）。宿主成为孤儿进程，继续占端口与日志文件。
- 唯一的 kill 路径是设置面板的"退出游戏"（约 `main.rs:1179`）。直接关窗口、Ctrl+C、panic 都不 kill 子进程（Rust 的 `Child` 在 drop 时不会杀进程）。
  本地 AI 模式下客户端只是旁观席位 8，旁观断开不影响对局，宿主 + official + LLM Bot 会继续跑到 `--ticks 24000`（1× 约 20 分钟），期间持续调用模型 API。

**设计**：
1. 新建 `crates/client/src/launcher.rs`，把 `resolve_bin`、`kill_children`、`prepare_game`、`spawn_llm_bot`、`wait_first_frame` 从 `main.rs` 迁过来（纯搬家，先单独提交一次，便于 review）。
2. 子进程守卫：
   ```rust
   /// 持有对局子进程；Drop 时一律 kill + wait。成功开局后整体移交给 Net。
   pub struct ChildGuard { children: Vec<Child>, #[cfg(windows)] job: Option<win_job::Job> }
   impl ChildGuard {
       pub fn new() -> Self;
       pub fn push(&mut self, c: Child);        // Windows 下同时把进程加入 Job
       pub fn children_mut(&mut self) -> &mut [Child];
   }
   impl Drop for ChildGuard {
       fn drop(&mut self) { kill_children(&mut self.children); }
   }
   ```
   `prepare_game` 里 `let mut guard = ChildGuard::new();`，所有 `children.push` 改为 `guard.push`，任何 `?` 返回都会触发 Drop 清理。
   成功时把 `guard` 移进 `Net`（`Net` 字段 `children: Vec<Child>` 改为 `guard: ChildGuard`）。
3. `Net` 本身随 `app()` 结束被 drop → 子进程被收。关窗口时 macroquad 会结束 `app()` 的 future，需要确认 drop 是否执行：
   如果 macroquad 关窗时直接 `process::exit`，则额外注册：
   - `std::panic::set_hook`：先调用全局登记的清理函数再执行默认 hook；
   - 全局 `static CHILD_PIDS: Mutex<Vec<u32>>`，在 macroquad 的窗口关闭请求（`is_quit_requested()`，配合 `prevent_quit()`）时手动清理后再退出。
4. **Windows Job Object**（Q4 批准后做）：根 `crates/client/Cargo.toml` 加
   ```toml
   [target.'cfg(windows)'.dependencies]
   windows-sys = { version = "0.59", features = ["Win32_System_JobObjects", "Win32_Foundation", "Win32_System_Threading", "Win32_Security"] }
   ```
   `launcher.rs` 内 `#[cfg(windows)] mod win_job`：`CreateJobObjectW` → `SetInformationJobObject(JobObjectExtendedLimitInformation, LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)` →
   每个子进程 `AssignProcessToJobObject(job, child.as_raw_handle())`。客户端进程无论如何退出，句柄关闭时系统杀掉整棵子进程树（含 `py -3` 拉起的 python.exe）。
   不批准则跳过第 4 步，在 HANDOFF 记为已知限制。
5. Linux/macOS 不做父进程死亡信号（YAGNI；macOS 没有等价机制），依赖第 2、3 步。

**测试**：
- `ChildGuard` 单测：起一个长寿子进程（Windows `cmd /C ping -n 30 127.0.0.1 > NUL`，其他平台 `sleep 30`），放进 guard 后 drop，断言 `try_wait()` 已退出（需要在 drop 前 `try_clone` 不了 Child，改为记 pid，drop 后用平台命令或 `Child` 的克隆句柄判断；最简单：guard 暴露 `#[cfg(test)] fn into_children_for_test` 测 kill 函数本身）。
- 手动验证（写进 commit message）：本地 AI 模式开局后直接关窗口，任务管理器里 `tcp_host.exe`/`python.exe` 在 2 秒内消失。

**建议 commit**：
1. `refactor(client): 启动流程迁到 launcher.rs（无行为变化）`
2. `fix(client): ChildGuard 保证任何退出路径都回收子进程`
3. `feat(client): Windows Job Object 回收整棵子进程树`

---

## Task L6：启动流程移出渲染线程（审查 B10）

**问题**：`prepare_game` 在 async 的 `app()` 里同步调用（约 `main.rs:368`）：连接重试最多 150 次 × 150 ms（`:545-569`，每次再加 `connect` 本身耗时）、
Python meta 文件等待最多 6 秒（`:583-588`）、`wait_first_frame` 最多 20 秒（`:794-827`）。期间窗口只画出一帧"正在启动…"就冻住，Windows 判定"未响应"。
Windows 连接本机未监听端口时，单次 `connect` 可能要约 2 秒才报错（需真机确认），最坏总耗时到分钟级。

**设计**：
1. `launcher.rs` 提供
   ```rust
   pub enum LaunchMsg { Stage(&'static str), Done(Result<(Cfg, MapData, Ruleset, Net), String>) }
   pub fn spawn_launch(launch: menu::Launch, cancel: Arc<AtomicBool>) -> Receiver<LaunchMsg>;
   ```
   后台线程执行原 `prepare_game` 流程，每个阶段发 `Stage("启动宿主" / "连接宿主" / "启动 AI" / "等待首帧")`，循环等待点检查 `cancel`。
   `Net` 里的 `Receiver`/`Sender` 都是 `Send`，可以跨线程移交；若 `MapData`/`Ruleset` 不是 `Send` 需要先确认（它们是纯数据，应当是）。
2. 菜单/启动画面每帧 `try_recv`：显示当前阶段文案 + "取消"按钮；取消时置 `cancel`，后台线程返回 `Err("已取消")`，`ChildGuard` drop 清理。
3. 连接改 `TcpStream::connect_timeout(&addr, Duration::from_millis(300))`，总重试时长不变（约 20 秒）。握手超时由 P2 的 H9（`bot_sdk::connect_with_timeout`）提供。

**测试**：把阶段推进写成可注入的步骤列表 `Vec<Box<dyn FnOnce() -> Result<..>>>` 不划算；只测 `cancel` 语义：
`fn wait_until(cond: impl FnMut() -> bool, timeout: Duration, cancel: &AtomicBool) -> Result<(), WaitErr>` 抽成纯函数，单测"cancel 置位后立即返回 Cancelled"、"超时返回 Timeout"。
原有的三处等待都改用它。

**建议 commit**：`fix(client): 启动流程放到后台线程，可显示进度与取消`

---

## Task L7：端口在开局前一刻分配，宿主支持监听 0 号端口（审查 B29）

**问题**：
- `menu.rs:1073-1079 pick_port` 先 bind 再释放；端口在菜单启动时就选好（约 `:1199`），开局时才用，中间可能隔几分钟被别的进程占用；拿不到端口还会退回固定 9116。
  宿主 bind 失败，用户只看到笼统的"子进程提前退出"。
- `scripts/run_multi_matches.py:49 free_port` 在并行任务之间也是先查后用。

**设计**（推荐方案：宿主回报实际端口）：
1. `tcp_host` 已支持 `--listen ADDR`。确认 `127.0.0.1:0` 能 bind 成功；bind 后用 `listener.local_addr()` 取实际端口，并：
   - 打印一行机器可读的 `LISTENING 127.0.0.1:<port>` 到 stdout（第一行、立刻 flush）；
   - 若传了已有的握手 meta 文件参数（`handshake.json`，客户端 Python 示例分支在用），把 `port` 字段写进去。
2. 客户端：宿主 `stdout(Stdio::piped())`，后台线程读到 `LISTENING` 行后把端口发回启动流程（L6），其余行原样转发到客户端 stdout（保持现在 `inherit` 的可见性）。
3. 脚本：`run_multi_matches.py` / `run_llm_match.py` 同样传 `--listen 127.0.0.1:0` 并解析首行。
4. 菜单里的"端口"行改为显示"自动"；保留手填端口的能力（手填时不走 0 号端口）。

若宿主改动被拒，退而求其次：`pick_port` 移到开局前一刻调用，bind 失败时（宿主 1 秒内退出且 stderr 含 "Address already in use"/"10048"）换端口重试最多 3 次。

**测试**：
- `tcp_host`：抽出 `fn listening_line(addr: SocketAddr) -> String` 单测格式。
- 客户端：`fn parse_listening_line(line: &str) -> Option<u16>` 单测正常/异常输入。

**建议 commit**：`feat(host,client): 监听 0 号端口并回报实际端口，消除端口竞态`

---

## Task L8：LLM 检测进程 stdout/stderr 并发读取（审查 B28）

**问题**：`llm.rs:440-448` 先阻塞读 stdout 第一行，再读 stderr 到 EOF。Python 在输出结果行之前往 stderr 写超过管道缓冲（Windows 默认约 4 KB）的内容
（长 traceback、urllib 调试输出）时，Python 阻塞在写 stderr，客户端阻塞在读 stdout，互等到 25 秒看门狗，结果误报"检测超时"，真正的错误信息丢失。

**设计**：stderr 单独起线程读到 EOF（保留最后 4 KB），stdout 在当前线程读；进程结束后 join stderr 线程，拼进错误信息。
同样的模式检查 `main.rs` 里 LLM Bot 的 stdout 泵（§13 提到的"Bot stdout 泵"）：若 stderr 是 `piped()` 且无人读，同样会死锁，改为 `inherit()` 或同样起线程读。

**测试**：抽出 `fn run_and_capture(cmd: Command, timeout: Duration) -> Result<(String, String), String>`，单测用
`python_command()? -c "import sys; sys.stderr.write('x'*100000); print('ok')"`（无 Python 环境时 `#[ignore]`），断言 2 秒内返回 stdout = "ok"。

**建议 commit**：`fix(client): LLM 检测并发读取 stdout/stderr，避免管道互锁`

---

## Task L9：档案路径与密钥在 Windows 上的处理（审查 B27 档案部分）

**问题**：
- `llm.rs:61-99`：`Os` 只有 `Mac`/`Linux`，`profiles_path` 只认 `HOME`。Windows 一般没有 `HOME`，退回相对路径 `out/llm_profiles.json`（落在仓库目录）；
  Git Bash 下有 `HOME`，会得到 `~/.config/...` 这种 Linux 风格路径。
- `save` 的 0600/0700 只在 `#[cfg(unix)]` 下生效；勾选"记住密钥"时，Windows 上 `api_key` 明文存放、无 ACL 收紧。
- `menu.rs:503-505 pretty_path` 同样依赖 `HOME`。
- `fs::rename` 在目标被杀软/编辑器占用时报"拒绝访问"。

**设计**：
1. `Os` 增加 `Windows`；`profiles_path_for(Os::Windows, appdata, _)` = `{APPDATA}\show-me-your-ai\llm_profiles.json`。
   `profiles_path()`：Windows 读 `APPDATA`（为空则 `USERPROFILE\AppData\Roaming`），否则维持原逻辑。函数签名把 `home` 改名为 `base` 并在文档说明各平台含义。
2. `pretty_path`：Windows 下把 `APPDATA` 前缀替换为 `%APPDATA%`，其余平台维持 `~`。
3. 配置模态里"记住密钥"复选框旁加一行提示："密钥以明文保存在 <路径>；更安全的做法是设置环境变量 LLM_API_KEY"（走 l10n）。不接入 Windows 凭据管理器（YAGNI，后续需要再做）。
4. `save`：`rename` 失败且错误为 `PermissionDenied` 时 sleep 100 ms 重试一次；仍失败则保留 `.tmp` 并返回带路径的错误信息。
5. 更新 `docs/AGENT_HANDOFF.md` §13 的档案路径说明，补 Windows 与 Linux 路径。

**测试**：`profiles_path_for` 现有单测补 Windows 用例；`pretty_path` 若是纯函数则补用例，不是则先抽成 `pretty_path_for(path, os, base)`。

**建议 commit**：`fix(client): Windows 档案路径改用 %APPDATA%，提示密钥明文风险`

---

## Task L10：Windows 中文字体与界面文案统一走 l10n（审查 B27 字体部分）

**问题**：
- `l10n.rs:35-56 load_cjk_font` 只列了仓库内字体和 macOS 系统字体；Windows 上找不到中文字体会回退 `Lang::En`。
- 但大量用户可见文案是硬编码中文（例如 `input.rs:791-801` "已发送放置…"、`ui.rs:150-205` `can_enqueue` 的原因、`main.rs` 约 1182 行"再点一次…"、`render.rs` 约 771 行"席位"），
  `translate_status`（`l10n.rs:255`）只做英→中，不做中→英。结果：Windows 上这些文字显示为方块或空白。

**设计**：
1. `load_cjk_font` 候选追加（按顺序）：`C:\Windows\Fonts\msyh.ttc`、`C:\Windows\Fonts\msyhbd.ttc`、`C:\Windows\Fonts\simhei.ttf`、`C:\Windows\Fonts\simsun.ttc`；
   路径用 `%WINDIR%` 环境变量拼接而非写死 `C:`。先确认 macroquad 的 `load_ttf_font_from_bytes` 是否支持 `.ttc`（字体集合）：不支持就把 `simhei.ttf` 排第一。
2. 找出所有硬编码中文的用户可见串：
   `Select-String -Path crates/client/src/*.rs -Pattern '"[^"]*[\u4e00-\u9fff][^"]*"' | Where-Object { $_.Line -notmatch '^\s*//' }`，
   逐个改为 `l10n::ui("key")`，在 `l10n.rs` 的表里补中英两份。日志/eprintln 里的中文不用改。
3. 改完后 `translate_status` 若已无调用就删除。

**测试**：`l10n.rs` 加单测：遍历文案表，断言每个 key 都有非空的中文与英文；断言 `ui()` 对未知 key 返回 key 本身（或现有约定）。

**建议 commit**：`fix(client): 补 Windows 中文字体候选，界面文案统一走 l10n`

---

## Task L11：CI 恢复 push 触发，补 Windows 与 Python 自检，统一溢出检查（审查 B34、B35）

**问题**：
- `.github/workflows/ci.yml:3-7` 只剩 `pull_request` 与手动触发，直接推 main 的提交不跑测试。
- `bots/llm_commander`（2800+ 行 Python）有 `--selftest`，CI 不跑。
- CI 只跑 Linux，Windows 专属问题（L1–L3）拦不住。
- 根 `Cargo.toml` 没有 `[profile.release]`：CI 跑 debug（整数溢出 panic），实战跑 release（溢出静默回绕），同 seed 可能分叉。引擎虽然用饱和算术，但 `as` 截断和普通 `+` 仍可能存在。

**设计**：
```yaml
name: ci
on:
  push:
    branches: [main]
    paths-ignore: ["docs/**", "**/*.md"]
  pull_request:
  workflow_dispatch:

concurrency:
  group: ci-${{ github.ref }}
  cancel-in-progress: true

jobs:
  test:            # 原 Linux job 保留，追加两步：
    # ...
      - name: LLM commander self-check
        run: python3 bots/llm_commander/main.py --selftest
      - name: Script platform self-check
        run: |
          python3 scripts/_platform.py
          python3 scripts/run_multi_matches.py --self-check
      - name: Release deterministic regressions
        run: cargo test --release -p engine --test regression_m0_smoke --test regression_m1_economic --test regression_m2_combat_endgame

  windows:
    runs-on: windows-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - uses: Swatinem/rust-cache@v2
      - uses: actions/setup-python@v5
        with: { python-version: "3.12" }
      - name: cargo test (no client)
        run: cargo test -p protocol -p engine -p bot_sdk -p official
      - name: Build release binaries
        run: cargo build --release -p engine -p official
      - name: Script self-checks
        run: |
          python scripts/_platform.py
          python scripts/run_multi_matches.py --self-check
          python bots/examples/python_miner/main.py --selftest
          python bots/llm_commander/main.py --selftest
```
根 `Cargo.toml` 追加：
```toml
[profile.release]
overflow-checks = true
```
溢出检查的性能影响很小（引擎热点是寻路与哈希），换来 debug/release 行为一致。加上之后先本地跑一次 `cargo test --release --workspace`，若有测试因溢出 panic，说明存在真 bug，单独开 Task 修复。

**先确认**：`--selftest` 不访问网络（只用本地假端点）。如有网络依赖，CI 里跳过对应部分。
**注意**：`push` 触发当初是"临时关闭"（commit `83656b3`），恢复前问一句用户关闭原因（可能是 Actions 额度），README §6 未列，执行前确认。

**建议 commit**：`ci: 恢复 main 的 push 触发，增加 Windows job、Python 自检与 release 回归`

---

## Task L12：批量对局脚本健壮性（审查 O17）

**问题**：
- `scripts/run_multi_matches.py:369` `pool.map(run_one, ...)`：任意一局抛异常（例如 Windows 上 `rmtree` 遇到被占用文件），整批结果丢失。
- 终局判断 `"none" in end_state` 是子串匹配，`reason` 文本里含 "none" 就会误判。
- `free_port` 并行竞态（L7 已处理端口来源；若 L7 未做，这里加"bind 失败重试 3 次"）。

**设计**：
1. `run_one` 外层 `try/except Exception as e`，返回 `{"seed": s, "status": "error", "notes": repr(e)}`；汇总时单列错误局。
2. 读取终局：解析日志最后一行 JSON，取 `end_state` 字段（结构以 `crates/engine/src/log.rs` 为准），判断 `is None` 或具体枚举值，不做子串匹配。
3. `rmtree` 用 `shutil.rmtree(path, onerror=_retry_chmod)`，Windows 上被占用时重试 3 次、每次 200 ms，仍失败则记 notes 继续。

**测试**：脚本内 `--self-check` 增加：用一段内置的示例日志尾行测试终局解析函数（`parse_end_state(line) -> Optional[dict]`）。

**建议 commit**：`fix(scripts): 单局异常不影响整批，终局结果精确解析`

---

## 附录 P3-T：单测清单与验收标准（逐 Task）

> Rust 单测位置：新模块 `crates/client/src/platform.rs`、`launcher.rs` 各自的 `#[cfg(test)] mod tests`；已有的 `menu.rs`（`:1589`）、`llm.rs`（`:479`）测试模块继续追加。运行：`cargo test -p client`。
> Python 自测：`scripts/_platform.py` 的 `_selftest()`、`scripts/run_multi_matches.py --self-check`。全部只用标准库、不联网、单个 < 5 秒。
> **平台相关断言用 `cfg!(windows)` 分支写全两种期望**，保证 Linux CI 与 Windows CI 跑同一个测试都有意义。

### L1 可执行文件后缀

| 测试 | 断言 |
|---|---|
| `platform::tests::test_exe_name_suffix` | `cfg!(windows)` ⇒ `exe_name("tcp_host") == "tcp_host.exe"`，否则 `== "tcp_host"` |
| `launcher::tests::test_resolve_bin_finds_suffixed_file` | 临时目录里放 `exe_name("fake_bin")` 空文件；`resolve_bin_in(&[dir], "fake_bin")`（把搜索目录做成参数）返回该路径 |
| `launcher::tests::test_resolve_bin_none_when_missing` | 空目录返回 None |
| Python `_selftest` | `exe("x")` 在 `os.name=="nt"` 时以 `.exe` 结尾 |
| `run_multi_matches.py --self-check` | 打印 `tcp_host`/`official` 的解析路径与 exists 结果；二进制已构建时退出码 0，未构建时退出码 2 且提示 `cargo build --release` |

**C 手动（Windows）**：`cargo build --release --workspace` 后 `target\release\client.exe` 能找到宿主（不再报"找不到 tcp_host"）。

### L2 Python 解释器探测

| 测试 | 输入 | 期望 |
|---|---|---|
| `test_python_candidates_windows_default` | `(true, None)` | `[py -3, python, python3]` |
| `test_python_candidates_unix_default` | `(false, None)` | `[python3]` |
| `test_python_candidates_override_first` | `(true, Some("C:\\Py\\python.exe"))` | 第一个是覆盖值，其后为默认列表 |
| `test_python_candidates_blank_override_ignored` | `(false, Some("  "))` | `[python3]` |
| `test_probe_accepts_only_python3` | 抽出 `fn is_python3(stdout: &str, stderr: &str) -> bool` | `"Python 3.12.1"` → true；`"Python 2.7.18"` → false；空 → false（Python 2 把版本写在 stderr，两个都要看） |

**C 手动（Windows）**：卸掉/禁用应用商店别名后，菜单"本地 AI → 检测"能跑通；设置 `SHOWME_PYTHON` 指向某个 python.exe 后检测使用它（检测日志里打印实际解释器路径）。

### L3 脚本 UTF-8 与清理

| 自测（`_platform._selftest`） | 断言 |
|---|---|
| `spawn` 读中文 | 子进程 `print('中文')`，读回 `"中文"` |
| 非法字节不抛异常 | 子进程 `sys.stdout.buffer.write(b'\xff\xfe\n')`，读回含替换字符，不抛 `UnicodeDecodeError` |
| `reap` 清理存活进程 | 起 `python -c "import time; time.sleep(30)"`，`reap([p])` 后 3 秒内 `p.poll() is not None` |
| `reap` 对已退出进程幂等 | 不抛异常 |

**C 手动（Windows 中文系统）**：`python scripts/run_llm_match.py --mock` 跑完无 `UnicodeDecodeError`；人为让宿主超时（`--ticks` 很大 + 缩短脚本超时），结束后任务管理器里没有残留 `tcp_host.exe`。

### L4 菜单检测中不冻结

| 测试 | 断言 |
|---|---|
| `menu::tests::test_start_gate_actions` | `start_gate(None) == Start`；`Some(CheckFailed) == OpenModal`；`Some(Checking) == WaitCheck`；`Some(NeedCheck) == StartCheck` |
| 静态检查（代码审查项，reviewer 执行） | `menu.rs`/`main.rs` 的 async 循环里，每个 `continue` 之前要么有 `next_frame().await`，要么位于明确的非循环上下文。命令：`Select-String -Path crates/client/src/menu.rs,crates/client/src/main.rs -Pattern 'continue;' -Context 3,0` 逐条看 |

**C 手动**：选"本地 AI"、不检测直接按 Enter → 窗口可拖动、可点"取消"，CPU 占用不打满。

### L5 ChildGuard / Job Object

| 测试 | 构造 | 断言 |
|---|---|---|
| `launcher::tests::test_child_guard_kills_on_drop` | 起长寿子进程（`cfg!(windows)` 用 `cmd /C ping -n 30 127.0.0.1 >NUL`，否则 `sleep 30`），记下 pid；放进 `ChildGuard` 后 drop | 2 秒内该 pid 不再存活（Windows 用 `tasklist /FI "PID eq <pid>"` 输出不含 pid；Unix 用 `kill -0 <pid>` 失败） |
| `launcher::tests::test_prepare_game_error_path_cleans_up` | 让 `prepare_game` 在启动宿主之后失败（注入一个不存在的 official 路径） | 返回 Err；宿主 pid 2 秒内不存活 |
| `#[cfg(windows)] test_job_kills_grandchild` | 起 `cmd /C start /B ping -n 30 127.0.0.1`（产生孙进程），加入 Job 后 drop guard | 孙进程也被杀（用 `tasklist` 按映像名 + 启动时间判断，或让孙进程写一个心跳文件、断言心跳停止） |

**C 手动（Windows，必须做，写进 commit message）**：
1. 本地 AI 模式开局后**直接点窗口 X** → 2 秒内任务管理器无 `tcp_host.exe`、`official.exe`、`python.exe`（本局拉起的）。
2. 对局中让客户端 panic（临时加一个调试快捷键或用 `SHOWME_PANIC_AT_TICK` 环境变量，测完删掉）→ 同上。
3. 启动失败路径：删掉 `target/release/official.exe` 后开局 → 报错，且无残留宿主。

### L6 启动后台化

| 测试 | 断言 |
|---|---|
| `launcher::tests::test_wait_until_cancelled` | 另一线程 50 ms 后置 cancel；`wait_until(|| false, 5s, &cancel)` 在 ≤ 150 ms 返回 `Err(Cancelled)` |
| `launcher::tests::test_wait_until_timeout` | `wait_until(|| false, 100ms, ..)` 返回 `Err(Timeout)`，耗时 ∈ [100, 250] ms |
| `launcher::tests::test_wait_until_success` | 条件第 3 次调用为真 → `Ok(())` |
| `launcher::tests::test_launch_msgs_are_send` | 编译期断言 `fn assert_send<T: Send>() {}; assert_send::<LaunchMsg>();` |

**C 手动**：开局过程中窗口可拖动，显示阶段文案；点"取消"后 3 秒内回到菜单且无残留进程（配合 L5 检查）。

### L7 端口回报

| 测试 | 断言 |
|---|---|
| `tcp_host::tests::test_listening_line_format` | `listening_line("127.0.0.1:54321".parse().unwrap()) == "LISTENING 127.0.0.1:54321"` |
| `launcher::tests::test_parse_listening_line` | 正常行 → `Some(54321)`；`"[host] tick 200…"` → None；`"LISTENING abc"` → None |
| `tcp_host` 集成 | `run_tcp_host(listen="127.0.0.1:0", ..)` 在另一线程运行，测试从其输出（把 stdout 写入改为可注入的 `Write`）读到端口并能连上 |
| Python `--self-check` | `parse_listening("LISTENING 127.0.0.1:5")` == 5 |

**C 手动**：同时开两个客户端各开一局，均能正常开局（端口不冲突）。

### L8 LLM 检测并发读

| 测试 | 断言 |
|---|---|
| `llm::tests::test_run_and_capture_no_deadlock` | 子进程先往 stderr 写 100 000 字节再 `print('ok')`：2 秒内返回 `stdout == "ok"`，stderr 尾部长度 ≤ 4096。无 Python 时 `#[ignore]` 并在测试名注释写"需要 Python 3"（Windows CI 已安装 Python，会跑） |
| `llm::tests::test_run_and_capture_timeout` | 子进程 sleep 10 秒，timeout 200 ms → Err 且子进程已被杀 |

### L9 档案路径

| 测试 | 输入 | 期望 |
|---|---|---|
| `test_profiles_path_windows` | `profiles_path_for(Os::Windows, "C:\\Users\\a\\AppData\\Roaming", None)` | `C:\Users\a\AppData\Roaming\show-me-your-ai\llm_profiles.json` |
| `test_profiles_path_mac` / `linux` / `linux_xdg` | 原有用例 | 不变 |
| `test_pretty_path_windows` | `pretty_path_for(上面的路径, Os::Windows, appdata)` | `%APPDATA%\show-me-your-ai\llm_profiles.json` |
| `test_save_retries_rename_once` | 把 rename 抽成可注入闭包；第一次返回 `PermissionDenied`、第二次 Ok | `save` 返回 Ok，闭包被调用 2 次 |
| `test_save_reports_path_on_failure` | rename 两次都失败 | Err 文案包含目标路径 |

**C 手动（Windows）**：保存档案后文件出现在 `%APPDATA%\show-me-your-ai\`；模态底部显示 `%APPDATA%\...`；勾选"记住密钥"时看到明文提示。

### L10 字体与 l10n

| 测试 | 断言 |
|---|---|
| `l10n::tests::test_all_keys_have_both_languages` | 遍历文案表，每个 key 的 zh/en 都非空 |
| `l10n::tests::test_font_candidates_include_windows` | 抽出 `fn font_candidates(os, windir: Option<&str>) -> Vec<PathBuf>`；Windows 下包含 `<windir>\Fonts\simhei.ttf` 等 |
| 静态检查（reviewer 执行） | `Select-String -Path crates/client/src/*.rs -Pattern '"[^"]*[\u4e00-\u9fff]'` 的结果只剩注释、日志（`eprintln!/println!`）与 `l10n.rs` 表本身 |

**C 手动（Windows）**：中文界面下侧栏、状态栏、悬停提示、错误提示无方块字；切英文后同样无中文残留。用 `client --demo --shot-dir out/shots` 出 2 张图（中/英），缩到长边 720 后人工看一次。

### L11 CI

| 验收项 | 通过标准 |
|---|---|
| 新开 PR | Linux `test` 与 `windows` 两个 job 都运行且通过 |
| 只改 `docs/**` 的 push 到 main | 不触发 CI（`paths-ignore` 生效） |
| 同一分支连续 push 两次 | 前一次运行被取消（`concurrency` 生效） |
| `overflow-checks = true` | `cargo test --release --workspace` 全绿；若有溢出 panic，单独开 Task 修复，不在 L11 里绕过 |
| Release 回归步骤 | `regression_m0/m1/m2` 在 release 下通过 |

### L12 批量脚本健壮性

| 自测（`--self-check`） | 断言 |
|---|---|
| `parse_end_state` 正常终局行 | 返回 dict，含 winner/reason 字段 |
| `parse_end_state` 未终局行（`end_state: null`） | 返回 None |
| `parse_end_state` reason 文本含 "none" | 不误判为未终局 |
| `run_one` 异常隔离 | 用 monkeypatch 让 `run_one` 抛异常的包装函数返回 `status == "error"`，汇总函数对混合结果（1 成功 + 1 错误）输出两行 |

**C 手动**：`--seeds 1 2 3 4 --jobs 4` 中途手动删掉某局输出目录造成异常 → 其他 3 局结果仍写入 `out/analysis/`。

### P3 批次验收

| 层 | 命令 / 动作 | 通过标准 |
|---|---|---|
| A | `cargo test --workspace`（过滤命令同 P1） | 全绿 |
| A | `python scripts/_platform.py`、`python scripts/run_multi_matches.py --self-check`、两个 Bot `--selftest` | 全部退出码 0 |
| A | CI：Linux + Windows job | 全绿 |
| B | Windows 本机：`python scripts/run_multi_matches.py --seeds 1 2 --jobs 2 --speed 20` | 跑完，`out/analysis/` 有 2 局报告 |
| C | Windows 本机三种开局：人 vs 新手 AI、人 vs Python 示例、本地 AI 检测（可用 `run_llm_match.py --mock` 的假端点） | 都能开局；关窗口后无残留进程；中文显示正常 |

## P3 完成检查

- [ ] Windows 本机：`cargo build --release --workspace` 后，启动器能开 1v1（人 vs 新手）、Python 示例对手、本地 AI 检测三种局；关窗口后无残留进程。
- [ ] Windows 本机：`python scripts/run_multi_matches.py --seeds 1 2 --jobs 2 --speed 20` 跑完并产出 `out/analysis/`。
- [ ] CI 在 PR 上 Linux + Windows 两个 job 都绿。
- [ ] HANDOFF 更新：Python 解释器探测规则、`SHOWME_PYTHON`、档案路径、端口自动分配。
