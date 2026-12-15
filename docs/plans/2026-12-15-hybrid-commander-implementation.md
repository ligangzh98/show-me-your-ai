# 混合代打「指挥模式」实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 给本地 AI 代打加第二档「指挥」模式（`--mode hybrid`）：模型只出 6 个字段的意图 JSON，Bot 内确定性执行器负责部署/放置/建造派发/采矿/出兵/部队调度；现有「全权」模式（默认）行为一字不变。

**Architecture:** 全部在 Python Bot（`bots/llm_commander/`）：新增 `hybrid.py`（Intent 校验 + Executor + 各种纯函数），`commander.py` 只做小幅扩展（rules 加 `weapon`、`load_map_layers`、`PlanQueue.replace`、`Link` 换回调）；客户端只加「代打风格」一行与 `--mode` 参数。引擎/协议/哈希/回放零改动。

**Tech Stack:** Python 3 标准库；Rust 2021 + macroquad（客户端）；测试走 `python3 bots/llm_commander/main.py --selftest`、`cargo test -p client`、`run_llm_match.py --mock`。

**Spec:** `docs/superpowers/specs/2026-12-15-hybrid-commander-design.md`（已批准）。计划与 spec 冲突以 spec 为准；spec 交给 builder 的事以本计划为准。

---

## Global Constraints

（每条任务隐含本节；值取自 spec，禁止随手改）

- **全权模式行为不变**：`--mode` 缺省 `full`；`commander.run()` 的 prompt / 校验 / 输出格式 / cadence 3 秒 / 失败策略照旧。
- **不改引擎、协议、哈希、日志、回放**；Bot 只用标准库；客户端不加依赖。
- 意图字段只有 6 个：`build_order`(≤10, 建筑名) / `miner_target`(0..=20) / `train`{infantry,vehicle:0..=20} / `army_target`(0..=50) / `stance`(defend|attack) / `attack_target`(enemy_base|8 方位|{x,y})；+ `reasoning`。未知字段 = 整份不合法。
- **执行器不添加 `build_order` 之外的建筑**（无自动补电厂/维修/出售/侦查）。
- `build_order` 替换语义：与上次提交的原始列表相同 → 不动；变化 → 替换 `plan.items`，替换前若 `awaiting` 同名且新列表开头也是它 → 吞掉开头那一个。
- `train` 是配比：`desired_i = floor(army_target*r_i/R)`，余数按小数部分大者补（并列 infantry 先）；每次只补 deficit 最大且 >0 的类别。
- 放置合法性：每格 `walk!=0 && build!=0`、footprint 不与任何实体重叠、与己方任意建筑足迹边到边 Chebyshev ≤ `BUILD_RADIUS=8`。
- 索敌：**逐单位** 10 格（切比雪夫）；目标先比威胁分 `damage*1000//cooldown_ticks`（高者优先）→ 离最近己方作战单位距离近者 → `EntityId` 小者；选中后**全体**部队 Attack。
- 指挥模式：cadence 默认 5 秒、HTTP 超时仍 60 秒；传输/超时/非 JSON → 退避 2/4/8/15 秒且**不判负**；schema 不合法 → 正常 cadence 回喂。
- **本项目规则：在 main 上按任务提交**（用户已把工作目录切到 main 并授权直接提交）。

---

## Review Focus

（spec 隐含、最容易漏的失败模式；每条折入对应任务的测试）

1. **生成 `Build` 时建造厂还没完工**（MCV 部署后 100 tick 施工）→ 引擎 `NoProductionBuilding` 静默拒绝 → `PlanQueue` 3 次重试后把建筑放弃。期望：执行器在「没有已完工建造厂」期间不调 `PlanQueue.dispatch`。→ Task 4 `test_no_build_dispatch_before_conyard_completes`。
2. **`build_order=[]` 时偷偷造东西**（自动补电厂/回退）。期望：不发任何 `Build`。→ Task 4 `test_empty_build_order_never_builds`。
3. **每轮重复同一意图导致重复排队**（模型每 5 秒把同一列表发一遍）。期望：相同列表幂等；变化时替换；列表开头重复「正在施工那栋」被吞掉。→ Task 3 `test_intent_sync_idempotent_and_replaces`。
4. **放置落在岩石/占用/越 8 格半径** → 引擎拒绝、每 tick 刷屏。期望：螺旋搜索第一个合法格；已试过的 `(item, 格)` 不再试；无解只提示一次。→ Task 3 `test_find_place_cell_*`、Task 4 `test_placement_no_spam_and_retries_other_cell`。
5. **attack 索敌只看质心 / 按距离优先打步兵**。期望：任一单位 10 格内有敌人就触发；坦克（威胁 1000）优先于更近的步兵（625）。→ Task 5 `test_attack_trigger_uses_any_unit_perimeter`、`test_target_prefers_higher_threat_over_closer`。
6. **模型超时/意图不合法把 Bot 弄退场或卡死**。期望：超时不退场、退避后重试、继续执行旧意图；schema 错不进入退避。→ Task 6 `test_backoff_sequence`、`test_invalid_intent_keeps_previous_intent`。

---

## File Structure

**新建**
- `bots/llm_commander/hybrid.py` —— 意图校验、执行器（部署/放置/派发/经济/部队）、部队调度纯函数、`run_hybrid`、命令模式 prompt。**不放在 commander.py 里**（它已 1200+ 行）。

**修改**
- `bots/llm_commander/commander.py` —— `load_rules` 增 `weapon`；新增 `load_map_layers`；`PlanQueue.replace`；`Link` 改为 `on_obs` 回调；`plan_on_obs(plan, rules)` 工厂留给全权模式用。
- `bots/llm_commander/main.py` —— `--mode full|hybrid`、`--cadence` 默认按模式（full 3 / hybrid 5）、`--selftest` 调 `hybrid.selftest()`。
- `crates/client/src/menu.rs` —— `Style` 枚举、「代打风格」行、`FORM_ROWS 5→6`、`cadence_touched`、`LlmLaunch.style`、测试。
- `crates/client/src/llm.rs` —— `llm_bot_argv(..., mode: &str)` 加 `--mode`；测试。
- `crates/client/src/l10n.rs` —— 文案键 `style / full_mode / hybrid_mode`。
- `scripts/run_llm_match.py` —— `--mode` 参数 + hybrid mock 意图 + 断言。
- `README.md`、`docs/AGENT_HANDOFF.md` —— 说明「代打风格」。

---

## Task 1: Python 规则表补 `weapon` + 地图 `build` 层

**Files:**
- Modify: `bots/llm_commander/commander.py`（`load_rules`、新增 `load_map_layers`）
- Test: `bots/llm_commander/main.py` 的 `selftest()`

**Interfaces:**
- Produces:
  - `load_rules(...)` 返回的条目 dict 增键 `"weapon"`：`None` 或 `{"damage": int, "range": int, "cooldown_ticks": int}`（来自 TOML `weapon = { ... }`）。
  - `pub def load_map_layers(map_path) -> dict`：`{"w": int, "h": int, "walk": list[list[int]], "build": list[list[int]]}`；读不到返回 `{"w":0,"h":0,"walk":[],"build":[]}`。
  - 兜底解析器 `_parse_fallback` 已支持内联表（`weapon = { ... }`），无需改。
- Consumes: 无。

- [ ] **Step 1: 写自检断言**

```python
rules = commander.load_rules("data/maps/field_96.toml")
assert rules["infantry"]["weapon"]["damage"] == 15
assert rules["vehicle"]["weapon"]["damage"] == 30
assert rules["infantry"]["weapon"]["cooldown_ticks"] == 24
assert rules["power_plant"]["weapon"] is None
layers = commander.load_map_layers("data/maps/field_96.toml")
assert layers["w"] == 96 and len(layers["build"]) == 96 and len(layers["build"][0]) == 96
assert layers["walk"] != layers["build"], "build 层是读出来的，不是 walk 的拷贝"
fb = commander._parse_fallback("data/factions/first.toml")
assert any(it.get("weapon", {}).get("damage") == 30 for it in fb["items"] if it.get("name") == "vehicle")
```

- [ ] **Step 2: 运行确认失败**

Run: `python3 bots/llm_commander/main.py --selftest` → `KeyError: 'weapon'`。

- [ ] **Step 3: 实现**

- `load_rules`：循环里加 `"weapon": it.get("weapon"),`。
- `load_map_layers`：`_load_toml(map_path)` 取 `w/h/walk/build`；异常返回空结构。
- `load_walk` 保持原签名（3 元组）不动（`build_digest` 与其他调用不受影响）。

- [ ] **Step 4: 运行确认通过** → `selftest OK`。

- [ ] **Step 5: Commit**
`git add bots/llm_commander && git commit -m "feat(llm): rules weapon + map build layer for hybrid executor"`

---

## Task 2: `hybrid.py` 的意图 schema（解析 / 校验 / 摘要 / 退避表）

**Files:**
- Create: `bots/llm_commander/hybrid.py`
- Modify: `bots/llm_commander/main.py`（`--selftest` 调 `hybrid.selftest()`）

**Interfaces:**
- Produces:
  - `DIRS8 = {"E": (1,0), "SE": (1,1), "S": (0,1), "SW": (-1,1), "W": (-1,0), "NW": (-1,-1), "N": (0,-1), "NE": (1,-1)}`
  - `@dataclass class Intent`: `reasoning: str=""`, `build_order: list=[]`, `miner_target: int=2`, `train: dict={}`, `army_target: int=0`, `stance: str="defend"`, `attack_target: object="enemy_base"`（规范化后：`("enemy_base", None)` / `("dir", name)` / `("cell", (x, y))`）。
  - `def parse_intent(text, rules, map_size) -> (Intent | None, list[str])`：`text` 是模型原始回复（可含 ```json 包裹）。任何未知顶层字段 / 字段类型或范围不合法 / 未知或非建筑条目名 / 越界坐标 → `(None, errors)`。
  - `def intent_summary(intent) -> str`：`[I]` 行正文，例：`造 power_plant→refinery；矿车≥3；兵 步3:车1 上限6；守家`。
  - `def backoff_delay(fail_count: int) -> float`：`[2,4,8,15]` 封顶。
  - `def selftest()`：本模块自检（被 `main.py --selftest` 调用）。
- Consumes: Task 1 的 `rules` 结构；`commander._extract_json_obj`。

- [ ] **Step 1: 先在 `hybrid.py` 骨架 + `selftest()` 里写断言（`main.py` 调用它）**

```python
rules = commander.load_rules("data/maps/field_96.toml")
good = '{"build_order":["power_plant","barracks"],"miner_target":3,"train":{"infantry":3,"vehicle":1},"army_target":6,"stance":"attack","attack_target":"NE","reasoning":"x"}'
it, errs = parse_intent(good, rules, (96, 96))
assert errs == [] and it.build_order == ["power_plant", "barracks"]
assert it.train == {"infantry": 3, "vehicle": 1} and it.stance == "attack"
assert it.attack_target == ("dir", "NE"), it.attack_target

# 默认值
it2, errs = parse_intent("{}", rules, (96, 96))
assert errs == [] and it2.build_order == [] and it2.miner_target == 2
assert it2.army_target == 0 and it2.stance == "defend"
assert it2.attack_target == ("enemy_base", None)

# 各种不合法：整份丢弃并给出原因
for bad, needle in [
    ('{"build_order":["infantry"]}', "建筑"),
    ('{"build_order":["nope"]}', "未知"),
    ('{"build_order":[' + ",".join(['"power_plant"'] * 11) + ']}', "10"),
    ('{"unknown":1}', "未知字段"),
    ('{"stance":"rush"}', "stance"),
    ('{"army_target":99}', "army_target"),
    ('{"miner_target":-1}', "miner_target"),
    ('{"train":{"infantry":-1}}', "train"),
    ('{"train":{"tank":1}}', "train"),
    ('{"attack_target":"XX"}', "attack_target"),
    ('{"attack_target":{"x":999,"y":1}}', "attack_target"),
    ("not json at all", "JSON"),
]:
    got, errs = parse_intent(bad, rules, (96, 96))
    assert got is None and any(needle in e for e in errs), (bad, errs)

assert parse_intent('{"attack_target":{"x":3,"y":4}}', rules, (96, 96))[0].attack_target == ("cell", (3, 4))
assert backoff_delay(1) == 2 and backoff_delay(2) == 4 and backoff_delay(3) == 8 and backoff_delay(9) == 15
assert "power_plant" in intent_summary(it) and "守家" not in intent_summary(it)  # attack → "进攻"
```

- [ ] **Step 2: 运行确认失败** → `ModuleNotFoundError: hybrid` / 未定义。

- [ ] **Step 3: 实现 `hybrid.py`（Task 2 范围）**

- `_is_int(v) = isinstance(v, int) and not isinstance(v, bool)`。
- 顶层允许键集合固定；未知键 → `errors.append("未知字段：%s" % k)`；**有错就整体拒绝**（继续收集全部错误后返回 `(None, errors)`）。
- `build_order`：必须是 `list[str]`、每项 `rules[name]["category"] == "building"`、长度 ≤ 10。
- `train`：dict、键 ⊆ {infantry, vehicle}、值 `_is_int` 且 0..=20。
- `stance`：`"defend"|"attack"`；`attack_target`：字符串 `"enemy_base"` / 在 `DIRS8` 中 / dict `{"x":int,"y":int}` 且 `0<=x<w, 0<=y<h`。
- `main.py`：`if args.selftest: selftest(); import hybrid; hybrid.selftest()`（或 `selftest()` 里末尾 `import hybrid; hybrid.selftest()`）。

- [ ] **Step 4: 运行确认通过** → `selftest OK`。

- [ ] **Step 5: Commit** `git add bots/llm_commander && git commit -m "feat(llm): hybrid intent schema, validation and backoff"`

---

## Task 3: 放置搜索 + `PlanQueue.replace` + 意图同步

**Files:**
- Modify: `bots/llm_commander/commander.py`（`PlanQueue.replace`）
- Modify: `bots/llm_commander/hybrid.py`（`find_place_cell` / `in_build_radius` / `Executor` 的 `apply_intent`）
- Test: `hybrid.selftest()`；`main.py` selftest 里加 `PlanQueue.replace` 断言

**Interfaces:**
- Produces（`commander.py`）:
  - `PlanQueue.replace(self, items) -> int`：加锁；若 `self.awaiting` 且 `items` 非空且 `items[0] == self.awaiting[0]` → 去掉开头一项；`self.items = list(items)[:MAX_PLAN]`；返回新长度。**不动 `awaiting` / `attempts`**。
- Produces（`hybrid.py`）:
  - `def in_build_radius(x, y, fw, fh, own_buildings) -> bool`：己方建筑 `(bx,by,bw,bh)` 列表；边到边 Chebyshev ≤ 8。
  - `def find_place_cell(obs, rules, layers, item_id, tried) -> (x, y) | None`：螺旋由近到远（以己方建造厂中心为原点，无建造厂则任一己方建筑；没有 → None）；
    - `obs["entities"]` 换算格坐标（`gx,gy` 已是格）与 footprint；只跳过 `(item_id, x, y) in tried` 的候选。
  - `class Executor`:
    - `__init__(self, rules, layers, plan: PlanQueue)`
    - `apply_intent(self, intent) -> list[str]`：写 `self.intent`；`self.last_build_order is not None and intent.build_order == self.last_build_order` → 无变化（仍返回新意图的 `[I]` 行）；否则 `plan.replace(intent.build_order)`，记 `last_build_order`。返回 `["[I] " + intent_summary(intent)]`。
- Consumes: Task 2 `Intent`；`PlanQueue`（commander）。

- [ ] **Step 1: 写断言（先失败）**

```python
# PlanQueue.replace 的 awaiting-去重
pq = commander.PlanQueue()
pq.awaiting = ("power_plant", 10)
n = pq.replace(["power_plant", "refinery"])
assert pq.snapshot() == ["refinery"] and n == 1, pq.snapshot()
n = pq.replace(["barracks"])
assert pq.snapshot() == ["barracks"] and pq.awaiting == ("power_plant", 10)

# 放置搜索：合成 8×8 图，中间一块岩石 + 一栋占地 3×2 的建造厂在 (2,2)
layer = {"w": 8, "h": 8, "walk": [[1]*8 for _ in range(8)], "build": [[1]*8 for _ in range(8)]}
layer["build"][1][1] = 0  # (1,1) 不可建
obs_p = {"you": 1, "entities": [{"id": 1, "owner": 1, "kind": 2, "gx": 2, "gy": 2, "hp": 1500, "constructing": None, "primary": False}], "economy": {"funds": 0, "power_supply": 0, "power_demand": 0}, "production": [], "pending_placement": [], "ore": []}
cell = find_place_cell(obs_p, rules, layer, 3, set())   # power_plant 1x1? footprint 见 rules
assert cell is not None
x, y = cell
assert not (x == 1 and y == 1)                      # 不落在不可建格
assert not (2 <= x < 5 and 2 <= y < 4)              # 不压在建造厂上
assert in_build_radius(x, y, rules["power_plant"]["footprint"][0], rules["power_plant"]["footprint"][1], [(2, 2, 3, 2)])
# 试过的格不再返回
cell2 = find_place_cell(obs_p, rules, layer, 3, {(3, x, y)})
assert cell2 != cell
# 执行器意图同步幂等
ex = Executor(rules, layer, commander.PlanQueue())
i1 = Intent(build_order=["power_plant", "refinery"])
ex.apply_intent(i1)
assert ex.plan.snapshot() == ["power_plant", "refinery"]
ex.plan.items.pop(0); ex.plan.awaiting = ("power_plant", 0)   # 模拟已派发
ex.apply_intent(i1)                                            # 同一列表再来一遍
assert ex.plan.snapshot() == []                                 # 幂等：不重新入队
ex.apply_intent(Intent(build_order=["power_plant", "barracks"]))  # 变化 → 替换；开头 awaiting 同名被吞
assert ex.plan.snapshot() == ["barracks"], ex.plan.snapshot()
assert ex.apply_intent(i1)[0].startswith("[I] ")
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**

- `PlanQueue.replace`：照契约加锁实现。
- `find_place_cell`：以建造厂左上角 + footprint/2 为原点按 Chebyshev 半径 `r=0..` 枚举环上的格（排序：`abs(x-ox)+abs(y-oy)` 小者先、再 y、再 x——确定性）；检查：
  1. footprint 每格在 `[0,w)×[0,h)` 且 `walk[y][x]!=0 and build[y][x]!=0`；
  2. 不与任何 obs 实体矩形重叠（实体未知条目按 1×1）；
  3. `in_build_radius`；
  4. `(item_id, x, y) not in tried`。
  找到第一个返回 `(x, y)`；半径上限 `max(w, h)`；找不到 → None。
- `in_build_radius`：`dx = max(0, bx-(x+fw-1), x-(bx+bw-1)); dy = max(0, by-(y+fh-1), y-(by+bh-1)); dx.max(dy) <= 8`。
- `Executor.apply_intent`：幂等/替换/`[I]` 行。

- [ ] **Step 4: 运行确认通过**

- [ ] **Step 5: Commit** `git add bots/llm_commander && git commit -m "feat(llm): hybrid placement search and intent sync"`

---

## Task 4: Executor.tick 非部队部分（部署 / 放置 / 派发闸门 / 采矿 / 出兵）

**Files:**
- Modify: `bots/llm_commander/hybrid.py`
- Test: `hybrid.selftest()`

**Interfaces:**
- Produces（`hybrid.py`）:
  - `desired_counts(train: dict, army_target: int) -> dict[str, int]`（配比→目标数，见 Global Constraints）。
  - `Executor.tick(self, obs) -> (list[kind], list[str])`：返回要发的 kind 列表与带前缀的 `[E]/[P]` 消息。
  - 常量：`EXEC_EVERY = 40`（tick）。
  - `Executor` 状态字段：`deploy_sent: set[int]`、`tried_cells: set[(int,int,int)]`、`place_fail_ticks: dict[int,int]`、`last_exec_tick: int`、`place_warned: set[int]`、`mine_marker: tuple[int,...]`、`last_mine_tick: int`。
- Consumes: Task 1–3。

- [ ] **Step 1: 写断言（先失败）**

```python
names = commander.id_to_name(rules)
# ① 开局部署：有 MCV 无建造厂 → 发一次 Deploy（不重复）
obs0 = {"you": 1, "tick": 1, "entities": [{"id": 7, "owner": 1, "kind": 1, "gx": 3, "gy": 3, "hp": 1000, "constructing": None, "primary": False}],
        "economy": {"funds": 10000, "power_supply": 0, "power_demand": 0}, "production": [], "pending_placement": [], "ore": []}
ex = Executor(rules, layer, commander.PlanQueue())
ex.apply_intent(Intent(build_order=["power_plant"]))
kinds, notes = ex.tick(obs0)
assert {"Deploy": {"unit": 7}} in kinds
assert any(n.startswith("[E]") for n in notes)
kinds, _ = ex.tick(obs0)  # 同一帧再 tick：不重复发
assert {"Deploy": {"unit": 7}} not in kinds

# ② 没有已完工建造厂时不派发 Build（Review Focus 1）
busy = dict(obs0); busy["tick"] = 2
busy["entities"] = [{"id": 7, "owner": 1, "kind": 2, "gx": 3, "gy": 3, "hp": 1000, "constructing": (50, 100), "primary": False}]
kinds, notes = ex.tick(busy)
assert not any("Build" in k for k in kinds), kinds
# 建造厂完工 → 槽空钱够 → 自动派发 power_plant
done = dict(busy); done["tick"] = 120
done["entities"] = [{"id": 7, "owner": 1, "kind": 2, "gx": 3, "gy": 3, "hp": 1500, "constructing": None, "primary": False}]
kinds, notes = ex.tick(done)
assert {"Build": {"item": 3}} in kinds and any("[P]" in n for n in notes), (kinds, notes)

# ③ build_order 为空 → 永不 Build（Review Focus 2：无自动补电厂）
ex2 = Executor(rules, layer, commander.PlanQueue())
ex2.apply_intent(Intent(build_order=[]))
kinds, _ = ex2.tick(done)
assert not any("Build" in k for k in kinds), kinds

# ④ 放置：pending_placement 非空 → Place 到合法格；同一格不重试
pend = dict(done); pend["pending_placement"] = [3]
kinds, notes = ex.tick(pend)
assert any("Place" in k for k in kinds), kinds
placed_at = kinds[0]["Place"]["at"]
kinds2, _ = ex.tick(pend)   # 还没放成（引擎没确认）
at2 = kinds2[0]["Place"]["at"] if kinds2 else None
assert at2 != placed_at, (placed_at, at2)

# ⑤ 采矿 & 补矿车 & 出兵配比
assert desired_counts({"infantry": 3, "vehicle": 1}, 6) == {"infantry": 5, "vehicle": 1}
assert desired_counts({"infantry": 1, "vehicle": 1}, 3) == {"infantry": 2, "vehicle": 1}
assert desired_counts({"infantry": 1}, 0) == {}
```

（`⑤` 的采矿/补兵/出兵用单独的合成 obs：己方有兵营/车厂/矿车；断言在 `EXEC_EVERY` 节拍上会发 `Train`/`Mine`、`army_target=0` 不出兵、无生产建筑不出兵。）

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现 `Executor.tick`**

顺序（每次 obs 调用）：
1. **部署**：`own` 里找 `rules[name]["can_deploy"]` 且无 `is_conyard` 实体 → 若该 id 未发过 `Deploy` → 发 `kind_deploy(id)`、记 `deploy_sent`、note `[E] 展开基地车 #id`。
2. **放置**：`for item_id in obs["pending_placement"]`：`find_place_cell(obs, rules, layers, item_id, self.tried_cells)`；有 → `kind_place(item_id, x, y)`、记 `tried_cells.add((item_id,x,y))`、note `[E] 放置 <name>@(x,y)`；无 → 只提示一次（`place_warned`）。
3. **建造派发闸门**：`has_completed_conyard = any(name=="conyard" and e["constructing"] is None for own)`；只有它为真才调 `self.plan.dispatch(obs, rules)` → kind → 加入返回、note 加 `[P] ` 前缀（PlanQueue 的 note 原样）。无建造厂时不调用（不烧重试次数）。
4. **周期调度**（`tick - self.last_exec_tick >= EXEC_EVERY` 或首次；更新 `last_exec_tick`）：
   - 矿车 = 己方 `mine_ore` 为真的实体；集合变化或 `tick - last_mine_tick >= EXEC_EVERY` → `kind_mine(miner_ids)` 一条；每次调度都发（幂等）。
   - 补矿车：`len(miners) < intent.miner_target` 且车厂已完工（own building `produces=="vehicle"`）且队列里无矿车订单且 `funds >= cost` → `kind_train(miner_id)`（每调度至多发一条）。
   - 出兵：`desired = desired_counts(intent.train, intent.army_target)`；现有 = own 中 infantry/vehicle（非 mine_ore）；队列中 = `obs.production` 按 category+item 统计；`deficit_i = desired_i - (现有_i + 队列_i)`；取最大且 >0 的类别；该类别必须有已完工生产建筑（`rules[name]["produces"] == category`）、队列里该类别条数 ≤ 2、`funds >= cost` → `kind_train(item_id)`。
- 说明：`intent is None` → 步骤 1/2/4 的矿车部分仍做（部署/放置/采矿），不做 3/5 以及补兵。

- [ ] **Step 4: 运行确认通过**

- [ ] **Step 5: Commit** `git add bots/llm_commander && git commit -m "feat(llm): hybrid executor deploy/place/build/mine/train"`

---

## Task 5: 部队调度（威胁分 / 逐单位索敌 / 姿态）

**Files:**
- Modify: `bots/llm_commander/hybrid.py`
- Test: `hybrid.selftest()`

**Interfaces:**
- Produces:
  - `threat_score(name, rules) -> int`：`w = rules[name].get("weapon")`；无 → 0；`w["damage"]*1000 // max(1, w["cooldown_ticks"])`。
  - `core_units(obs, rules) -> list[dict]`：己方实体中 `category in ("infantry","vehicle")` 且**不是矿车**（`mine_ore` 为空）的。
  - `pick_attack_target(obs, rules, unit_ids, radius=10) -> int | None`：候选 = 任一 `unit_ids` 里的单位与敌方实体的切比雪夫距离 ≤ radius；按 `(-threat, 到最近己方作战单位距离, enemy_id)` 取最小。
  - `resolve_attack_point(obs, rules, layers, intent) -> (x, y)`：
    - `("cell",(x,y))` → 原样；`("dir",name)` → 从己方建造厂中心向 `DIRS8[name]` 射线走到地图边界；`("enemy_base",_)` → 视野内敌方 `conyard` 最近者（无则任意最近敌方建筑；再无则最近敌方实体；再无 → 地图中心）。
  - `Executor`：每 `EXEC_EVERY` 调度里加部队命令：
    - `army = core_units`；空 → 无指令。
    - `target = pick_attack_target(obs, rules, [u["id"] for u in army])`；有 → `kind_attack([u["id"]...], target)`，note `[E] 进攻 N 单位→#target`。
    - 无 target：`stance=="defend"` → 集结点 = 建造厂中心 + (3,3)；若有单位切比雪夫距集结点 > 4 → `kind_move(all_ids, rx, ry)`，note `[E] 集结 N 单位→(rx,ry)`（已在集结点附近则不发）。`stance=="attack"` → `resolve_attack_point` → `kind_move(all_ids, tx, ty)`，note `[E] 推进 N 单位→(tx,ty)`。
    - 每调度至多一条部队指令。

- [ ] **Step 1: 写断言（先失败）**

```python
assert threat_score("vehicle", rules) == 1000 and threat_score("infantry", rules) == 625
assert threat_score("miner", rules) == 0 and threat_score("conyard", rules) == 0

# 逐单位 10 格：步兵在 (10,10)，敌人坦克在 (55,55)（离质心/步兵都远）→ 不触发
# 另一个己方步兵在 (50,50) → 坦克离它 5 格 → 触发，且选坦克（威胁 1000）
def u(i, kind, x, y): return {"id": i, "owner": 1, "kind": kind, "gx": x, "gy": y, "hp": 100, "constructing": None, "primary": False}
obs_a = {"you": 1, "entities": [u(1, 8, 10, 10), u(2, 8, 50, 50),
                               u(9, 9, 55, 55),          # 敌方坦克
                               u(10, 8, 12, 10)]}        # 敌方步兵（离我方步兵 2 格，更近但威胁低）
assert pick_attack_target(obs_a, rules, [1, 2]) == 9

obs_b = {"you": 1, "entities": [u(1, 8, 10, 10), u(9, 9, 55, 55)]}
assert pick_attack_target(obs_b, rules, [1]) is None

# 目标点解析
lay = {"w": 20, "h": 20, "walk": [], "build": []}
obs_c = {"you": 1, "entities": [u(1, 2, 5, 5), u(8, 2, 12, 12)]}   # 己方 conyard (5,5) 3x2；敌方 conyard (12,12)
# conyard footprint 3x2 → 中心 (6.5, 6)；NE 方向到边界：x→19, y→0
assert resolve_attack_point(obs_c, rules, lay, Intent(attack_target=("dir", "NE"))) == (19, 0)
assert resolve_attack_point(obs_c, rules, lay, Intent(attack_target=("cell", (3, 4)))) == (3, 4)
p = resolve_attack_point(obs_c, rules, lay, Intent(attack_target=("enemy_base", None)))
assert p == (12, 12), p
# 看不到任何敌方 → 地图中心
obs_d = {"you": 1, "entities": [u(1, 2, 5, 5)]}
assert resolve_attack_point(obs_d, rules, lay, Intent(attack_target=("enemy_base", None))) == (10, 10)
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**（照 Interfaces）

- 方位→边界：`dx,dy = DIRS8[name]`；从中心 `(cx, cy)` 沿 `(dx,dy)` 每次 +1 直到下一格越界；返回最后合法格（如 NE → x 到 w-1、y 到 0，取先到边界的那个轴：步数 `k = min(...)`，取同时满足的那个角=fine）。
- 集结点：建造厂 `gx+fw//2+3, gy+fh//2+3`（越界则钳到 `[0,w)`/`[0,h)`）。

- [ ] **Step 4: 运行确认通过**

- [ ] **Step 5: Commit** `git add bots/llm_commander && git commit -m "feat(llm): hybrid army stance, per-unit threat targeting"`

---

## Task 6: 指挥模式运行循环 + prompt + `Link` 回调 + `--mode`

**Files:**
- Modify: `bots/llm_commander/commander.py`（`Link` 改 `on_obs` 回调；`plan_on_obs` 工厂）
- Modify: `bots/llm_commander/hybrid.py`（`render_system_hybrid`、`run_hybrid`）
- Modify: `bots/llm_commander/main.py`（`--mode`、`--cadence` 默认按模式）
- Test: `hybrid.selftest()` 增 `render_system_hybrid` 断言 + `main.py` selftest；`run_llm_match.py --mock --mode hybrid` 手验

**Interfaces:**
- Produces（commander.py）:
  - `plan_on_obs(plan, rules) -> callable`：返回 `on_obs(obs) -> (kinds, notes)`，内部调 `plan.dispatch(obs, rules)`；note 加 `"[P] "` 前缀。**全权模式 `run()` 改用它**，输出与现在逐字节一致（`[P] …`）。
  - `Link.__init__(self, sock, hs, slot, on_obs=None)`：删掉 `plan/rules` 参数；`_read_loop` 里更新 `latest/tick` 后：
    ```python
    if self.on_obs is not None:
        kinds, notes = self.on_obs(obs)
        for n in notes: safe_print(n)
        for k in kinds: self.q.put(k)
    ```
    `run()` 里 `Link(sock, hs, args.slot, on_obs=plan_on_obs(plan, rules))`。
- Produces（hybrid.py）:
  - `render_system_hybrid(rules) -> str`：条目表/依赖/参考开局（复用 `commander` 里的文案生成，可抽出公共 helper 或复制）+ 「意图 JSON 格式与字段说明」+「build_order 只列还没开工的；列表不变=不改队列」+「执行器会做什么」+「不要输出坐标/单位 id/逐条指令」+ `/no_think`。
  - `run_hybrid(args) -> int`：镜像 `commander.run()`：握手、`load_rules`、`load_map_layers`、`Executor(rules, layers, plan)`、`Link(..., on_obs=executor.tick)`；每轮 `commander.build_digest(...) + intent_block` → `render_system_hybrid` + user → `commander.call_model(..., timeout=args.timeout, max_tokens=args.max_tokens)`；
    - 成功：`parse_intent` → 合法：`notes = executor.apply_intent(intent)` 逐行 `safe_print`；`fail=0`；记录日志；随后 `safe_print(commander.status_line(obs, rules, plan))`。
    - schema 不合法：`safe_print("[I] 意图不合法：%s（继续执行上一份意图）" % errs[0])`；**不**增加 fail/不进入退避；同样打 `status_line`。
    - 传输/超时/非 JSON：`fail += 1`；`safe_print("[I] 模型超时/无响应：…（继续执行上一份意图）")`；本轮后睡 `backoff_delay(fail)` 秒（不睡 cadence）；不退出（只要 stdout 还活着）。
    - EOF / stdout 死 → 与全权模式相同的收尾（`safe_print` 静默、`silence_stdout`、return 0）。
    - 日志行前缀 `== tick N == PROMPT/RESPONSE/INTENT/ERRORS`（同全权格式，够用即可）。
- Produces（main.py）:
  - `--mode {full,hybrid}` 默认 `full`。
  - `--cadence` 默认 `None`；`main()` 里 `if args.cadence is None: args.cadence = 5 if args.mode == "hybrid" else 3`（用 `argparse.SUPPRESS` 或 `default=None` 后补）。
  - `--selftest` 跑 `selftest()` + `hybrid.selftest()`。
  - 非 `--check`/`--selftest` 时：`mode == "hybrid"` → `hybrid.run_hybrid(args)`，否则 `commander.run(args)`。
- Consumes: Task 1–5。

- [ ] **Step 1: 写断言（先失败）**

```python
sysmsg = render_system_hybrid(rules)
assert "build_order" in sysmsg and "army_target" in sysmsg and "stance" in sysmsg
assert "只列" in sysmsg and "不要输出坐标" in sysmsg and "/no_think" in sysmsg
```

- [ ] **Step 2: 运行确认失败**

- [ ] **Step 3: 实现**（照 Interfaces；`Link` 改造后先跑一次全权 mock 冒烟确认没坏）

- [ ] **Step 4: 运行确认通过**

Run: `python3 bots/llm_commander/main.py --selftest`；`python3 scripts/run_llm_match.py --mock --seeds 1 --no-build`（全权模式仍 OK）。

- [ ] **Step 5: Commit** `git add bots/llm_commander && git commit -m "feat(llm): hybrid run loop, prompt and link callback"`

---

## Task 7: 客户端「代打风格」+ `--mode` 传参

**Files:**
- Modify: `crates/client/src/menu.rs`、`crates/client/src/llm.rs`、`crates/client/src/l10n.rs`、`crates/client/src/main.rs`
- Test: 各文件内联单测

**Interfaces:**
- Produces（menu.rs）:
  - `pub enum Style { Full, Hybrid }`（`Clone + Copy + PartialEq + Eq`）；`pub fn label(self, zh: bool) -> &'static str`（`"全权"/"FULL"`、`"指挥"/"COMMANDER"`）、`pub fn cycle(self) -> Self`、`pub fn cli(self) -> &'static str`（`"full"` / `"hybrid"`）。
  - `LlmLaunch` 增 `pub style: Style`（`form_from_profile`/`profile_from_form` 无关——style 不落盘，默认 Full）。
  - `pub fn cadence_for_style(style: Style, touched: bool, current: u64) -> u64`：`!touched` → Hybrid 5 / Full 3；否则 `current`。
  - `AiModalState` 增 `pub cadence_touched: bool`（Default false；模态里点节奏 `< >` 时置 true；`load()` 载入档案时不置）。
  - 菜单第 6 行「代打风格」：`FORM_ROWS = 6`；行在「我的席位」之后；按钮只在 `my_seat == LocalAi` 时可点，点击 `style = style.cycle(); ai.form.cadence_secs = cadence_for_style(style, ai.cadence_touched, ai.form.cadence_secs);`。
  - `LlmLaunch` 构建处带 `style`。
- Produces（llm.rs）:
  - `llm_bot_argv(addr, meta, map, base_url, model, cadence, log, mode: &str)` 增加 `["--mode", mode]`。
- Produces（main.rs）:
  - `spawn_ai_bot` 调 `llm_bot_argv(..., llm.style.cli())`。
- Produces（l10n.rs 新键）：`"style"`（代打风格/STYLE）、`"full_mode"`（全权/FULL）、`"hybrid_mode"`（指挥/COMMANDER）。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn test_style_cycle_and_cli() {
    assert_eq!(Style::Full.cycle(), Style::Hybrid);
    assert_eq!(Style::Hybrid.cycle(), Style::Full);
    assert_eq!(Style::Full.cli(), "full");
    assert_eq!(Style::Hybrid.cli(), "hybrid");
}

#[test]
fn test_cadence_follows_style_until_touched() {
    assert_eq!(cadence_for_style(Style::Hybrid, false, 3), 5);
    assert_eq!(cadence_for_style(Style::Full, false, 5), 3);
    assert_eq!(cadence_for_style(Style::Hybrid, true, 3), 3);
    assert_eq!(cadence_for_style(Style::Full, true, 8), 8);
}
```
`llm.rs` 的 argv 测试加断言：`--mode` 与值成对出现（`llm_bot_argv(..., "hybrid")` 含 `["--mode","hybrid"]`）。
`menu.rs` 的 FORM_ROWS 断言改为 6（文案「地图/模式/对手/我的席位/代打风格/初始速度」）。

- [ ] **Step 2: 运行确认失败** → `cargo test -p client 2>&1 | grep -E "error\[|cannot find"`

- [ ] **Step 3: 实现**（注意：菜单第 6 行插入后 `menu_layout()` 自动重算，检查 `port_y/status_y/start_r` 仍在 720 内：面板底 = 96+…… < 720，已算过 658）

- [ ] **Step 4: 运行确认通过**

Run: `cargo test -p client 2>&1 | grep -E "test result|FAILED"`（全绿；含既有测试）

- [ ] **Step 5: Commit** `git add crates/client && git commit -m "feat(client): commander style toggle and --mode flag for the llm bot"`

---

## Task 8: 冒烟脚本 + 文档

**Files:**
- Modify: `scripts/run_llm_match.py`、`README.md`、`docs/AGENT_HANDOFF.md`
- Test: 脚本自跑

**Interfaces:**
- Produces: `run_llm_match.py --mode full|hybrid`（默认 full）
  - 传 `--mode` 给 Bot；`--mock` 且 `--mode hybrid` 时假端点返回意图 JSON：
    `{"build_order":["power_plant","refinery"],"miner_target":2,"train":{"infantry":1},"army_target":2,"stance":"defend"}`
  - hybrid 断言：出现 `[I] `、`[E] `、`[P] ` 行；`ticks > 200`；无踢席位；无 `Traceback`；日志存在。
  - 轮次计数 `commands`：`[T=` 行或 `[I] ` 行都算（排除「请求模型」/「意图不合法」等提示行）。
- 文档：README §1.3b 加「代打风格：全权（默认）/ 指挥」段落；HANDOFF §13 增小节（文件、`--mode`、意图字段、执行器职责、不做事项、BUILD_RADIUS 同步债务）。

- [ ] **Step 1: 写脚本改动 + 断言**

- [ ] **Step 2: 跑两种模式冒烟**

Run:
```bash
python3 scripts/run_llm_match.py --mock --seeds 1 --no-build
python3 scripts/run_llm_match.py --mock --mode hybrid --seeds 1 --no-build
```
Expected: 两个都 `OK`。

- [ ] **Step 3: 文档**

- [ ] **Step 4: 一条命令全量验证**

Run: `cargo test --workspace 2>&1 | grep -E "^test result|FAILED|error\[" ; python3 bots/llm_commander/main.py --selftest`

- [ ] **Step 5: Commit** `git add -A scripts docs README.md && git commit -m "docs+test(llm): hybrid commander smoke and docs"`
