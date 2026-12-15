# P4 客户端输入、HUD、选择集与结构整理

> 读本文件前先读 [README.md](README.md) §5。**必须在 P3 合并之后开始**（两者都改 `main.rs`）。本阶段不升引擎版本；C7 会给 engine 增加一个纯函数导出（不改行为）。
> 文件所有权：`crates/client/src/{input,ui,render,main,sprites,l10n}.rs`，新建 `crates/client/src/{hud_input,obs_cache}.rs`。

**冷启动只需读**：`crates/client/src/input.rs:180-360`（拾取、框选、`placement_ok`、`minimap_rect`）、`:500-950`（`UiState`、`sync`、`on_event`、`on_down`、下令）、
`crates/client/src/ui.rs:20-40, 140-290, 500-720, 950-970`、`crates/client/src/main.rs` 的 `run()`（约 991-1710，用 `Select-String -Pattern 'sidebar_consumed|inside|disp\.|基地遭到攻击'` 定位）。

**测试方式**：沿用 HANDOFF §0.0.1 的原则——客户端逻辑抽纯函数，在 `#[cfg(test)]` 里用合成的 `EntityView` / `Observation` 测。
`input.rs` 已有测试夹具（含 `now_secs()` 测试时间源，HANDOFF §14），先复用。不开窗口；只有调画面才用 `client --demo --shot-dir`。

**顺序**：C1–C6（bug）→ C7–C9（口径与资源）→ C10（纯重构，放最后，避免和前面的修复冲突）。

---

## Task C1：HUD 点击不穿透到世界；删除旧小地图热区（审查 B23）

**问题**：
- `input.rs::on_down`（约 757-763）仍判定 `minimap_rect`（`input.rs:356-364`，屏幕右下 180×180）。这块区域完全落在侧栏里（侧栏 `x ≥ sw - 236`，`ui.rs:29`），而真正的雷达在侧栏顶部。点侧栏下部空白处，相机会跳走。
- `main.rs` 约 1251-1307 只有命中设置按钮、页签、雷达、图标时才置 `sidebar_consumed`。点侧栏其他空白处或左下选中面板（`ui.rs:519`，292×132），会对面板下面的世界格下 Move，或开始框选。

**设计**：
1. 删除 `minimap_rect` 及 `on_down` 里对应分支（雷达点击已由 `main.rs` 的侧栏逻辑处理）。
2. `ui.rs` 提供唯一判定：
   ```rust
   /// 指针是否在任一 HUD 面板上（侧栏、选中面板、AI 面板、设置面板、顶部条）。
   pub fn hud_hit(screen: (f32, f32), mouse: (f32, f32), layout: &HudLayout) -> bool
   ```
   `HudLayout` 收集各面板矩形（侧栏、选中面板、AI 面板在本地 AI 模式下才有、设置面板打开时）。现有 `ui::over_ui()`（约 961 行）若已覆盖部分，扩展它而不是新写。
3. `main.rs`：每帧先算 `hud_hit`，为真时把本帧的 `Down`/`Up`/`Drag` 事件从世界输入里剔除（只交给 HUD 处理）。滚轮缩放在 HUD 上也剔除。

**测试**（`ui.rs` 的 tests）：
- `test_hud_hit_covers_sidebar_and_selection_panel`：1280×720 布局下，侧栏内任意点、选中面板内任意点为真，地图中心为假。
- `test_minimap_rect_removed`：编译层面保证（删除后若有残留引用会编译失败）；再加一个 `input.rs` 测试：在原 `minimap_rect` 位置发 `Down`，相机位置不变。

**建议 commit**：`fix(client): HUD 区域统一吞掉点击，删除失效的旧小地图热区`

---

## Task C2：选择集与编队剔除死亡实体；框选优先单位；拾取用显示坐标（审查 B24）

**问题**：
- `input.rs::UiState::sync`（约 601-652）从不清理 `selection`；`CtrlNum` 原样保存 id（约 744-748）。
- 选中面板只看 `selection[0]`（`ui.rs:521-523`）：第一个单位死了，面板只剩空底板，"+N" 还把死掉的算进去。
- 选择集全是死单位时，左键点地仍会发 Move（约 866-868）。
- 框选（约 247-294）只按 owner 过滤，会把建筑选进来；Move 发给建筑，还占掉散开队形的格子（约 925-944）。
- 拾取（`pick_at`/`select_screen_rect`，约 193-216）用权威格坐标，绘制和悬停提示用平滑后的 `disp`（`render.rs` 约 563-567、764-770）。单位移动中，悬停显示 A，点下去选中 B 或什么都没选中。

**设计**：
1. `sync(obs)` 末尾：
   ```rust
   let alive: BTreeSet<u64> = obs.entities.iter().filter(|e| e.owner == self.slot).map(|e| e.id).collect();
   self.selection.retain(|id| alive.contains(id));
   for g in self.groups.values_mut() { g.retain(|id| alive.contains(id)); }
   ```
   （实际字段名以 `UiState` 为准；`groups` 可能是数组。）
2. 框选结果：若包含至少一个**单位**（规则表 `speed > 0` 或现有 `is_unit` 判定），剔除建筑；只框到建筑时保留建筑（红警行为）。
3. 下令前若 `selection` 为空则不发指令（`order_at` 入口加判断）。
4. 拾取坐标：`View` 结构增加 `disp: &BTreeMap<u64, (f32, f32)>`（或现有平滑表的类型），`pick_at`/`select_screen_rect` 优先用 `disp` 中的位置，缺失时回退权威坐标。

**测试**（`input.rs` tests）：
- `test_selection_drops_dead_entities_on_sync`：选中 [1,2,3]，新观察只有 [1,3] → selection = [1,3]，编组同样。
- `test_box_select_prefers_units_over_buildings`：框内有 2 单位 + 1 建筑 → 只选 2 单位；框内只有建筑 → 选建筑。
- `test_click_with_empty_selection_sends_nothing`。
- `test_pick_uses_display_position`：实体权威在 (10,10)、显示在 (9.5,10)，在显示位置的屏幕坐标点击能选中它。

**建议 commit**：`fix(client): 选择集剔除死亡单位，框选优先单位，拾取与画面一致`

---

## Task C3：指令发送不再等待观察帧（审查 B25）

**问题**：`main.rs::spawn_io`（约 956-976）循环是"先 `try_recv` 指令，再阻塞在 `conn.recv_obs()`"（`bot_sdk/connection.rs:149-157` 的 `read_line`）。
指令最多延迟一个 tick 周期：1× 时 50 ms，0.25× 时 200 ms，用户能感觉到。宿主终局冻结或停止推帧后，指令（例如 F10 投降）再也发不出去。

**设计**：读写分离。
1. `bot_sdk::Connection` 增加 `try_split(self) -> io::Result<(ConnReader, ConnWriter)>`，内部 `TcpStream::try_clone()`；`ConnWriter::send/send_batch` 复用 H9 的整行写出。
   内存连接（测试用）若无法 split，`try_split` 对它返回 `Unsupported`，客户端仍走旧路径（只在 TCP 下拆）。
2. `spawn_io` 起两个线程：读线程循环 `recv_obs` → `obs_tx`；写线程阻塞在 `cmd_rx.recv()` → `writer.send`。任一线程出错都置 `Net` 的断线标志。

**测试**：`bot_sdk` 单测：本地 listener + `try_split`，在读端永远不收到数据的情况下，写端 `send` 能立刻到达对端（对端 `read_line` 在 200 ms 内拿到）。

**建议 commit**：`fix(client,bot_sdk): 读写分线程，指令不再等待下一帧观察`

---

## Task C4："基地遭到攻击"只在己方建筑掉血时播报（审查 B26）

**问题**：`main.rs` 约 1492-1502 只判断 `*owner == ui.slot`，不判断是否建筑（注释写的是"己方建筑挨打"）。`cur` 里已有 `is_cy` 但没有 `is_building`。
只要交火，每 1.2 秒播一次"基地遭到攻击"，与 §0.5.2 修掉的"敌军来袭"误报同类。

**设计**：仿照 HANDOFF §0.5.2 的 `threat_ids` 做法，抽纯函数：
```rust
/// 本帧相对上一帧掉血的己方建筑 id（单位掉血不算）。
pub fn damaged_own_buildings(prev: &BTreeMap<u64, i64>, cur: &[EntityView], my_slot: u8, rules: &Ruleset) -> BTreeSet<u64>
```
非空时播报，节流从 1.2 秒放宽到 5 秒。放在 `main.rs` 外（`obs_cache.rs` 或 `ui.rs` 均可，C10 会统一归位）。

**测试**：己方单位掉血 → 空；己方建筑掉血 → 含该 id；敌方建筑掉血 → 空；建筑被修理（血量上升）→ 空。

**建议 commit**：`fix(client): 基地遭到攻击只对己方建筑掉血播报`

---

## Task C5：边缘滚屏在失焦/移出窗口后停止；编队快捷键用物理键（审查 B27 输入部分）

**问题**：
- 非 macOS 版 `pointer_in_window`（`main.rs` 约 290-295）只看最后一次 `mouse_position()`，不检查前台焦点。指针移出窗口后坐标停在边缘，仍处于 `EDGE_BAND`（`input.rs:237`），
  Windows/Linux 上地图会一直滚（`main.rs` 约 1566-1578）。
- `collect_events` 用 `get_char_pressed()` 识别数字键（`main.rs` 约 1746-1752），每帧只取一个字符；Windows 上 Ctrl+数字通常不产生 WM_CHAR（需真机确认），编队设置失效。

**设计**：
1. 边缘滚屏通用规则（不引入平台 API）：
   ```rust
   /// 只有"最近 EDGE_IDLE_SECS 内有过鼠标移动"或"指针不贴边"时才允许边缘滚屏。
   pub fn edge_scroll_allowed(last_move_secs: f64, now_secs: f64, at_edge: bool) -> bool {
       !at_edge || now_secs - last_move_secs < EDGE_IDLE_SECS   // EDGE_IDLE_SECS = 1.5
   }
   ```
   贴边持续移动（玩家主动推边）照常滚；指针离开窗口后坐标不再变化，1.5 秒后停止。另外窗口失焦时（macroquad 若有 focus 事件则用；没有就靠上面的规则）也停止。
2. 编队：改用 `is_key_pressed(KeyCode::Key1..=Key9, Key0)` 遍历物理键，同一帧可识别多个；Ctrl/Shift 修饰用 `is_key_down(LeftControl|RightControl)`。删掉基于字符的数字识别（保留字符输入给菜单文本框）。

**测试**：`edge_scroll_allowed` 单测四种组合；数字键映射抽成 `fn group_key(code: KeyCode) -> Option<u8>` 单测。

**建议 commit**：`fix(client): 指针离开窗口后停止边缘滚屏；编队快捷键改用物理键`

---

## Task C6：AI 面板历史视图在缓冲区满后不漂移（审查 B32）

**问题**：`ui.rs::push_ai_line` 超过 `AI_PANEL_CAP = 512` 行后 `pop_front`（约 605、615-620），而 `ai_view_end` 存的是缓冲区内的绝对下标（约 690-713）。
长局里用户翻到历史某处，每来一行新消息，视图内容就往上滑一行，与注释"视图钉在原地"相反。

**设计**：缓冲区旁维护单调递增的 `ai_dropped: u64`（每次 `pop_front` +1）。锚点改存"全局行号" = 缓冲下标 + `ai_dropped`；显示时减回去。锚点对应的行已被淘汰时，钉在最旧一行。

**测试**：推 600 行，用户把视图钉在全局第 300 行；再推 10 行；断言视图首行仍是全局第 300 行的内容（若已淘汰则是当前最旧行）。

**建议 commit**：`fix(client): AI 面板历史视图锚点改用全局行号`

---

## Task C7：放置与入队判定复用引擎规则（审查 D8）

**问题**：
- `input.rs::placement_ok`（约 297-354）重写了边界、`walk/build` 两层、占地重叠检查，与引擎 `map.rs::can_place / cell_placeable / rects_overlap`（约 294-343）逐行同构，只共享了 `rects_within_radius` 和 `BUILD_RADIUS`。
- `ui.rs:207` `can_enqueue` 写死 `queued >= 100`，引擎是 `production.rs:324` 的 `MAX_QUEUE_PER_CATEGORY`。
- "建筑单槽"、"在建建造厂不算生产者"（`ui.rs` 约 160-200）也是客户端副本。
引擎规则一改（例如 P6 R2 矿格禁建、E5 待放置占槽），客户端预览仍显示可放/可点，点下去被静默拒绝。

**设计**：
1. engine 导出纯函数（放 `map.rs`，`lib.rs` `pub use`）：
   ```rust
   /// 放置判定的唯一实现：引擎 apply_place 与客户端预览共用。
   /// `occupants` = 现有实体的 (owner, item, 左上角格)；`ore` = 矿格储量（R2 落地后用于矿格禁建）。
   pub fn placement_check(
       map: &MapData, rules: &Ruleset,
       occupants: impl Iterator<Item = (PlayerId, ItemId, GridPos)> + Clone,
       ore: &dyn Fn(i32, i32) -> u32,
       player: PlayerId, item: ItemId, at: GridPos,
   ) -> Result<(), PlaceError>
   ```
   引擎内 `can_place` + `in_build_radius` 改为调用它（行为不变，现有测试必须原样通过——这是本 Task 的核心验收）。
2. 客户端 `placement_ok` 改为把 `EntityView` 转成 `occupants` 后调用 `placement_check`，返回 `bool`（或保留错误用于提示文案）。
3. `MAX_QUEUE_PER_CATEGORY` 改 `pub` 并在 `lib.rs` 导出；`ui.rs` 引用它。
4. 生产前置（"有已完成的生产建筑"、"建筑单槽含待放置"）：engine 导出 `pub fn enqueue_check(view: &impl ProductionView, rules, player, item) -> Result<(), CmdError>`
   成本较高（需要抽象 world 与 observation 的共同视图）。**本 Task 只做 1–3**；第 4 点记入 HANDOFF 已知债务，并在 `ui.rs::can_enqueue` 顶部注释写明"与 production.rs::apply_enqueue 同口径，改一处必须改另一处"，再加一条一致性测试（见下）。

**测试**：
- engine：现有 `tests/unit/map.rs`、`production.rs` 全部原样通过。
- client：`test_placement_preview_matches_engine`：构造一个 `WorldState` 与等价的 `Observation`，对 20×20 范围内每个格调用引擎 `placement_check`（world 版本）与客户端 `placement_ok`，结果逐格相等。
- client：`test_can_enqueue_matches_engine_queue_cap`：队列 `MAX_QUEUE_PER_CATEGORY` 条时置灰。

**建议 commit**：`refactor(engine,client): 放置判定与队列上限由引擎导出，客户端复用`

---

## Task C8：席位号常量化（审查 D9）

**问题**：`llm.rs:241-242 llm_bot_argv` 写死 `"--slot","1"`，而 `prepare_game` 用 `mode.human_slot()` 作为 Bot 席位（`main.rs` 约 658、681）；
Python 示例写死 `"--slot","0"`（`main.rs:593`）；旁观席位 `8` 出现在三处（`main.rs` 约 214、529、688）。放开 LLM 多席位或调整 `human_slot()` 时，Bot 会坐错席位，表现为"20 秒无首帧"。

**设计**：
- `menu.rs`（或 `GameMode` 所在模块）：`pub const SPECTATOR_SLOT: u8 = 8;` 并提供 `GameMode::python_demo_slot()`（当前返回 0）。
- `llm_bot_argv(.., slot: u8)` 增加参数，调用方传 `mode.human_slot()`。
- 全部字面量 `8`（席位语义的）替换为 `SPECTATOR_SLOT`。

**测试**：`llm_bot_argv` 单测断言 `--slot` 后跟传入值；`GameMode` 单测断言旁观席位不与任何参赛席位冲突。

**建议 commit**：`refactor(client): 席位号集中定义`

---

## Task C9：精灵目录按运行目录解析，加载按条目降级（审查 D10）

**问题**：
- `sprites.rs:136-141 art_dir` 用编译期 `CARGO_MANIFEST_DIR` 绝对路径；`data/` 走运行时 cwd（`ensure_project_root`）。二进制拷到别处或别的机器，精灵全部丢失。
- `Sprites::load`（约 36-48）里任一 PNG 失败就 `?` 返回 `None`，9 个条目全部退回程序化几何（而这条路径很慢，见 P7 PF12）。

**设计**：
1. `art_dir()` 优先级：环境变量 `SHOWME_ART_DIR` → 当前工作目录下 `assets/sprites`（`ensure_project_root` 之后调用）→ `CARGO_MANIFEST_DIR/../../assets/sprites`（开发兜底）。
2. `load` 改为逐条目加载：失败的条目打印一次警告并跳过，不插入表；`draw(key, ..)` 对缺失 key 本来就返回 `false` 走程序化回退。

**测试**：`art_dir_for(env: Option<&str>, cwd: &Path, manifest: &Path) -> PathBuf` 抽纯函数单测三级优先级；`load` 用临时目录只放 1 个条目的 PNG，断言该条目可用、其他条目为缺失且不 panic（PNG 需要 macroquad 上下文才能建纹理的话，把"扫描目录得到可用条目列表"拆出来单测）。

**建议 commit**：`fix(client): 精灵目录按运行目录解析，缺图按条目回退`

---

## Task C10：拆分 `main.rs::run()`（审查 D7，纯重构，最后做）

**问题**：`main.rs::run()` 约 720 行（991-1710），同一个循环里做侧栏和设置面板点击、指令发送、EVA/音效差分、相机、显示平滑和全部绘制。
`inside` 闭包复制 4 份（约 1129/1160/1255/1313），`View` 现场拼 3 次（约 1294/1319/1345），两处 `Cfg {..}` 各约 30 行几乎相同（约 669/698）。
设置面板点击逻辑在 `main.rs`，不进 `input.rs::on_event`，无法单测。

**目标结构**：
| 新模块 | 内容 | 对外接口 |
|---|---|---|
| `hud_input.rs` | 侧栏/设置面板/页签/图标点击判定 | `fn hud_click(ui: &mut UiState, obs: &Observation, rules: &Ruleset, layout: &HudLayout, ev: &InputEvent) -> HudResult { cmds: Vec<PlayerCommand>, consumed: bool }` |
| `obs_cache.rs` | 新观察帧到达时的一次性差分 | `struct ObsCache { ore_now, disp_targets, facings, turrets, seen, prev_hp }`，`fn on_new_obs(&mut self, obs: &Observation, rules: &Ruleset, my_slot: u8) -> FrameEvents { threats, base_attacked, .. }` |
| `launcher.rs` | P3 已建 | — |
| `input.rs` | `UiState` 拆出 `SettingsState`（约 516-531 的设置/音频字段） | — |

`run()` 剩下：取输入 → `hud_click` → 世界输入 → 发指令 → `if obs.tick 变化 { obs_cache.on_new_obs }` → 播报 → 相机 → 绘制。目标 ≤ 200 行。
`inside` 闭包统一为 `ui::Rect::contains`；`View` 由 `fn make_view(..) -> View` 构造一次；两处 `Cfg` 用一个构造函数。

**做法**：分 3–4 次小提交，每次只搬一块，每次 `cargo test -p client` 全绿、`client --demo --shot-dir out/shots` 截图与搬家前像素差为 0（用 PIL `ImageChops.difference(...).getbbox() is None` 判断，不要读图）。

**测试**：`hud_click` 新增单测覆盖：点设置按钮 → `consumed=true` 且无指令；点生产图标 → 产生 `Build/Train`；点侧栏空白 → `consumed=true` 且无指令（与 C1 一致）。

**建议 commit**：`refactor(client): run() 拆分为 hud_input / obs_cache（无行为变化）`

---

## 附录 P4-T：单测清单与验收标准（逐 Task）

> 夹具：`crates/client/src/input.rs` tests（`:1141` 起）已有 `item()`、`map()`（6×6）、`rules()`、`armed_rules()`、`barracks_rules()`、`ent(id, owner, kind, cx, cy) -> EntityView`、`ui(spectator) -> UiState`、`view_p(map, rules, ents, pending) -> View`；
> `ui.rs` tests（`:1415` 起）有 `obs(entities) -> Observation`。规则夹具里：1 = 可部署载具（加 `armed_rules` 后有武器）、2 = 建筑、3 = 步兵、5 = 矿车。
> 运行：`cargo test -p client`。**不开窗口**；涉及画面的只在"C 手动"里用 `client --demo --shot-dir`。
> 截图对比统一方法（不要读图）：
> ```powershell
> python -c "from PIL import Image,ImageChops;a=Image.open('out/shots/before/x.png');b=Image.open('out/shots/after/x.png');print(ImageChops.difference(a.convert('RGB'),b.convert('RGB')).getbbox())"
> ```
> 输出 `None` = 像素完全一致。

### C1 HUD 不穿透

| 测试 | 构造 | 断言 |
|---|---|---|
| `ui::tests::test_hud_hit_covers_sidebar` | 1280×720，`HudLayout` 默认 | `(1280-100, 600)`、`(1280-10, 700)` 为 true |
| `ui::tests::test_hud_hit_covers_selection_panel` | 同上 | `(100, 650)`（左下选中面板内）为 true |
| `ui::tests::test_hud_hit_world_center_false` | 同上 | `(640, 360)` 为 false |
| `ui::tests::test_hud_hit_ai_panel_only_in_llm_mode` | `HudLayout{ ai_panel: None }` vs `Some(rect)` | AI 面板区域仅在 Some 时为 true |
| `input::tests::test_click_on_old_minimap_area_does_not_move_camera` | `ui(false)`，在旧 `minimap_rect` 中心发 Down/Up | 相机 `x/y` 不变 |
| `input::tests::test_hud_consumed_click_sends_no_command` | 有选中单位；在侧栏空白处点击（经 main 的过滤函数 `filter_world_events(events, hud_hit)`） | 不产生 Move |

### C2 选择集/框选/拾取

| 测试 | 构造 | 断言 |
|---|---|---|
| `test_selection_drops_dead_entities_on_sync` | selection = [1,2,3]、groups[1] = [2,3]；`sync` 新观察只含 1、3 | selection == [1,3]；groups[1] == [3] |
| `test_selection_drops_entities_that_changed_owner` | 2 号实体 owner 变为 1 | selection 不含 2 |
| `test_box_select_prefers_units_over_buildings` | 框内 ent(1,0,3,..)、ent(2,0,3,..)、ent(3,0,2,..) | selection == [1,2] |
| `test_box_select_buildings_only_keeps_buildings` | 框内只有建筑 | selection == [3] |
| `test_click_with_empty_selection_sends_nothing` | selection 为空，左键点地 | 输出指令为空 |
| `test_pick_uses_display_position` | 实体权威 (3,3)、`disp` 中为 (2.5,3)；点击 (2.5,3) 对应屏幕坐标 | 选中该实体；点击 (3.4,3) 对应屏幕坐标不选中（若超出拾取半径） |

**B 回归**：input.rs 现有双击同类、Ctrl+A、`S` 停止等测试（HANDOFF §14）原样通过。

### C3 读写分线程

| 测试（`crates/bot_sdk`） | 构造 | 断言 |
|---|---|---|
| `test_try_split_writer_not_blocked_by_reader` | 本地 listener 握手后**不发观察**；客户端 `try_split`，读线程阻塞在 `recv_obs` | 写端 `send` 后对端 200 ms 内读到该行 |
| `test_try_split_memory_connection_unsupported` | `connect_memory` 的连接 | 返回 `ErrorKind::Unsupported` |
| `test_writer_error_sets_disconnected` | 对端关闭后写 | `send` 返回 Err |

**C 手动**：0.25× 速度下点击移动，单位立即响应（主观无 200 ms 迟滞）；终局冻结后按 F10 投降，宿主日志有该指令。

### C4 基地遭攻击

| 测试（`damaged_own_buildings`） | 输入 | 期望 |
|---|---|---|
| `test_damaged_own_unit_not_reported` | prev {1:100}，cur 己方单位 1 hp 90 | 空 |
| `test_damaged_own_building_reported` | 己方建筑 2 hp 下降 | {2} |
| `test_damaged_enemy_building_not_reported` | 敌方建筑掉血 | 空 |
| `test_repaired_building_not_reported` | 己方建筑 hp 上升 | 空 |
| `test_new_building_not_reported` | prev 无该 id | 空 |
| `test_base_attack_throttle` | 抽出 `fn should_announce(last: Option<f64>, now: f64, cooldown: f64) -> bool` | 间隔 4 秒 false、6 秒 true |

### C5 边缘滚屏/编队键

| 测试 | 输入 | 期望 |
|---|---|---|
| `test_edge_scroll_allowed_when_recent_move` | `(last=10.0, now=10.5, at_edge=true)` | true |
| `test_edge_scroll_stops_after_idle` | `(10.0, 12.0, true)` | false |
| `test_edge_scroll_not_at_edge` | `(0.0, 100.0, false)` | true（不贴边时不限制，其他逻辑决定是否滚） |
| `test_group_key_mapping` | `KeyCode::Key1..Key9, Key0` | `Some(1..9), Some(0)`；`KeyCode::A` → None |

**C 手动（Windows）**：鼠标移出窗口 / Alt-Tab 后 2 秒内地图停止滚动；Ctrl+1 编队、1 选组、双击 1 跳转可用；同一帧按 Ctrl+1+2 不崩溃。

### C6 AI 面板锚点

| 测试 | 构造 | 断言 |
|---|---|---|
| `test_ai_panel_anchor_stable_after_eviction` | 推 600 行（内容 = 行号），钉视图在全局 300；再推 10 行 | 视图首行内容 == "300" |
| `test_ai_panel_anchor_clamps_when_evicted` | 钉在全局 50（已被淘汰） | 视图首行 = 当前最旧行 |
| `test_ai_panel_follow_mode_unchanged` | 未钉住时推新行 | 视图始终显示最新一屏（原行为） |

### C7 引擎导出放置判定

| 测试 | 位置 | 断言 |
|---|---|---|
| engine 全部既有 `map.rs`/`production.rs`/`mcv_state.rs` 测试 | engine | **不改断言**全部通过（证明行为不变） |
| `test_placement_check_matches_can_place` | engine `unit_map` | 随机（固定 seed 的 LCG，不用 rand crate）生成 200 个 `(item, at)`，`placement_check` 与旧 `can_place + in_build_radius` 组合结果相同（旧函数在本 Task 中保留为对拍参照，合并前删除或改为调用新函数） |
| `test_placement_preview_matches_engine` | client | 构造 `WorldState` 与等价 `Observation`（同实体、同地图），对 20×20 每格比较引擎与客户端结果，全部相等 |
| `test_can_enqueue_matches_engine_queue_cap` | client `ui` | 队列 `MAX_QUEUE_PER_CATEGORY` 条时置灰，`-1` 条时可点 |
| 既有 `test_placement_preview_requires_nearby_own_building` | client | 原样通过 |

### C8 席位常量

| 测试 | 断言 |
|---|---|
| `llm::tests::test_llm_bot_argv_uses_given_slot` | `llm_bot_argv(.., 3)` 中 `--slot` 后为 `"3"` |
| `menu::tests::test_spectator_slot_not_a_player_slot` | 对每个 `GameMode`，`SPECTATOR_SLOT` 不在 `seats()` 范围内 |
| 静态检查（reviewer） | `Select-String -Path crates/client/src/*.rs -Pattern '"8"|\b8u8\b|slot.*\b8\b'` 无席位语义的字面量 8 |

### C9 精灵目录/逐条目降级

| 测试 | 断言 |
|---|---|
| `test_art_dir_env_override` | `art_dir_for(Some("X"), cwd, manifest) == "X"` |
| `test_art_dir_prefers_cwd_assets` | cwd 下存在 `assets/sprites` 时返回它 |
| `test_art_dir_falls_back_to_manifest` | 都没有时返回 manifest 路径 |
| `test_scan_sprite_entries_partial` | 临时目录只有 `power_plant/f0..f7.png` → 可用条目 == ["power_plant"]，其余条目缺失、不报错 |

**C 手动**：把 `assets/sprites/tank` 改名后启动 → 坦克用程序化几何，其他建筑/单位仍是精灵；把 `client.exe` 复制到仓库外、在仓库根目录作为工作目录运行 → 精灵正常。

### C10 拆分 main.rs（纯重构）

| 验收项 | 通过标准 |
|---|---|
| `hud_input::tests::test_click_settings_button_consumes` | `consumed == true`，无指令 |
| `hud_input::tests::test_click_build_icon_emits_build` | 产生 `Build{item}` |
| `hud_input::tests::test_click_sidebar_blank_consumes_without_command` | 与 C1 一致 |
| `obs_cache::tests::test_on_new_obs_runs_once_per_tick` | 同一 `obs.tick` 调两次，第二次返回空 `FrameEvents` |
| 截图对比 | 每次搬家提交前后各跑 `client --demo --shot-dir out/shots/<before|after>`，所有截图 `getbbox()` 为 None |
| 行数 | `run()` ≤ 200 行（`Select-String` 统计函数起止行） |
| 测试数 | `cargo test -p client` 的 passed 数 ≥ 搬家前 |

### P4 批次验收

| 层 | 命令 / 动作 | 通过标准 |
|---|---|---|
| A | `cargo test --workspace`（过滤命令同 P1） | 全绿 |
| A | `cargo clippy -p client --all-targets` | 无新增告警 |
| B | `client --demo --shot-dir out/shots/p4_after`，与 P4 开始前 `p4_before` 对比 | 只有预期内的差异（列出差异的截图名与原因） |
| C | 交给用户的试玩清单 | ① 框选混编只选单位 ② 点侧栏/选中面板空白不下令、相机不跳 ③ 单位死后选中面板正常 ④ Ctrl+1 编队可用 ⑤ 鼠标移出窗口停止滚屏 ⑥ 交火时只有建筑挨打才播"基地遭到攻击" ⑦ 0.25× 下指令即时响应 |

## P4 完成检查

- [ ] `cargo test -p client` 全绿，`cargo test --workspace` 全绿。
- [ ] `client --demo --shot-dir out/shots` 截图与 P4 开始前的基准对比：C10 前后像素差为 0；C1–C9 只允许预期内的差异（例如 C9 不影响画面）。
- [ ] 真人试玩清单（交给用户）：框选混编部队只选中单位；点侧栏空白不下令；Ctrl+1 编队可用；鼠标移出窗口地图停止滚动；交火时不再刷"基地遭到攻击"。
