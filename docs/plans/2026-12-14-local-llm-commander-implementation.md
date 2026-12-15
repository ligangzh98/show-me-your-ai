# 本地 LLM 全权代打 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让菜单能在开局前配置并检测一个本地 OpenAI 兼容模型，开局后由该模型**全权**指挥玩家席位（席位 1），玩家以旁观身份看它打。

**Architecture:** 启动器（`crates/client`）新增「我的席位 = 本地 AI」与配置模态，档案存用户配置目录；检测与对局都由独立的 Python Bot（`bots/llm_commander`）走现有公开 NDJSON 协议完成，客户端只负责拉起进程、把 Bot 的 stdout 摘要画在底部。引擎、协议、哈希、日志、回放**零改动**。

**Tech Stack:** Rust 2021 + macroquad 0.4（客户端，无新依赖）；Python 3 标准库（`socket`/`json`/`urllib.request`/`threading`/`tomllib`，无第三方包）；测试沿用 `docs/测试规约.md` 的分层与命名。

**Spec:** `docs/superpowers/specs/2026-12-14-local-llm-commander-design.md`（已批准）。计划与 spec 冲突以 spec 为准；spec 未写死的实现细节以本计划为准。

---

## Global Constraints

（每条任务隐含本节；值取自 spec，禁止随手改）

- **不改引擎/协议/哈希/日志/回放**：不新增协议字段 → `ENGINE_VERSION` / `PROTOCOL` / world hash domain / `LOG_FORMAT` 全部不升。
- 1v1 席位约定：官方 AI 占席位 0，**玩家位 = 席位 1**（本地 AI 模式即 Bot 占 1），旁观席位 **8**（`>= seats`）。
- 本地 AI 模式：`host --seats 2` + `official --slot 0` + `python3 bots/llm_commander/main.py --slot 1` + 客户端以 `Role::Spectator, slot 8` 接入。
- **就绪闸门 = 客户端先以旁观身份连上**（沿用现有 150 × 150 ms 握手重试），然后才拉起两个 Bot；不改宿主、不给 `official` 加重试。
- **开局看门狗 20 s**：拉起 Bot 后 20 s 内没有 `tick ≥ 1` 的观察帧，或任一子进程退出 → 杀全部子进程回菜单并显示原因。
- 单轮 LLM 请求超时 **15 s**；**连续 3 轮**失败 → Bot `exit(2)`（最坏 ≈45 s）→ 宿主按 `disconnect` 判负。
- 检测：`GET {base}/models`（5 s）+ `POST {base}/chat/completions`（10 s）→ 客户端 25 s 看门狗；**菜单帧循环绝不阻塞**。
- 配置：`~/Library/Application Support/show-me-your-ai/llm_profiles.json`（macOS）/ `$XDG_CONFIG_HOME/show-me-your-ai/…`（Linux）/ `./out/llm_profiles.json`（无 HOME 兜底）。**0600 + 原子写（tmp + rename）**；文件名与路径**永不进仓库**。
- 密钥：**不进 argv**（走环境变量 `LLM_API_KEY`）、不进日志、不进 `--check` 输出；界面掩码显示。
- 名称：去空白后 **1–24 字符**、无控制字符、档案内唯一；**不做 IME**（可粘贴，键入保证 ASCII）。
- 档案上限 20；重名 = 覆盖，不静默新建。
- Python Bot 只用标准库；`cargo test --workspace` 不新增 Python 依赖。
- 客户端新增 `serde` + `serde_json`（依赖图里已有，仅用于档案文件；HTTP 仍只在 Python 侧）。
- 模型可用 op（全权）：`build / place / train / mine / move / attack / stop / deploy / cancel_deploy / repair / sell / set_primary`；**不给** `SetSpeed` / `Resign`。
- **本项目规则：未获用户明确许可前不执行 Commit 步骤**；任务完成即停下汇报。

---

## Review Focus

（spec 隐含、很容易被实现漏掉的失败模式；每条已折入对应任务的测试）

1. **粘贴「多行 + 控制字符 + 超长」文本**：期望是清洗成单行并截断，而不是把换行写进配置 JSON 或让 UI 卡死。→ Task 3 `test_paste_strips_control_and_truncates`、Task 1 `test_save_load_round_trip_with_unicode_name`。
2. **`--check` 子进程卡住不退出**：期望 25 s 看门狗真的 kill，菜单回到「检测失败：超时」，而不是永远「检测中」。→ Task 2 `test_check_expired_after_watchdog`、Task 4 手动验证项。
3. **端点返回 200 但不是 OpenAI 格式**（反向代理页 / HTML 错误页）：期望给出「不是 OpenAI 兼容端点」的提示，不 panic、不把整页 HTML 当模型名。→ Task 11 `test_check_rejects_html_body`。
4. **Bot 掉线后底部面板仍显示旧决策**：期望面板显示「AI 已掉线 + 原因」。→ Task 6 `test_ai_panel_state_reports_dead`、Task 10 `test_failure_policy_exits_after_three`。
5. **配置目录不可写**（只读 HOME / 沙箱）：期望保存失败有提示，但**本局仍能用临时配置开局**。→ Task 1 `test_save_fails_when_parent_is_file`、Task 4 `test_start_allowed_with_temp_config_when_save_fails`。

---

## 并行开发与合并顺序（重要）

当前主工作树（`/Users/lynn/Desktop/Projects/ligangzh98/show-me-your-ai`，分支 `multi-seat-5p`）有另一个 agent 在做**多席位**，改动集中在
`crates/engine/**`、`crates/protocol/**`、`bots/official/**`、`crates/bot_sdk/**`，以及 `crates/client/src/{main,ui}.rs` 的小幅改动。

本计划在**独立 worktree** 里执行：`/Users/lynn/.local/share/opencode/worktree/ecc697/local-llm-commander`，分支 `feat/local-llm-commander`，基点 `36e3f6e`。

**交集文件（合并时唯一可能冲突的地方）**

- `crates/client/src/main.rs`（本计划：`prepare_game` 分支、`Cfg.llm`、`Net.ai_*`）
- `crates/client/src/ui.rs`（本计划：`draw_ai_panel`）
- `crates/client/src/menu.rs`（本计划：新「我的席位」行 + 配置模态 + `Launch` 新字段；**多席位计划也会给 `Launch` 加模式/席位数/队伍字段** → 这里冲突概率最高）
- `crates/client/src/l10n.rs`（本计划只加文案键，纯追加）

**冲突处理原则**：两边的改动都是**追加型**（新字段、新分支、新键），合并时按语义各留一份即可，不要重排既有行。

**降低冲突的硬要求**：`prepare_game` 里现有行能不动的就不动——新逻辑尽量放进 `llm.rs` 的纯函数与 `prepare_game` 末尾的新分支；`Net` 新字段由 `spawn_io` / `spawn_embedded` 两处各加一行 `ai_lines: Arc::new(Mutex::new(VecDeque::new())), ai_dead: Arc::new(Mutex::new(None))` 初始化（不要为它重构构造点）。

**合并顺序**：多席位先合 → 本分支 rebase 到其 HEAD → 解决上述两处冲突 → 再全量测试。

---

## File Structure

**新建**

- `crates/client/src/llm.rs` —— 档案存储（`LlmProfile`/`ProfileStore`）、检测状态机与子进程句柄、Bot/CBot 命令行拼装。全部纯函数优先，IO 收在薄封装里。
- `bots/llm_commander/protocol.py` —— NDJSON 编解码 + 握手 + 观察解码（自 `bots/examples/python_miner/main.py` 移植，保留其严格整数与 scale 口径）。
- `bots/llm_commander/rules.py` —— 读 `data/factions/first.toml`（`tomllib`，缺失时内置兜底解析），条目名 ↔ `ItemId`。
- `bots/llm_commander/commander.py` —— 状态摘要、prompt 渲染、模型输出解析与校验、失败策略、决策摘要行。
- `bots/llm_commander/main.py` —— CLI、`--check` 模式、read/decide 线程、日志、`--selftest`。
- `bots/llm_commander/README.md` —— 用法（含 Ollama 一行命令）。
- `scripts/run_llm_match.py` —— 假 OpenAI 端点 + 无头对局冒烟 + `--report` 可打性报告。

**修改**

- `crates/client/src/{main,menu,ui,l10n}.rs` —— 菜单行/模态、开局编排、Bot stdout 面板、文案键。
- `README.md`、`docs/AGENT_HANDOFF.md`、`scripts/README.md` —— 用法与交接一行。

---

## Task 1: 档案存储（路径 / 校验 / 原子写 / 0600）

**Files:**
- Create: `crates/client/src/llm.rs`
- Modify: `crates/client/src/main.rs`（`mod llm;`）、`crates/client/Cargo.toml`（加 `serde = { version = "1", features = ["derive"] }`、`serde_json = "1"`）
- Test: `crates/client/src/llm.rs` 的 `#[cfg(test)] mod tests`

**Interfaces:**
- Produces:
  - `pub struct LlmProfile { pub name: String, pub base_url: String, pub model: String, pub api_key: String, pub remember_key: bool, pub cadence_secs: u64 }`（`Clone + Debug + PartialEq`）
  - `pub struct ProfileStore { pub profiles: Vec<LlmProfile>, pub selected: Option<String> }`（`Default + Clone + Debug`）
  - `pub enum Os { Mac, Linux }`
  - `pub fn profiles_path_for(os: Os, home: &str, xdg: Option<&str>) -> PathBuf`
  - `pub fn profiles_path() -> PathBuf`（读 `HOME` / `XDG_CONFIG_HOME` / `cfg!(target_os)`，无 HOME → `./out/llm_profiles.json`）
  - `pub fn validate_name(raw: &str) -> Result<String, String>`（trim 后 1–24 个 `chars`，无 `char::is_control`）
  - `impl ProfileStore { pub fn load(path: &Path) -> (Self, Option<String>); pub fn save(&self, path: &Path) -> Result<(), String>; pub fn upsert(&mut self, p: LlmProfile) -> Result<(), String>; pub fn remove(&mut self, name: &str) -> bool; pub fn selected_profile(&self) -> Option<&LlmProfile> }`
  - `pub const MAX_PROFILES: usize = 20;`
- Consumes: 无。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn test_validate_name_trims_and_limits() {
    assert_eq!(validate_name("  qwen  ").unwrap(), "qwen");
    assert!(validate_name("").is_err());
    assert!(validate_name(&"x".repeat(25)).is_err());
}

#[test]
fn test_validate_name_rejects_control() {
    assert!(validate_name("a\nb").is_err());
    assert!(validate_name("a\tb").is_err());
}

#[test]
fn test_upsert_replaces_same_name_and_caps_list() {
    let mut s = ProfileStore::default();
    s.upsert(prof("a", "http://h/v1", "m")).unwrap();
    s.upsert(prof("a", "http://h2/v1", "m2")).unwrap();
    assert_eq!(s.profiles.len(), 1);
    assert_eq!(s.profiles[0].base_url, "http://h2/v1");
    for i in 0..MAX_PROFILES {
        s.upsert(prof(&format!("p{i}"), "http://h/v1", "m")).unwrap();
    }
    assert!(s.upsert(prof("overflow", "http://h/v1", "m")).is_err());
}

#[test]
fn test_save_load_round_trip_with_unicode_name() {
    let dir = tempdir();
    let path = dir.join("llm_profiles.json");
    let mut s = ProfileStore::default();
    s.upsert(prof("本地 Qwen", "http://127.0.0.1:11434/v1", "qwen2.5:14b")).unwrap();
    s.selected = Some("本地 Qwen".into());
    s.save(&path).unwrap();
    let (back, warn) = ProfileStore::load(&path);
    assert!(warn.is_none());
    assert_eq!(back, s);
}

#[test]
fn test_load_corrupt_json_returns_empty_with_warning() {
    let dir = tempdir();
    let path = dir.join("llm_profiles.json");
    std::fs::write(&path, "{ not json").unwrap();
    let (s, warn) = ProfileStore::load(&path);
    assert!(s.profiles.is_empty());
    assert!(warn.is_some());
    assert!(path.exists(), "损坏文件不得被删除");
}

#[test]
fn test_save_fails_when_parent_is_file() {
    let dir = tempdir();
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, "x").unwrap();
    let path = blocker.join("llm_profiles.json");
    let s = ProfileStore::default();
    assert!(s.save(&path).is_err());
}

#[test]
fn test_profiles_path_shapes() {
    assert_eq!(
        profiles_path_for(Os::Mac, "/Users/me", None),
        PathBuf::from("/Users/me/Library/Application Support/show-me-your-ai/llm_profiles.json")
    );
    assert_eq!(
        profiles_path_for(Os::Linux, "/home/me", Some("/cfg")),
        PathBuf::from("/cfg/show-me-your-ai/llm_profiles.json")
    );
}

#[cfg(unix)]
#[test]
fn test_save_sets_0600() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir();
    let path = dir.join("llm_profiles.json");
    ProfileStore::default().save(&path).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}
```

- [ ] **Step 2: 运行确认失败**

Run: `cargo test -p client llm:: 2>&1 | grep -E "error\[|FAILED|test result"` → 编译失败（`validate_name` 未定义）。

- [ ] **Step 3: 实现 `crates/client/src/llm.rs`**

- JSON 用 `serde::{Serialize, Deserialize}`（先在 `crates/client/Cargo.toml` 加 `serde` / `serde_json`，两 crate 已在依赖图中）。
- `save`：`create_dir_all(parent)`（0700，unix 下显式 `set_permissions`）→ 写 `path.with_extension("json.tmp")` → unix `set_permissions(0o600)` → `rename`。
- `load`：文件不存在 → 空 store、无 warn；解析失败 → 空 store + `Some("配置读取失败：…")`，**不删文件**；`version != 1` → 空 store + warn。
- `upsert`：`validate_name` → 同名替换（保留位置）→ 否者 push；`len() > MAX_PROFILES` 时拒（返回 Err 且不改动）。

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p client llm:: 2>&1 | grep -E "test result|FAILED"` → 全部 PASS。

- [ ] **Step 5: Commit**
`git add crates/client/src/llm.rs crates/client/src/main.rs && git commit -m "feat(client): llm profile store with 0600 atomic writes"`（未获许可则跳过）。

---

## Task 2: 检测状态机（解析 / 命令行 / 看门狗）

**Files:**
- Modify: `crates/client/src/llm.rs`
- Test: 同文件 `#[cfg(test)] mod tests`

**Interfaces:**
- Produces:
  - `pub enum CheckState { NotConfigured, Unchecked, Checking, Ready { model: String, latency_ms: u64 }, Failed { error: String, hint: String } }`（`Clone + Debug + PartialEq`）
  - `pub struct CheckReport { pub ok: bool, pub model: String, pub latency_ms: u64, pub step: String, pub error: String, pub hint: String }`
  - `pub fn parse_check_line(line: &str) -> CheckReport`（**永不 panic**：非 JSON / 缺字段 → `ok:false, step:"client", error:"检测输出无法解析"`）
  - `pub fn check_argv(base_url: &str, model: &str) -> Vec<String>` → `["bots/llm_commander/main.py","--check","--base-url",<base_url>,"--model",<model>]`
  - `pub fn check_env(api_key: &str) -> Vec<(String, String)>` → 空 key → `[]`，否则 `[("LLM_API_KEY".into(), key.into())]`
  - `pub enum CheckOutcome { Report(CheckReport), Timeout, SpawnFailed(String) }`
  - `pub const CHECK_WATCHDOG: Duration = Duration::from_secs(25);`
  - `pub fn check_expired(elapsed: Duration) -> bool`
  - `pub struct CheckHandle { pub rx: std::sync::mpsc::Receiver<CheckOutcome>, pub started: Instant, pub child: Child }`
  - `pub fn start_check(base_url: &str, model: &str, api_key: &str) -> Result<CheckHandle, String>`
  - `impl CheckHandle { pub fn poll(&mut self) -> Option<CheckOutcome>; }`（超时 → kill 子进程并返回 `Timeout`）
  - `impl CheckState { pub fn apply(&mut self, out: CheckOutcome); }`
- Consumes: Task 1 的类型。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn test_parse_check_line_ok_and_fail() {
    let ok = parse_check_line(r#"{"ok":true,"model":"qwen2.5:14b","latency_ms":318,"json_ok":true}"#);
    assert!(ok.ok);
    assert_eq!(ok.model, "qwen2.5:14b");
    assert_eq!(ok.latency_ms, 318);

    let bad = parse_check_line(r#"{"ok":false,"step":"connect","error":"refused","hint":"ollama serve"}"#);
    assert!(!bad.ok);
    assert_eq!(bad.step, "connect");
    assert_eq!(bad.hint, "ollama serve");
}

#[test]
fn test_parse_check_line_garbage_is_a_failure_not_a_panic() {
    for line in ["", "not json", "{}", "[1,2]"] {
        let r = parse_check_line(line);
        assert!(!r.ok);
        assert_eq!(r.step, "client");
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
    assert_eq!(check_env("sk-1"), vec![("LLM_API_KEY".to_string(), "sk-1".to_string())]);
}

#[test]
fn test_check_expired_after_watchdog() {
    assert!(!check_expired(Duration::from_millis(24_000)));
    assert!(check_expired(Duration::from_millis(25_000)));
}

#[test]
fn test_check_state_applies_outcomes() {
    let mut s = CheckState::NotConfigured;
    s.apply(CheckOutcome::Report(parse_check_line(r#"{"ok":true,"model":"m","latency_ms":12}"#)));
    assert!(matches!(s, CheckState::Ready { .. }));
    s.apply(CheckOutcome::Timeout);
    assert!(matches!(s, CheckState::Failed { .. }));
}

#[cfg(unix)]
#[test]
fn test_poll_kills_child_on_timeout() {
    let child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    let (_tx, rx) = std::sync::mpsc::channel();
    let mut h = CheckHandle { rx, started: Instant::now() - Duration::from_secs(26), child };
    assert_eq!(h.poll(), Some(CheckOutcome::Timeout));
}
```

- [ ] **Step 2: 运行确认失败** → 编译失败（`parse_check_line` 未定义）。

- [ ] **Step 3: 实现**

- `start_check`：`Command::new("python3").args(check_argv(..)).envs(check_env(..)).stdout(Stdio::piped())...spawn()`，线程里 `read_line` 首行 → `parse_check_line` → `rx.send(Report)`；spawn 失败 → `SpawnFailed`。
- 子进程 stderr 丢弃（`Stdio::null()`），避免污染终端。
- `poll`：先 `try_recv`；无结果且 `check_expired(started.elapsed())` → `child.kill()` → `Timeout`。

- [ ] **Step 4: 运行确认通过** → 全部 PASS。

- [ ] **Step 5: Commit**（未获许可跳过）

---

## Task 3: 配置表单（纯函数：编辑 / 上限 / 开场闸门）

**Files:**
- Modify: `crates/client/src/menu.rs`
- Test: `crates/client/src/menu.rs` 的 `mod tests`

**Interfaces:**
- Produces:
  - `pub enum MySeat { Human, LocalAi }`（`Clone + Copy + PartialEq + Eq`）
  - `pub struct LlmLaunch { pub base_url: String, pub model: String, pub api_key: String, pub cadence_secs: u64, pub profile_name: Option<String> }`
  - `pub enum Field { Name, BaseUrl, Model, ApiKey }`
  - `pub struct AiForm { pub name: String, pub base_url: String, pub model: String, pub api_key: String, pub remember_key: bool, pub cadence_secs: u64 }`（`Clone + Default`）
  - `pub fn field_text(f: &AiForm, fld: Field) -> &str` / `pub fn field_text_mut(f: &mut AiForm, fld: Field) -> &mut String`
  - `pub fn field_limit(fld: Field) -> usize`（`Name` 24，其余 200）
  - `pub fn apply_char(f: &mut AiForm, fld: Field, ch: char)`
  - `pub fn backspace(f: &mut AiForm, fld: Field)`
  - `pub fn paste(f: &mut AiForm, fld: Field, text: &str)`（过滤 `is_control`、截断到 `field_limit`，按 `chars` 计）
  - `pub fn form_from_profile(p: &LlmProfile) -> AiForm`
  - `pub fn profile_from_form(f: &AiForm) -> Result<LlmProfile, String>`（`validate_name` + `remember_key`）
  - `pub enum BlockReason { NeedFields, NeedCheck, Checking, CheckFailed }`
  - `pub fn start_blocked_reason(seat: MySeat, form: &AiForm, check: &CheckState) -> Option<BlockReason>`
  - `Launch` 增字段：`pub my_seat: MySeat, pub llm: Option<LlmLaunch>`
- Consumes: Task 1 `validate_name` / `LlmProfile`，Task 2 `CheckState`。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn test_apply_char_and_backspace_are_char_safe() {
    let mut f = AiForm::default();
    apply_char(&mut f, Field::Name, 'a');
    apply_char(&mut f, Field::Name, '中');
    assert_eq!(f.name, "a中");
    backspace(&mut f, Field::Name);
    assert_eq!(f.name, "a");
}

#[test]
fn test_field_limit_truncates() {
    let mut f = AiForm::default();
    for _ in 0..30 { apply_char(&mut f, Field::Name, 'x'); }
    assert_eq!(f.name.chars().count(), 24);
}

#[test]
fn test_paste_strips_control_and_truncates() {
    let mut f = AiForm::default();
    paste(&mut f, Field::BaseUrl, "http://h/v1\n\t ");
    assert_eq!(f.base_url, "http://h/v1 ");
    assert!(!f.base_url.contains('\n'));

    let mut g = AiForm::default();
    paste(&mut g, Field::ApiKey, &"k".repeat(400));
    assert_eq!(g.api_key.len(), 200);
}

#[test]
fn test_start_blocked_reason_matrix() {
    let mut f = AiForm { base_url: "http://h/v1".into(), model: "m".into(), ..Default::default() };
    assert_eq!(start_blocked_reason(MySeat::Human, &f, &CheckState::NotConfigured), None);
    assert_eq!(start_blocked_reason(MySeat::LocalAi, &f, &CheckState::Unchecked), Some(BlockReason::NeedCheck));
    assert_eq!(start_blocked_reason(MySeat::LocalAi, &f, &CheckState::Checking), Some(BlockReason::Checking));
    assert_eq!(start_blocked_reason(MySeat::LocalAi, &f, &CheckState::Ready { model: "m".into(), latency_ms: 1 }), None);
    assert_eq!(start_blocked_reason(MySeat::LocalAi, &f, &CheckState::Failed { error: "x".into(), hint: "".into() }), Some(BlockReason::CheckFailed));
    f.model.clear();
    assert_eq!(start_blocked_reason(MySeat::LocalAi, &f, &CheckState::Unchecked), Some(BlockReason::NeedFields));
}

#[test]
fn test_start_allowed_with_temp_config_when_save_fails() {
    // remember_key=false 的表单不进档案，但开局闸门只看表单与检测状态。
    let f = AiForm { base_url: "http://h/v1".into(), model: "m".into(), remember_key: false, ..Default::default() };
    let ready = CheckState::Ready { model: "m".into(), latency_ms: 5 };
    assert_eq!(start_blocked_reason(MySeat::LocalAi, &f, &ready), None);
    assert!(profile_from_form(&f).is_err(), "未勾记住时不该能落盘");
}
```

- [ ] **Step 2: 运行确认失败** → 编译失败。

- [ ] **Step 3: 实现**（全部纯函数，无 IO）

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p client menu:: 2>&1 | grep -E "test result|FAILED"`

- [ ] **Step 5: Commit**（未获许可跳过）

---

## Task 4: 菜单界面（主行 + 配置模态 + 异步检测接线）

**Files:**
- Modify: `crates/client/src/menu.rs`、`crates/client/src/l10n.rs`
- Test: `crates/client/src/menu.rs` 的 `mod tests`（只测布局与状态，不测绘制）

**Interfaces:**
- Produces:
  - `pub fn modal_rect(sw: f32, sh: f32) -> (f32, f32, f32, f32)` → `((sw-780.0)/2.0, (sh-520.0)/2.0, 780.0, 520.0)`
  - `pub fn modal_field_rect(sw: f32, sh: f32, fld: Field) -> (f32, f32, f32, f32)`（四行固定偏移：`Name`/`BaseUrl`/`Model`/`ApiKey`）
  - `pub fn modal_button_rect(sw: f32, sh: f32, which: ModalButton) -> (f32, f32, f32, f32)`，`pub enum ModalButton { Prev, Next, Save, Delete, Check, Close }`
  - `pub fn modal_dirty(form: &AiForm, saved: Option<&LlmProfile>) -> bool`
  - `pub struct AiModalState { pub open: bool, pub form: AiForm, pub focus: Option<Field>, pub check: CheckState, pub handle: Option<CheckHandle>, pub pending_start: bool, pub error: Option<String>, pub saved: Option<LlmProfile>, pub store: ProfileStore }`
  - `menu::run` 返回值里的 `Launch` 带 `my_seat` 与 `llm`。
  - l10n 新键：`"my_seat" / "me" / "local_ai" / "configure" / "ai_profiles" / "name" / "base_url" / "model" / "api_key" / "remember_key" / "cadence" / "check" / "checking" / "ready_badge" / "not_checked" / "not_configured" / "check_failed" / "save" / "delete" / "ai_panel" / "ai_dead"`（中英各一条）。
- Consumes: Task 1–3。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn test_modal_rect_centered() {
    let (x, y, w, h) = modal_rect(1280.0, 720.0);
    assert_eq!((x, y, w, h), (250.0, 100.0, 780.0, 520.0));
}

#[test]
fn test_modal_fields_do_not_overlap() {
    let (x, y, ..) = modal_field_rect(1280.0, 720.0, Field::Name);
    let (x2, y2, ..) = modal_field_rect(1280.0, 720.0, Field::BaseUrl);
    assert!(x2 >= x + 100.0 && y2 > y);
}

#[test]
fn test_modal_dirty_tracks_form_vs_saved() {
    let p = LlmProfile { name: "a".into(), base_url: "http://h/v1".into(), model: "m".into(), api_key: "".into(), remember_key: true, cadence_secs: 3 };
    let mut f = form_from_profile(&p);
    assert!(!modal_dirty(&f, Some(&p)));
    f.model = "m2".into();
    assert!(modal_dirty(&f, Some(&p)));
    assert!(modal_dirty(&f, None));
}
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**

- 主菜单「对手」行之后插入「我的席位」行：左右按钮与「配置…」按钮；右侧徽标文字取 `CheckState`。
- 模态：`panel` + 行 + 输入框（聚焦画高亮框与光标）+ 「记住密钥」勾选框 + 检测按钮/状态行 + 提示语；`Esc` 关闭（`modal_dirty` → 显示「未保存，丢弃？」确认行，再按一次 Esc 关闭）。
- 键盘：`get_char_pressed` 走 `apply_char`（聚焦框）；`KeyCode::Backspace` → `backspace`；`KeyCode::Tab` 轮转聚焦；`KeyCode::Enter` 在模态内 = 检测；粘贴：`macroquad::miniquad::window::clipboard_get()`，`Cmd/Ctrl+V` 或 `KeyCode::V + is_key_down(KeyCode::LeftControl/RightControl/SuperKey)` → `paste`。
- 检测接线：点「检测」→ `start_check` → `check = Checking`；每帧 `handle.poll()` → `check.apply(..)`、清 `handle`；`pending_start` 且离开 `Checking` → 若 Ready 则直接把 `Launch` 返回给 `app`（`run` 返回 `Some(Launch)`），否则 `error = Some(msg)` 并停在模态。
- 任一字段变化 → `check = Unchecked`（`Checking` 时不允许改字段：输入框只读或忽略输入，二者择一，写进代码注释）。
- 开始按钮：`start_blocked_reason` 为 `None` 直接开局；为「请先检测」→ 自动 `start_check` 并置 `pending_start`；为其它原因 → 状态行显示原因、不开局。
- 档案：「保存」走 `profile_from_form` + `store.upsert` + `store.selected = Some(name)` + `store.save(profiles_path())`，失败只显示 `error`，**不影响**开局；「删除」删除当前档案并保存；`< >` 切换档案并 `form_from_profile`。
- 「节奏」行：`< >` 在 `[2, 3, 5, 10]` 秒之间循环，写回 `form.cadence_secs`。
- 检测状态行：Ready 显示「✓ 已连通 · {latency_ms} ms · {model}」；Failed 显示 `error` + `hint`（两行，超宽截断）。

- [ ] **Step 4: 运行确认通过** + 手动验证

Run: `cargo test -p client menu::` → PASS
手动：`cargo run -p client --release`（菜单）→ 模态里改地址、粘贴、勾记住、保存、删除、检测一个**不存在的端口**（应为「连接失败」而不是卡死）。

- [ ] **Step 5: Commit**（未获许可跳过）

---

## Task 5: 开局编排（旁观闸门 / 看门狗 / Bot 启动）

**Files:**
- Modify: `crates/client/src/main.rs`、`crates/client/src/llm.rs`（拼装参数）
- Test: `crates/client/src/llm.rs` 的 `mod tests`、`crates/client/src/main.rs` 的 `mod tests`（若有）

**Interfaces:**
- Produces（`llm.rs`）:
  - `pub fn llm_bot_argv(addr: &str, meta: &str, map: &str, cadence: u64, log: &str) -> Vec<String>` → `["bots/llm_commander/main.py","--addr",addr,"--slot","1","--meta",meta,"--map",map,"--cadence",<n>,"--log",log]`
  - `pub enum WatchVerdict { Continue, Timeout, ChildExited(i32) }`
  - `pub fn watch_verdict(elapsed: Duration, saw_frame: bool, child_exit: Option<i32>) -> WatchVerdict`
  - `pub const START_WATCHDOG: Duration = Duration::from_secs(20);`
- Produces（`main.rs`）:
  - `Cfg.llm: Option<LlmLaunch>`（`None` = 我自己玩）
  - `Net.ai_lines: Arc<Mutex<VecDeque<String>>>`、`Net.ai_dead: Arc<Mutex<Option<String>>>`
  - `fn spawn_ai_bot(addr: &str, meta: &Path, map: &Path, launch: &LlmLaunch, log: &Path) -> Result<Child, String>`
  - `fn wait_first_frame(net: &Net, children: &mut Vec<Child>) -> Result<(), String>`
- Consumes: Task 1–4。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn test_llm_bot_argv_shape() {
    let a = llm_bot_argv("127.0.0.1:9", "out/m.handshake.json", "data/maps/field_96.toml", 3, "out/llm/x.log");
    assert_eq!(a[0], "bots/llm_commander/main.py");
    assert_eq!(a[a.len() - 1], "out/llm/x.log");
    assert!(a.windows(2).any(|w| w == ["--slot", "1"]));
}

#[test]
fn test_watch_verdict() {
    assert_eq!(watch_verdict(Duration::from_secs(3), true, None), WatchVerdict::Continue);
    assert_eq!(watch_verdict(Duration::from_secs(21), false, None), WatchVerdict::Timeout);
    assert_eq!(watch_verdict(Duration::from_secs(2), false, Some(2)), WatchVerdict::ChildExited(2));
}
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**

- `prepare_game` 末尾按 `launch.my_seat` 分支；**不动既有「我自己」路径的语句顺序**。
- LLM 路径顺序（spec §5.4）：起 host → 以 `Role::Spectator, slot 8` 握手重试连上（复用现有 150 × 150 ms 循环）→ 起 `official --slot 0` → 起 `spawn_ai_bot`（`LLM_API_KEY` 走 `.env(...)`；`stdout(Stdio::piped())`；`stderr(Stdio::inherit())`）→ `wait_first_frame`。
- 返回的 `Cfg { spectator: true, slot: 8, llm: Some(launch.llm.clone()), .. }`。
- `wait_first_frame`：每 100 ms 采样 `net.obs` 的 `tick`，每帧调用 `watch_verdict(...)`；`Timeout` → `kill_children` + `Err("AI 在 20 秒内没有开局：…")`（附 Bot 日志尾部 3 行）。
- 日志路径：`out/llm/<ts>-seed<seed>.log`，先 `create_dir_all`。

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p client 2>&1 | grep -E "test result|FAILED"`

- [ ] **Step 5: Commit**（未获许可跳过）

---

## Task 6: Bot 输出上屏（捕获 / 环形缓冲 / 底部面板）

**Files:**
- Modify: `crates/client/src/main.rs`、`crates/client/src/ui.rs`
- Test: `crates/client/src/ui.rs` 的 `mod tests`

**Interfaces:**
- Produces（`ui.rs`）:
  - `pub fn push_ai_line(buf: &mut VecDeque<String>, line: String)`（上限 64，超限丢最旧）
  - `pub fn truncate_for_panel(s: &str, max_chars: usize) -> String`
  - `pub enum AiPanelState<'a> { Hidden, Live(&'a VecDeque<String>), Dead { lines: &'a VecDeque<String>, reason: &'a str } }`
  - `pub fn ai_panel_state<'a>(lines: &'a VecDeque<String>, dead: Option<&'a str>, enabled: bool) -> AiPanelState<'a>`
  - `pub fn draw_ai_panel(state: AiPanelState<'_>, lang: Lang, font: Option<&Font>)`（底部左侧、消息条上方，最多 4 行，每行 60 字符截断）
- Produces（`main.rs`）:
  - `fn pump_ai_stdout(child: Child) -> (Arc<Mutex<VecDeque<String>>>, Arc<Mutex<Option<String>>>)`（线程读行、`push_ai_line`；EOF 时记 `Some("进程已退出")`）
- Consumes: Task 5 的 `Net` 字段。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn test_push_ai_line_caps_at_64() {
    let mut b = VecDeque::new();
    for i in 0..70 { push_ai_line(&mut b, format!("{i}")); }
    assert_eq!(b.len(), 64);
    assert_eq!(b.front().unwrap(), "6");
    assert_eq!(b.back().unwrap(), "69");
}

#[test]
fn test_truncate_for_panel_is_char_safe() {
    assert_eq!(truncate_for_panel("abcdef", 3), "abc");
    assert_eq!(truncate_for_panel("中文中文", 3), "中文中");
}

#[test]
fn test_ai_panel_state_reports_dead() {
    let mut b = VecDeque::new();
    push_ai_line(&mut b, "T=1 造电厂".into());
    assert!(matches!(ai_panel_state(&b, Some("AI 掉线"), true), AiPanelState::Dead { .. }));
    assert!(matches!(ai_panel_state(&b, None, false), AiPanelState::Hidden));
    assert!(matches!(ai_panel_state(&b, None, true), AiPanelState::Live(_)));
}
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**

- `prepare_game` 拉起 Bot 后 `pump_ai_stdout`，写入 `Net` 两个字段；`spawn_io` 路径的 `Net` 用 `Default::default()` 填这两个字段。
- `run()` 渲染循环里，`cfg.llm.is_some()` 时取最近 4 行 + dead 原因，调 `draw_ai_panel`（在 `draw_message_bar` 之前画）。
- 面板：`x=12`、`w=sw-SIDEBAR_W-24`、`y = sh - 42 - 8 - rows*16 - 18`；深底 + 细边框；标题行「本地 AI」；dead 时末行红色。

- [ ] **Step 4: 运行确认通过** + 手动：

Run: `cargo test -p client 2>&1 | grep -E "test result|FAILED"`
手动：`scripts/play.sh` → 本地 AI → 假地址（先通过检测是不可能的）→ 用真 Ollama 跑一局，确认底部有决策行。

- [ ] **Step 5: Commit**（未获许可跳过）

---

## Task 7: Python 协议层（移植 + 自检）

**Files:**
- Create: `bots/llm_commander/protocol.py`、`bots/llm_commander/main.py`（本任务只放 `--selftest` 骨架）
- Test: `python3 bots/llm_commander/main.py --selftest`

**Interfaces:**
- Produces（`protocol.py`，签名与 `bots/examples/python_miner/main.py` 同名同义）:
  - `strict_int(v, name)`、`encode_line(obj) -> str`、`decode_line(line) -> dict`
  - `decode_handshake(obj)`、`verify_handshake(local, remote)`、`load_meta(path, slot)`
  - `decode_observation(obj, hs) -> dict`（含 `tick/you/entities/economy/production/pending_placement/ore`；实体含 `id/owner/kind/gx/gy/hp/constructing/primary`）
  - 指令构造：`kind_build/place/train/mine/move/attack/stop/deploy/cancel_deploy/repair/sell/set_primary`
- Consumes: 现有 `python_miner`（直接移植并在文件头注明来源）。

- [ ] **Step 1: 写自检（先失败）**

在 `main.py` 的 `selftest()` 里加断言：

```python
assert decode_line('{"a":1}')["a"] == 1
obs = decode_observation(sample_obs(), hs)
assert obs["entities"][0]["gx"] == 5 and obs["pending_placement"] == [7]
assert kind_place(2, 30, 40) == {"Place": {"item": 2, "at": {"x": 30, "y": 40}}}
assert kind_repair(8, True) == {"Repair": {"building": 8, "on": True}}
```

- [ ] **Step 2: 运行确认失败**

Run: `python3 bots/llm_commander/main.py --selftest` → `ModuleNotFoundError` / 断言失败。

- [ ] **Step 3: 实现移植**（保持严格整数与 scale 解码口径；浮点一律拒）

- [ ] **Step 4: 运行确认通过** → `selftest OK`

- [ ] **Step 5: Commit**（未获许可跳过）

---

## Task 8: 规则表 + 状态摘要 + prompt

**Files:**
- Create: `bots/llm_commander/rules.py`、`bots/llm_commander/commander.py`
- Test: `--selftest`（新增断言）

**Interfaces:**
- Produces（`rules.py`）:
  - `load_rules(map_path) -> dict[str, dict]`（条目名 → `{id, cost, category, produces, power, hp, build_time, footprint, is_refinery, mine_ore}`；读 `<map>/../../factions/first.toml`）
  - `id_to_name(rules) -> dict[int, str]`
  - `load_walk(map_path) -> tuple[int, int, list[list[int]]]`（`w/h/walk`；失败返回 `(0,0,[])`）
- Produces（`commander.py`）:
  - `build_digest(obs, rules, walk, history, map_size) -> str`（spec §5.5 的清单：头部/己方实体/敌方聚合/矿脉/1/2 ASCII/上一轮失败/手册）
  - `render_prompt(digest, rules) -> list[dict]`（`[{"role":"system",...},{"role":"user",...}]`）
  - `parse_model_output(text) -> tuple[list[dict], list[str]]`
  - `validate_commands(cmds, obs, rules) -> tuple[list[dict], list[str]]`（返回协议 kind 列表 + 失败原因）
  - `state_line(tick, kinds, errors) -> str`（stdout 一行摘要）
- Consumes: Task 7 `protocol.py`。

- [ ] **Step 1: 写自检断言**

```python
rules = load_rules("data/maps/field_96.toml")
assert rules["power_plant"]["id"] == 3 and rules["barracks"]["id"] == 6
digest = build_digest(sample_obs(), rules, load_walk("data/maps/field_96.toml"), [], (96, 96))
assert "power_plant" in digest and len(digest) < 12000
msgs = render_prompt(digest, rules)
assert msgs[0]["role"] == "system" and "commands" in msgs[0]["content"]
assert len(msgs[1]["content"]) > 100
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**

- 手册文本含：op 列表 + JSON 例子、条目表（名字/造价/类别/产能/电力）、依赖关系、参考开局（标注「参考，不强制」）。
- 敌方聚合：按 `kind` 计数 + 最近距离（切比雪夫）+ 质心方向（8 方位名）。
- ASCII 图：`walk` 降采样 1/2；矿格来自 `obs["ore"]`（`amount>0`）；己方实体标记 `M`、敌方 `E`。
- 摘要长度上限保护：超过 12000 字符时先裁敌方聚合细节，再裁矿脉，最后裁 ASCII（保持手册完整）。

- [ ] **Step 4: 运行确认通过** → `selftest OK`

- [ ] **Step 5: Commit**（未获许可跳过）

---

## Task 9: 指令解析与校验

**Files:**
- Modify: `bots/llm_commander/commander.py`
- Test: `--selftest`

**Interfaces:**
- Produces: `parse_model_output` / `validate_commands` 的完整行为（见 Task 8 签名）；错误串形如 `"未知条目：foo"`、`"单位 12 不属于本席位"`、`"坐标越界：(300,40)"`、`"attack 目标 77 不在观察里"`。
- Consumes: Task 8。

- [ ] **Step 1: 写自检断言**

```python
cmds, errs = parse_model_output('```json\n{"commands":[{"op":"build","item":"barracks"}]}\n```')
assert errs == [] and cmds[0]["item"] == "barracks"

cmds, errs = parse_model_output("随便说点话")
assert cmds == [] and errs

kinds, errs = validate_commands(
    [{"op": "build", "item": "no_such"}, {"op": "move", "units": [999], "x": 1, "y": 1},
     {"op": "place", "item": "barracks", "x": 300, "y": 40},
     {"op": "attack", "units": [12], "target": 77}],
    sample_obs(), rules)
assert kinds == [] and len(errs) == 4
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**

- 容忍 ```json 包裹、前后闲聊（取第一个 `{`…最后一个 `}`）；仍是 JSON 错误 → `errs`。
- 白名单 op；`units` 必须全部属于 `obs["you"]`；`place` 坐标 `0 <= x < w`；`attack.target` 必须在 `obs["entities"]` 中。
- **不做**资金/放置合法性判断（引擎权威，失败靠观察回喂）。

- [ ] **Step 4: 运行确认通过**

- [ ] **Step 5: Commit**（未获许可跳过）

---

## Task 10: Bot 主循环（线程 / 节流 / 失败策略 / 日志）

**Files:**
- Modify: `bots/llm_commander/main.py`
- Test: `--selftest`（策略与格式化断言）

**Interfaces:**
- Produces:
  - `class FailurePolicy: def __init__(self, max_consecutive=3); def ok(self); def fail(self, reason) -> bool`（返回 True = 应退出）
  - `def call_model(base_url, model, api_key, messages, timeout=15.0) -> tuple[str, str]`（`(content, error)`）
  - `def run(args) -> int`
  - `def main() -> int`
- Consumes: Task 7–9。

- [ ] **Step 1: 写自检断言**

```python
p = FailurePolicy(3)
assert [p.fail("x") for _ in range(2)] == [False, False]
assert p.fail("x") is True
p2 = FailurePolicy(3); p2.fail("x"); p2.ok(); assert p2.fail("x") is False
assert "造" in state_line(1234, [kind_build(3)], [])
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**

- reader 线程：`sock.recv` 累积缓冲、按 `\n` 切行；解码观察 → 覆盖 `latest`（`threading.Lock`）；把发送队列的 kind 转 `PlayerCommand`（`seq` 递增、`tick` 用当前最新帧的 tick）写回 socket。
- decider：主线程循环；`time.sleep(max(0, cadence - elapsed))`；无新帧则跳过本轮（不计数失败）。
- `call_model`：`urllib.request` + `Authorization: Bearer`（key 非空）；`temperature: 0`；超时 15 s；错误返回原因（不含 key）。
- 日志：每轮写 `out/llm/<ts>-seed<seed>.log`：`tick`、失败原因、原始响应的前 4000 字符、发出的 kind 列表；日志里 key 恒为 `***`。
- 连续 3 轮失败 → stderr 打 `AI 掉线：{原因}` → `return 2`。
- EOF → `return 0`。

- [ ] **Step 4: 运行确认通过** + 冒烟

Run: `python3 bots/llm_commander/main.py --selftest`
手动（无模型）：起 `tcp_host` 与 `official` 后，用 `--base-url http://127.0.0.1:1/v1` 起 Bot → 3 轮失败后退出码 2，宿主显示席位 1 掉线。

- [ ] **Step 5: Commit**（未获许可跳过）

---

## Task 11: `--check` 模式 + 假端点自检

**Files:**
- Modify: `bots/llm_commander/main.py`
- Test: `--selftest`（进程内 `http.server`）

**Interfaces:**
- Produces:
  - `def check_endpoint(base_url, model, api_key, timeout_list=5.0, timeout_chat=10.0) -> dict`（成功 `{"ok":true,"model":..,"latency_ms":..,"json_ok":true}`；失败 `{"ok":false,"step":..,"error":..,"hint":..}`）
  - CLI：`--check --base-url <url> [--model <name>]`（结果打一行 JSON 到 stdout）
- Consumes: Task 10 的 HTTP 封装。

- [ ] **Step 1: 写自检断言（起本机假端点）**

```python
srv = start_fake_openai(models=["m1"], chat_body='{"ok":true}')
r = check_endpoint(srv.base_url, "m1", "")
assert r["ok"] is True and r["model"] == "m1"

srv = start_fake_openai(models=["m1"], chat_body="<html>proxy error</html>")
r = check_endpoint(srv.base_url, "m1", "")
assert r["ok"] is False and r["step"] == "chat_json"

srv = start_fake_openai(models=["m1"], status=401)
r = check_endpoint(srv.base_url, "m1", "sk-x")
assert r["ok"] is False and r["step"] == "models"

srv = start_fake_openai(models=["a", "b"], chat_body='```json\n{"ok":true}\n```')
assert check_endpoint(srv.base_url, "b", "")["ok"] is True
assert check_endpoint(srv.base_url, "zzz", "")["step"] == "model_missing"
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**（`http.server.HTTPServer` 起在 `127.0.0.1:0`；用线程 `serve_forever`）

- [ ] **Step 4: 运行确认通过** → `selftest OK`

- [ ] **Step 5: Commit**（未获许可跳过）

---

## Task 12: 冒烟脚本 + 可打性报告 + 文档

**Files:**
- Create: `scripts/run_llm_match.py`
- Modify: `scripts/README.md`、`README.md`、`docs/AGENT_HANDOFF.md`
- Test: 脚本自跑

**Interfaces:**
- Produces: `run_llm_match.py [--seeds 1 2 3] [--jobs 2] [--mock] [--report] [--speed 20] [--ticks 24000]`
  - `--mock`：进程内起假端点，按脚本返回固定指令序列（部署→建电厂→放置→建军营…），断言：宿主日志无「踢」、Bot 发出 ≥ 10 条指令、对局有推进。
  - `--report`：真模型，统计 spec §6 的里程碑 tick 与「连续 K 轮零指令」次数，打印表格。
- Consumes: 全部前序任务。

- [ ] **Step 1: 写脚本 + 断言（先跑失败也行：脚本自己就是测试）**

- [ ] **Step 2: 冒烟**

Run: `cargo build --release --workspace && python3 scripts/run_llm_match.py --mock --seeds 1 2 --jobs 2`
Expected: 两局都 `OK`，无踢席位。

- [ ] **Step 3: 文档**

- `README.md` 加「本地 AI 代打」小节（Ollama 三步：`ollama serve` / `ollama pull qwen2.5:14b` / 菜单配置→检测→开始）。
- `scripts/README.md` 加 `run_llm_match.py` 一行。
- `docs/AGENT_HANDOFF.md` 加一节：功能入口、文件清单、已知限制（无 IME、3 轮掉线判负、模型水平决定观感）。

- [ ] **Step 4: 全量验证（一条命令）**

Run: `cargo test --workspace 2>&1 | grep -E "^test result|FAILED|error\[" ; cargo clippy --workspace --all-targets 2>&1 | grep -E "^(warning|error)" | head`
Expected: 全绿、无新 warning。

- [ ] **Step 5: Commit**（未获许可跳过）
