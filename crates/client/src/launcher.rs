//! 启动器子进程生命周期：找二进制、拉宿主/对手/LLM Bot、后台启动与取消、
//! 子进程守卫（Drop 统一回收；Windows 用 Job Object 收整棵进程树）。

use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bot_sdk::connection::connect_with_timeout;
use engine::ruleset::Ruleset;
use engine::{load_data, MapData, Role, ENGINE_VERSION};
use protocol::{Handshake, COORD_SCALE, HP_SCALE, MONEY_SCALE};

use crate::menu;
use crate::{llm, l10n, platform, spawn_io, trace, ui, Cfg, Net};

/// 所有活跃子进程 PID（panic hook / 兜底清理用）。
static ACTIVE_PIDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

fn track(pid: u32) {
    if let Ok(mut v) = ACTIVE_PIDS.lock() {
        v.push(pid);
    }
}

fn untrack(pid: u32) {
    if let Ok(mut v) = ACTIVE_PIDS.lock() {
        v.retain(|p| *p != pid);
    }
}

/// 同目录（或 `target/release`/`target/debug`）里找可执行文件：
/// `cargo run` 与直接跑二进制都成立；Windows 自动补 `.exe`。
pub fn resolve_bin(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        dirs.push(dir);
    }
    dirs.push(PathBuf::from("target/release"));
    dirs.push(PathBuf::from("target/debug"));
    resolve_bin_in(&dirs, name)
}

/// 在给定目录列表里找 `exe_name(name)`（纯函数便于单测）。
pub fn resolve_bin_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    let file = platform::exe_name(name);
    dirs.iter().map(|d| d.join(&file)).find(|p| p.exists())
}

/// 解析宿主 stdout 的机器可读行 `LISTENING 127.0.0.1:<port>`。
#[allow(dead_code)]
pub fn parse_listening_line(line: &str) -> Option<u16> {
    let rest = line.trim().strip_prefix("LISTENING ")?;
    let (host, port_s) = rest.rsplit_once(':')?;
    if host.is_empty() {
        return None;
    }
    let port: u16 = port_s.parse().ok()?;
    if port == 0 {
        None
    } else {
        Some(port)
    }
}

pub fn kill_children(children: &mut [Child]) {
    for c in children.iter_mut() {
        let pid = c.id();
        let _ = c.kill();
        let _ = c.wait();
        untrack(pid);
    }
}

fn kill_pid(pid: u32) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .arg("-9")
            .arg(pid.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/PID"])
            .arg(pid.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn kill_all_tracked() {
    let pids: Vec<u32> = ACTIVE_PIDS.lock().map(|v| v.clone()).unwrap_or_default();
    for pid in pids {
        kill_pid(pid);
    }
}

/// panic 时先收掉登记的子进程，再执行默认 hook。
pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        kill_all_tracked();
        prev(info);
    }));
}

/// 持有对局子进程；Drop 时一律 kill + wait。成功开局后整体移交给 Net。
pub struct ChildGuard {
    children: Vec<Child>,
    #[cfg(windows)]
    job: Option<win_job::Job>,
}

impl Default for ChildGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl ChildGuard {
    pub fn new() -> Self {
        ChildGuard {
            children: Vec::new(),
            #[cfg(windows)]
            job: win_job::Job::new(),
        }
    }

    /// 加入守卫；Windows 下同时把进程放进 Job Object（连孙进程树一起收）。
    pub fn push(&mut self, c: Child) {
        track(c.id());
        #[cfg(windows)]
        if let Some(j) = &self.job {
            j.assign(&c);
        }
        self.children.push(c);
    }

    pub fn children_mut(&mut self) -> &mut [Child] {
        &mut self.children
    }

    pub fn kill_now(&mut self) {
        kill_children(&mut self.children);
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        kill_children(&mut self.children);
    }
}

#[cfg(windows)]
mod win_job {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    pub struct Job(HANDLE);

    // HANDLE 是内核对象句柄，跨线程移动安全（Drop 只关闭句柄/杀 Job）。
    unsafe impl Send for Job {}

    impl Job {
        pub fn new() -> Option<Self> {
            unsafe {
                let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if h.is_null() {
                    return None;
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    CloseHandle(h);
                    return None;
                }
                Some(Job(h))
            }
        }

        pub fn assign(&self, child: &Child) {
            let h = child.as_raw_handle() as HANDLE;
            unsafe {
                let _ = AssignProcessToJobObject(self.0, h);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// 取消/超时等待错误。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitErr {
    Cancelled,
    Timeout,
}

/// 轮询等待条件成立；cancel 置位立即返回 Cancelled，超时返回 Timeout。
pub fn wait_until(
    mut cond: impl FnMut() -> bool,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(), WaitErr> {
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(WaitErr::Cancelled);
        }
        if cond() {
            return Ok(());
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return Err(WaitErr::Timeout);
        }
        let remain = timeout.saturating_sub(elapsed);
        thread::sleep(Duration::from_millis(5).min(remain));
    }
}

fn wait_err(e: WaitErr) -> String {
    match e {
        WaitErr::Cancelled => l10n::t("launch_cancelled").to_string(),
        WaitErr::Timeout => l10n::t("err_wait_timeout").to_string(),
    }
}

/// 连接重试间隔：等满 `duration` 属正常，仅取消是错误（不能把 `WaitErr::Timeout` 当致命超时）。
fn connect_retry_wait(duration: Duration, cancel: &AtomicBool) -> Result<(), String> {
    match wait_until(|| false, duration, cancel) {
        Ok(()) | Err(WaitErr::Timeout) => Ok(()),
        Err(WaitErr::Cancelled) => Err(cancelled_msg()),
    }
}

fn cancelled_msg() -> String {
    l10n::t("launch_cancelled").to_string()
}

/// 后台启动线程发给界面的消息。
#[allow(clippy::large_enum_variant)]
pub enum LaunchMsg {
    Stage(&'static str),
    Done(Result<(Cfg, MapData, Ruleset, Net), String>),
}

/// 在后台线程跑完整启动流程；可显示阶段进度并取消。
pub fn spawn_launch(launch: menu::Launch, cancel: Arc<AtomicBool>) -> Receiver<LaunchMsg> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let env = PrepareEnv::prod();
        let progress = |s: &'static str| {
            let _ = tx.send(LaunchMsg::Stage(s));
        };
        let res = prepare_game_impl(launch, env, &cancel, &progress);
        let _ = tx.send(LaunchMsg::Done(res));
    });
    rx
}

fn pick_port() -> Option<u16> {
    std::net::TcpListener::bind("127.0.0.1:0")
        .ok()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
}

#[derive(Clone)]
struct PrepareEnv {
    host_bin: Option<PathBuf>,
    official_bin: Option<PathBuf>,
    auto_ports: usize,
    pre_official_delay: Duration,
}

impl PrepareEnv {
    fn prod() -> Self {
        PrepareEnv {
            host_bin: resolve_bin("tcp_host"),
            official_bin: resolve_bin("official"),
            auto_ports: 3,
            pre_official_delay: Duration::ZERO,
        }
    }
}

/// 等待宿主子进程（`guard.children[0]`）退出，最多 `timeout`；无子进程视为已退出。
pub fn wait_host_exit(guard: &mut ChildGuard, timeout: Duration) -> bool {
    if guard.children.is_empty() {
        return true;
    }
    let deadline = Instant::now() + timeout;
    loop {
        match guard.children[0].try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(_) => return false,
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// 录制开关对应的宿主命令行参数（关闭时不传 `--log`/`--bundle`）。
fn record_args(record: bool, log_arg: &str) -> Vec<String> {
    if record {
        vec![
            "--log".to_string(),
            log_arg.to_string(),
            "--bundle".to_string(),
        ]
    } else {
        Vec::new()
    }
}

/// 启动器开局（同步版；测试与旧调用用）。
#[allow(dead_code)]
pub fn prepare_game(launch: menu::Launch) -> Result<(Cfg, MapData, Ruleset, Net), String> {
    prepare_game_impl(
        launch,
        PrepareEnv::prod(),
        &AtomicBool::new(false),
        &|_| {},
    )
}

/// 启动器开局：拉 `tcp_host` + 对手 Bot（子进程），再作为本席位连上去。
///
/// 席位分两种：**我自己玩** = 真人席位（1v1 是 1，5 席是 0）；
/// **本地 AI 代打** = 客户端改为旁观席位 8，替身 Bot 坐真人席位。
/// 任何 `?` 失败路径都由 [`ChildGuard`] 的 Drop 回收已拉起的子进程。
fn prepare_game_impl(
    launch: menu::Launch,
    env: PrepareEnv,
    cancel: &AtomicBool,
    progress: &dyn Fn(&'static str),
) -> Result<(Cfg, MapData, Ruleset, Net), String> {
    progress(l10n::t("stage_start_host"));
    let (map, rules) = load_data(&launch.map)
        .map_err(|e| l10n::fmt("err_load_data", &[&e.to_string()]))?;
    let map_arg = launch
        .map
        .to_str()
        .ok_or_else(|| l10n::t("err_map_not_utf8").to_string())?
        .to_string();
    let meta_path = launch.log_path.with_extension("handshake.json");
    let meta_arg = meta_path
        .to_str()
        .ok_or_else(|| l10n::t("err_meta_not_utf8").to_string())?
        .to_string();
    let log_arg = if launch.record {
        Some(
            launch
                .log_path
                .to_str()
                .ok_or_else(|| l10n::t("err_log_not_utf8").to_string())?
                .to_string(),
        )
    } else {
        None
    };
    if let Some(dir) = launch.log_path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| l10n::fmt("err_create_log_dir", &[&e.to_string()]))?;
    }

    let host_bin = env
        .host_bin
        .clone()
        .ok_or_else(|| l10n::t("err_tcp_host_not_found").to_string())?;
    let mode = launch.mode;
    let teams = mode.teams();
    let seats = mode.seats().to_string();
    let teams_csv = teams
        .as_slice()
        .iter()
        .map(|t| t.to_string())
        .collect::<Vec<_>>()
        .join(",");

    // 席位：本地 AI 代打 = 旁观席位 8（替身 Bot 坐真人席位）；否则真人自己坐。
    let llm_mode = launch.my_seat == menu::MySeat::LocalAi;
    let (my_slot, my_role) = if llm_mode {
        (menu::SPECTATOR_SLOT, Role::Spectator)
    } else {
        (mode.human_slot(), Role::Player)
    };
    let hs = Handshake {
        engine_version: ENGINE_VERSION.to_string(),
        ruleset_hash: rules.hash(),
        map_hash: map.hash(),
        coord_scale: COORD_SCALE as u32,
        hp_scale: HP_SCALE as u32,
        money_scale: MONEY_SCALE as u32,
        tick_hz: rules.tick_hz,
        teams: teams.as_slice().to_vec(),
        slot: my_slot,
        role: my_role,
    };
    let python_demo =
        mode == menu::GameMode::Duel && launch.opponent == menu::Opponent::PythonDemo;

    // 端口：`Launch.port == 0` = 自动（开局前一刻才 bind 探测，失败换端口重试）。
    let auto_port = launch.port == 0;
    let attempts = if auto_port { env.auto_ports.max(1) } else { 1 };
    let mut launched: Option<(ChildGuard, bot_sdk::Connection, String, Option<PathBuf>, u16)> =
        None;
    let mut last_retry_err = String::new();

    for attempt in 0..attempts {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_msg());
        }
        let port = if auto_port {
            pick_port().ok_or_else(|| l10n::t("err_no_port").to_string())?
        } else {
            launch.port
        };
        let addr = format!("127.0.0.1:{port}");
        let mut guard = ChildGuard::new();
        // P4：`Command::arg` 返回 `&mut Command`，分段构造时必须持有命令本体，
        // 否则 `let host = Command::new(..).arg(..)` 会把临时 Command 提前释放（E0716）。
        let speed_arg = format!("{:.2}", launch.speed_permille as f64 / 1000.0);
        let mut host = Command::new(&host_bin);
        host.arg("--listen")
            .arg(&addr)
            .arg("--seats")
            .arg(&seats)
            .arg("--teams")
            .arg(&teams_csv)
            .arg("--seed")
            .arg(launch.seed.to_string())
            .arg("--ticks")
            .arg("24000")
            .arg("--meta")
            .arg(&meta_arg)
            .arg("--stop-on-seat-leave")
            .arg(mode.human_slot().to_string())
            .arg("--map")
            .arg(&map_arg)
            .arg("--speed")
            .arg(&speed_arg);
        for arg in record_args(launch.record, log_arg.as_deref().unwrap_or("")) {
            host.arg(arg);
        }
        if !llm_mode {
            host.arg("--human-slot").arg(mode.human_slot().to_string());
        }
        let host = host
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| l10n::fmt("err_host_spawn", &[&e.to_string()]))?;
        guard.push(host);

        // 官方 Bot 路径在宿主拉起后立即解析：缺失时由 guard Drop 收掉宿主。
        let official_bin = if python_demo {
            None
        } else {
            if !env.pre_official_delay.is_zero() {
                thread::sleep(env.pre_official_delay);
            }
            Some(
                env.official_bin
                    .clone()
                    .ok_or_else(|| l10n::t("err_official_not_found").to_string())?,
            )
        };

        progress(l10n::t("stage_connect_host"));
        let mut last = String::new();
        let mut conn = None;
        let mut host_exited = false;
        for _ in 0..150 {
            if cancel.load(Ordering::SeqCst) {
                return Err(cancelled_msg());
            }
            if let Some(st) = guard
                .children_mut()
                .iter_mut()
                .find_map(|c| match c.try_wait() {
                    Ok(Some(s)) => Some(s),
                    _ => None,
                })
            {
                last_retry_err = l10n::fmt("err_child_exited", &[&st.to_string()]);
                host_exited = true;
                break;
            }
            match connect_with_timeout(&addr, &hs, Duration::from_millis(300)) {
                Ok(c) => {
                    conn = Some(c);
                    break;
                }
                Err(e) => last = e.to_string(),
            }
            connect_retry_wait(Duration::from_millis(150), cancel)?;
        }
        if host_exited && auto_port && attempt + 1 < attempts {
            continue;
        }
        let Some(conn) = conn else {
            if host_exited {
                return Err(last_retry_err);
            }
            return Err(l10n::fmt("err_connect_host", &[&last]));
        };
        launched = Some((guard, conn, addr, official_bin, port));
        break;
    }
    let Some((mut guard, conn, addr, official_bin, _port)) = launched else {
        return Err(if last_retry_err.is_empty() {
            l10n::t("err_no_port").to_string()
        } else {
            last_retry_err
        });
    };

    // **先连上宿主再拉对手**：大图宿主启动更慢，若同时拉起对手，对手
    // 可能比宿主先监听而连接被拒（一次性进程直接退出）。
    // 1v1 可选 Python 示例；5 席模式拉起 4 个官方 AI。
    progress(l10n::t("stage_start_ai"));
    if python_demo {
        let meta = launch.log_path.with_extension("handshake.json");
        let meta_arg = meta
            .to_str()
            .ok_or_else(|| l10n::t("err_meta_not_utf8").to_string())?
            .to_string();
        // meta 最多等 6 秒；取消立即返回。
        wait_until(|| meta.exists(), Duration::from_secs(6), cancel).map_err(wait_err)?;
        let mut cmd = platform::python_command()?;
        cmd.arg("bots/examples/python_miner/main.py")
            .arg("--addr")
            .arg(&addr)
            .arg("--slot")
            .arg(menu::GameMode::python_demo_slot().to_string())
            .arg("--meta")
            .arg(&meta_arg)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let child = cmd
            .spawn()
            .map_err(|e| l10n::fmt("err_python_spawn", &[&e.to_string()]))?;
        guard.push(child);
    } else {
        let bin = official_bin
            .ok_or_else(|| l10n::t("err_official_not_found").to_string())?;
        for slot in mode.bot_slots() {
            let child = Command::new(&bin)
                .arg("--addr")
                .arg(&addr)
                .arg("--slot")
                .arg(slot.to_string())
                .arg("--map")
                .arg(&map_arg)
                .arg("--level")
                .arg(launch.ai_level.cli())
                .arg("--teams")
                .arg(&teams_csv)
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()
                .map_err(|e| l10n::fmt("err_official_spawn", &[&e.to_string()]))?;
            guard.push(child);
        }
    }

    if let Some(st) = guard
        .children_mut()
        .iter_mut()
        .skip(1)
        .find_map(|c| match c.try_wait() {
            Ok(Some(st)) => Some(st),
            _ => None,
        })
    {
        return Err(l10n::fmt("err_bot_start_failed", &[&st.to_string()]));
    }

    // 本地 AI：再拉起替身 Bot，并确认对局真的推起来了（看门狗 20 s）。
    if let (menu::MySeat::LocalAi, Some(llm)) = (&launch.my_seat, &launch.llm) {
        let meta = launch.log_path.with_extension("handshake.json");
        let stem = launch
            .log_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("match");
        let bot_log = PathBuf::from("out/llm").join(format!("{stem}.log"));
        let mut bot = spawn_ai_bot(
            &addr,
            &meta,
            &launch.map,
            llm,
            &bot_log,
            mode.human_slot(),
        )?;
        let bot_stdout = bot.stdout.take();
        guard.push(bot);
        let mut net = spawn_io(conn);
        if let Some(out) = bot_stdout {
            pump_ai_stdout(
                out,
                net.ai_lines.clone(),
                net.ai_dead.clone(),
                net.ai_status.clone(),
            );
        }
        progress(l10n::t("stage_first_frame"));
        wait_first_frame(&net, guard.children_mut(), &bot_log, cancel)?;
        net.guard = guard;
        trace(&format!(
            "开局: 本地 AI 代打（Bot 席位 {}，旁观 {addr}，{}）",
            mode.human_slot(),
            mode.label(true)
        ));
        let cfg = Cfg {
            connect_addr: Some(addr),
            embedded: false,
            menu: false,
            quick: false,
            initial_speed_permille: launch.speed_permille,
            map: launch.map,
            slot: menu::SPECTATOR_SLOT,
            teams,
            spectator: true,
            seed: launch.seed,
            echo_bots: 0,
            demo: false,
            shot_dir: None,
            bench: false,
            sprite_sheet: None,
            llm: Some(llm.clone()),
            economy_seat: Some(mode.human_slot()),
            replay: None,
        };
        return Ok((cfg, map, rules, net));
    }

    trace(&format!(
        "开局: TCP 已连接 {addr}（席位 {} / {}，{map_arg}）",
        mode.human_slot(),
        mode.label(true)
    ));

    let mut net = spawn_io(conn);
    net.guard = guard;
    let cfg = Cfg {
        connect_addr: Some(addr),
        embedded: false,
        menu: false,
        quick: false,
        initial_speed_permille: launch.speed_permille,
        map: launch.map,
        slot: mode.human_slot(),
        teams,
        spectator: false,
        seed: launch.seed,
        echo_bots: 0,
        demo: false,
        shot_dir: None,
        bench: false,
        sprite_sheet: None,
        llm: None,
        economy_seat: None,
        replay: None,
    };
    Ok((cfg, map, rules, net))
}

/// 把 Bot 的 stdout 逐行搬进面板缓冲；EOF 即视为掉线。
fn pump_ai_stdout(
    out: ChildStdout,
    lines: Arc<Mutex<std::collections::VecDeque<String>>>,
    dead: Arc<Mutex<Option<String>>>,
    status: Arc<Mutex<Option<String>>>,
) {
    thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        let reader = BufReader::new(out);
        for line in reader.lines() {
            match line {
                Ok(l) => {
                    if l.starts_with("[Q] ") {
                        // 状态行常驻面板顶部，不进滚动历史。
                        if let Ok(mut st) = status.lock() {
                            *st = Some(l);
                        }
                    } else if let Ok(mut q) = lines.lock() {
                        ui::push_ai_line(&mut q, l);
                    }
                }
                Err(_) => break,
            }
        }
        if let Ok(mut d) = dead.lock() {
            *d = Some(l10n::t("net_ai_exited").to_string());
        }
    });
}

/// 拉起本地 AI 替身 Bot（密钥走环境变量，不进 argv）。
fn spawn_ai_bot(
    addr: &str,
    meta: &Path,
    map: &Path,
    llm: &menu::LlmLaunch,
    log: &Path,
    slot: u8,
) -> Result<Child, String> {
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| l10n::fmt("err_create_ai_log_dir", &[&e.to_string()]))?;
    }
    let meta_arg = meta.to_str().ok_or_else(|| l10n::t("err_meta_not_utf8").to_string())?;
    let map_arg = map.to_str().ok_or_else(|| l10n::t("err_map_not_utf8").to_string())?;
    let log_arg = log
        .to_str()
        .ok_or_else(|| l10n::t("err_ai_log_not_utf8").to_string())?;
    let args = llm::llm_bot_argv(
        addr,
        meta_arg,
        map_arg,
        &llm.base_url,
        &llm.model,
        llm.cadence_secs,
        log_arg,
        llm.style.cli(),
        slot,
    );
    let mut cmd = platform::python_command()?;
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    for (k, v) in llm::check_env(&llm.api_key) {
        cmd.env(k, v);
    }
    cmd.spawn()
        .map_err(|e| l10n::fmt("err_llm_bot_spawn", &[&e.to_string()]))
}

/// Bot 日志尾巴（失败时进错误信息；读不到就空串）。
fn bot_log_tail(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Ok(t) if !t.trim().is_empty() => {
            l10n::fmt("bot_log_suffix", &[&llm::tail_lines(&t, 3)])
        }
        _ => String::new(),
    }
}

/// 开局看门狗：等 `tick >= 1` 的第一帧；20 s 没等到（或子进程退出）就报错。
fn wait_first_frame(
    net: &Net,
    children: &mut [Child],
    bot_log: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(cancelled_msg());
        }
        let saw = net
            .obs
            .lock()
            .ok()
            .and_then(|o| o.as_ref().map(|x| x.tick >= 1))
            .unwrap_or(false);
        if saw {
            return Ok(());
        }
        let exit = children.iter_mut().find_map(|c| match c.try_wait() {
            Ok(Some(st)) => Some(st.code().unwrap_or(-1)),
            _ => None,
        });
        match llm::watch_verdict(start.elapsed(), false, exit) {
            llm::WatchVerdict::Continue => {
                match wait_until(|| false, Duration::from_millis(100), cancel) {
                    Ok(()) => {}
                    Err(WaitErr::Cancelled) => return Err(cancelled_msg()),
                    Err(WaitErr::Timeout) => {}
                }
            }
            llm::WatchVerdict::Timeout => {
                return Err(l10n::fmt("err_llm_watchdog", &[&bot_log_tail(bot_log)]))
            }
            llm::WatchVerdict::ChildExited(code) => {
                return Err(l10n::fmt(
                    "err_llm_child_exited",
                    &[&code.to_string(), &bot_log_tail(bot_log)],
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicU64;

    static NEXT: AtomicU64 = AtomicU64::new(1);

    fn tempdir() -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "smai-launcher-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn test_resolve_bin_finds_suffixed_file() {
        let dir = tempdir();
        let want = dir.join(platform::exe_name("fake_bin"));
        fs::write(&want, b"").unwrap();
        let got = resolve_bin_in(std::slice::from_ref(&dir), "fake_bin").unwrap();
        assert_eq!(got, want);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_resolve_bin_none_when_missing() {
        let dir = tempdir();
        assert!(resolve_bin_in(std::slice::from_ref(&dir), "no_such_fake_bin_xyz").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_parse_listening_line() {
        assert_eq!(parse_listening_line("LISTENING 127.0.0.1:54321"), Some(54321));
        assert_eq!(parse_listening_line("LISTENING 127.0.0.1:54321\n"), Some(54321));
        assert_eq!(parse_listening_line("[host] tick 200…"), None);
        assert_eq!(parse_listening_line("LISTENING abc"), None);
        assert_eq!(parse_listening_line("LISTENING 127.0.0.1:0"), None);
        assert_eq!(parse_listening_line(""), None);
    }

    fn pid_alive(pid: u32) -> bool {
        #[cfg(unix)]
        {
            Command::new("kill")
                .arg("-0")
                .arg(pid.to_string())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        }
        #[cfg(windows)]
        {
            let out = Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/NH"])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            out.contains(&pid.to_string())
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = pid;
            false
        }
    }

    #[test]
    fn test_child_guard_kills_on_drop() {
        let child = {
            #[cfg(unix)]
            {
                Command::new("sleep").arg("30").spawn().unwrap()
            }
            #[cfg(windows)]
            {
                Command::new("cmd")
                    .args(["/C", "ping", "-n", "30", "127.0.0.1"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap()
            }
            #[cfg(not(any(unix, windows)))]
            {
                Command::new("sleep").arg("30").spawn().unwrap()
            }
        };
        let pid = child.id();
        let mut guard = ChildGuard::new();
        guard.push(child);
        drop(guard);
        let mut dead = false;
        for _ in 0..40 {
            if !pid_alive(pid) {
                dead = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(dead, "子进程 {pid} 在 drop 后 2 秒内仍存活");
    }

    #[test]
    fn test_record_args_toggle_log_and_bundle() {
        let on = record_args(true, "/tmp/a.ndjson");
        assert_eq!(on, vec!["--log", "/tmp/a.ndjson", "--bundle"]);
        assert!(record_args(false, "/tmp/a.ndjson").is_empty());
    }

    #[test]
    fn test_prepare_game_error_path_cleans_up() {
        let dir = tempdir();
        let map = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/maps/duel_64.toml");
        let pidfile = dir.join("host.pid");
        #[cfg(windows)]
        let _ = &pidfile;
        let host_bin = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let script = dir.join("fake_host.sh");
                let body = format!("#!/bin/sh\necho $$ > '{}'\nsleep 30\n", pidfile.display());
                fs::write(&script, body).unwrap();
                let mut perm = fs::metadata(&script).unwrap().permissions();
                perm.set_mode(0o755);
                fs::set_permissions(&script, perm).unwrap();
                script
            }
            #[cfg(windows)]
            {
                PathBuf::from("cmd.exe")
            }
        };
        let launch = menu::Launch {
            map,
            seed: 1,
            speed_permille: 1000,
            opponent: menu::Opponent::OfficialAi,
            ai_level: menu::AiLevel::Rookie,
            mode: menu::GameMode::Duel,
            port: 0,
            log_path: dir.join("match.ndjson"),
            record: true,
            my_seat: menu::MySeat::Human,
            llm: None,
        };
        let env = PrepareEnv {
            host_bin: Some(host_bin),
            official_bin: None,
            auto_ports: 1,
            pre_official_delay: Duration::from_millis(100),
        };
        let res = prepare_game_impl(launch, env, &AtomicBool::new(false), &|_| {});
        assert!(res.is_err(), "official 缺失应返回 Err");
        #[cfg(unix)]
        {
            if let Ok(text) = fs::read_to_string(&pidfile) {
                let pid: u32 = text.trim().parse().unwrap();
                let mut dead = false;
                for _ in 0..40 {
                    if !pid_alive(pid) {
                        dead = true;
                        break;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                assert!(dead, "宿主 pid {pid} 在失败返回后 2 秒内仍存活");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_wait_until_cancelled() {
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            c2.store(true, Ordering::SeqCst);
        });
        let t0 = Instant::now();
        let r = wait_until(|| false, Duration::from_secs(5), &cancel);
        assert_eq!(r, Err(WaitErr::Cancelled));
        assert!(t0.elapsed() <= Duration::from_millis(150), "{:?}", t0.elapsed());
    }

    #[test]
    fn test_wait_until_timeout() {
        let cancel = AtomicBool::new(false);
        let t0 = Instant::now();
        let r = wait_until(|| false, Duration::from_millis(100), &cancel);
        let el = t0.elapsed();
        assert_eq!(r, Err(WaitErr::Timeout));
        assert!(el >= Duration::from_millis(100) && el <= Duration::from_millis(250), "{el:?}");
    }

    #[test]
    fn test_wait_until_success() {
        let cancel = AtomicBool::new(false);
        let mut n = 0;
        let r = wait_until(
            || {
                n += 1;
                n == 3
            },
            Duration::from_secs(1),
            &cancel,
        );
        assert_eq!(r, Ok(()));
        assert_eq!(n, 3);
    }

    #[test]
    fn test_connect_retry_wait_timeout_is_not_fatal() {
        let cancel = AtomicBool::new(false);
        // 修复回归：连接重试间隔到点属于正常等待结束，不得当作致命“等待超时”。
        assert_eq!(connect_retry_wait(Duration::from_millis(5), &cancel), Ok(()));
        let cancel2 = Arc::new(AtomicBool::new(false));
        let c3 = cancel2.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            c3.store(true, Ordering::SeqCst);
        });
        assert!(connect_retry_wait(Duration::from_secs(5), &cancel2).is_err());
    }

    #[test]
    fn test_launch_msgs_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<LaunchMsg>();
    }

    #[test]
    fn test_wait_host_exit_no_children_is_true() {
        let mut guard = ChildGuard::new();
        assert!(wait_host_exit(&mut guard, Duration::from_millis(50)));
    }

    #[cfg(unix)]
    #[test]
    fn test_wait_host_exit_polls_child_and_times_out() {
        use std::process::Command;
        let mut guard = ChildGuard::new();
        let child = Command::new("/bin/sh")
            .arg("-c")
            .arg("sleep 0.05")
            .spawn()
            .expect("spawn quick child");
        guard.push(child);
        assert!(wait_host_exit(&mut guard, Duration::from_secs(2)));
        guard.kill_now();

        let mut guard2 = ChildGuard::new();
        let child2 = Command::new("/bin/sh")
            .arg("-c")
            .arg("sleep 5")
            .spawn()
            .expect("spawn slow child");
        guard2.push(child2);
        let t0 = Instant::now();
        assert!(!wait_host_exit(&mut guard2, Duration::from_millis(80)));
        assert!(t0.elapsed() >= Duration::from_millis(70));
        guard2.kill_now();
    }
}
