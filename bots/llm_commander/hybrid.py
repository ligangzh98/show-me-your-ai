"""「指挥」模式（hybrid）：模型只出高层意图 JSON，执行器落成每 tick 指令。

设计：docs/superpowers/specs/2026-12-15-hybrid-commander-design.md
本模块只被 `--mode hybrid` 使用；全权模式（`--mode full`）不碰这里。
"""

import json
import socket
import threading
import time
from dataclasses import dataclass, field

import commander
import protocol

# 8 方位 → 单位向量（x 东为正，y 南为正）。
DIRS8 = {
    "E": (1, 0),
    "SE": (1, 1),
    "S": (0, 1),
    "SW": (-1, 1),
    "W": (-1, 0),
    "NW": (-1, -1),
    "N": (0, -1),
    "NE": (1, -1),
}

INTENT_KEYS = {
    "reasoning",
    "build_order",
    "miner_target",
    "train",
    "army_target",
    "stance",
    "attack_target",
}
TRAIN_KEYS = {"infantry", "vehicle"}
MAX_BUILD_ORDER = 10
MINER_TARGET_MAX = 20
ARMY_TARGET_MAX = 50
TRAIN_COUNT_MAX = 20


@dataclass
class Intent:
    reasoning: str = ""
    build_order: list = field(default_factory=list)
    miner_target: int = 2
    train: dict = field(default_factory=dict)
    army_target: int = 0
    stance: str = "defend"
    # 规范化后：("enemy_base", None) | ("dir", name) | ("cell", (x, y))
    attack_target: object = ("enemy_base", None)


def _is_int(v):
    return isinstance(v, int) and not isinstance(v, bool)


def _extract_intent_obj(text):
    """抽出意图 JSON：优先含意图字段的对象，找不到再退回任意合法 dict（便于报未知字段）。"""
    want = tuple(INTENT_KEYS)
    obj = commander._extract_json_obj(text, want_keys=want)
    if obj is None:
        obj = commander._extract_json_obj(text, want_keys=None)
    return obj


def parse_intent(text, rules, map_size):
    """模型回复 → `(Intent, [])` 或 `(None, errors)`（整份拒绝）。

    未知顶层字段、类型/范围不合法、未知或非建筑条目名、越界坐标 → 拒绝。
    """
    if not isinstance(text, str) or not text.strip():
        return None, ["模型输出为空（没有 JSON）"]
    obj = _extract_intent_obj(text)
    if obj is None:
        return None, ["输出里没有可解析的 JSON 对象"]
    if not isinstance(obj, dict):
        return None, ["顶层必须是 JSON 对象"]
    errors = []
    for k in obj:
        if k not in INTENT_KEYS:
            errors.append("未知字段：%s" % k)

    reasoning = obj.get("reasoning", "")
    if not isinstance(reasoning, str):
        errors.append("reasoning 必须是字符串")
        reasoning = ""

    build_order = obj.get("build_order", [])
    if not isinstance(build_order, list) or not all(isinstance(x, str) for x in build_order):
        errors.append("build_order 必须是建筑名数组")
        build_order = []
    else:
        if len(build_order) > MAX_BUILD_ORDER:
            errors.append("build_order 最多 %d 项" % MAX_BUILD_ORDER)
        for name in build_order:
            if name not in rules:
                errors.append("未知条目：%s" % name)
            elif rules[name].get("category") not in ("building", "defense"):
                errors.append("build_order 只能计划建筑：%s" % name)

    miner_target = obj.get("miner_target", 2)
    if not _is_int(miner_target) or not (0 <= miner_target <= MINER_TARGET_MAX):
        errors.append("miner_target 必须是 0..=%d 的整数" % MINER_TARGET_MAX)
        miner_target = 2

    train = obj.get("train", {})
    if not isinstance(train, dict):
        errors.append("train 必须是对象")
        train = {}
    else:
        for k, v in train.items():
            if k not in TRAIN_KEYS:
                errors.append("train 只能有 infantry/vehicle：%s" % k)
            elif not _is_int(v) or not (0 <= v <= TRAIN_COUNT_MAX):
                errors.append("train[%s] 必须是 0..=%d 的整数" % (k, TRAIN_COUNT_MAX))
    train = {k: int(v) for k, v in train.items() if k in TRAIN_KEYS and _is_int(v)}

    army_target = obj.get("army_target", 0)
    if not _is_int(army_target) or not (0 <= army_target <= ARMY_TARGET_MAX):
        errors.append("army_target 必须是 0..=%d 的整数" % ARMY_TARGET_MAX)
        army_target = 0

    stance = obj.get("stance", "defend")
    if stance not in ("defend", "attack"):
        errors.append("stance 必须是 defend 或 attack")
        stance = "defend"

    raw_target = obj.get("attack_target", "enemy_base")
    w, h = map_size
    if raw_target == "enemy_base":
        attack_target = ("enemy_base", None)
    elif isinstance(raw_target, str) and raw_target in DIRS8:
        attack_target = ("dir", raw_target)
    elif (
        isinstance(raw_target, dict)
        and set(raw_target.keys()) == {"x", "y"}
        and _is_int(raw_target["x"])
        and _is_int(raw_target["y"])
        and 0 <= raw_target["x"] < w
        and 0 <= raw_target["y"] < h
    ):
        attack_target = ("cell", (raw_target["x"], raw_target["y"]))
    else:
        errors.append("attack_target 不合法：%r" % (raw_target,))
        attack_target = ("enemy_base", None)

    if errors:
        return None, errors
    return (
        Intent(
            reasoning=reasoning,
            build_order=list(build_order),
            miner_target=miner_target,
            train=train,
            army_target=army_target,
            stance=stance,
            attack_target=attack_target,
        ),
        [],
    )


def intent_summary(intent):
    """`[I]` 行正文：一眼看清本轮意图。"""
    parts = []
    parts.append("造 " + "→".join(intent.build_order) if intent.build_order else "造 （无）")
    parts.append("矿车≥%d" % intent.miner_target)
    if intent.army_target > 0 and intent.train:
        inf = intent.train.get("infantry", 0)
        veh = intent.train.get("vehicle", 0)
        parts.append("兵 步%d:车%d 上限%d" % (inf, veh, intent.army_target))
    else:
        parts.append("不出兵")
    if intent.stance == "defend":
        parts.append("守家")
    else:
        kind, val = intent.attack_target
        if kind == "enemy_base":
            where = "敌基地"
        elif kind == "dir":
            where = "向%s" % val
        else:
            where = "(%d,%d)" % val
        parts.append("进攻 %s" % where)
    return "；".join(parts)


def backoff_delay(fail_count):
    """传输失败后的退避秒数：2 → 4 → 8 → 15（封顶）。"""
    seq = [2, 4, 8, 15]
    idx = max(0, min(int(fail_count) - 1, len(seq) - 1))
    return float(seq[idx])


def next_wait(cadence, elapsed, backoff):
    """本轮结束后的等待秒数。

    失败（`backoff` 非 None）→ **完整等退避**，不被本轮耗时抵扣（超时 60s 后再等 2/4/8/15s）；
    正常 → cadence 减去本轮已花时间（至少 0.05s）。
    """
    if backoff is not None:
        return float(backoff)
    return max(0.05, float(cadence) - float(elapsed))


def classify_content(text, rules, map_size):
    """模型回复归类：`("ok", intent)` / `("parse", 非 JSON) / ("schema", 结构不合法)`。"""
    if not isinstance(text, str) or not text.strip() or _extract_intent_obj(text) is None:
        return None, ["输出里没有可解析的 JSON 对象"], "parse"
    intent, errs = parse_intent(text, rules, map_size)
    if intent is None:
        return None, errs, "schema"
    return intent, [], "ok"


def push_history(history, text):
    """回喂用的「上一轮」历史（只留最近 3 条）。"""
    history.append(text)
    return history[-3:]


# 经济/出兵/部队调度的节拍（tick；20Hz 下 40 tick ≈ 2 秒）。
EXEC_EVERY = 40
# 发出 Place 后等引擎确认的 tick 数；超过仍未生效才把该格记为失败、换下一格。
PLACE_TIMEOUT_TICKS = 15


def in_build_radius(x, y, fw, fh, own_buildings, radius=8):
    """新建筑 `(x,y,fw,fh)` 是否在己方任意建筑足迹边到边 Chebyshev ≤ radius 内。

    R1：radius 取自规则表 `rules["build_radius"]`（find_place_cell 传入）。
    """
    for bx, by, bw, bh in own_buildings:
        dx = max(0, bx - (x + fw - 1), x - (bx + bw - 1))
        dy = max(0, by - (y + fh - 1), y - (by + bh - 1))
        if dx > dy:
            dx, dy = dy, dx
        if dy <= radius:
            return True
    return False


_RULE_INDEX_CACHE = {}
_RING_CACHE = {}


def _rule_index(rules):
    """id → (name, (fw, fh)) 预建字典（按 rules 对象缓存，启动后热路径 O(1)）。"""
    key = id(rules)
    hit = _RULE_INDEX_CACHE.get(key)
    if hit is not None and hit[0] is rules:
        return hit[1]
    if len(_RULE_INDEX_CACHE) >= 8:
        _RULE_INDEX_CACHE.clear()
    index = {}
    for name, r in rules.items():
        iid = r.get("id")
        if iid is None:
            continue
        fp = r.get("footprint", [1, 1])
        index[iid] = (name, (int(fp[0]), int(fp[1])))
    _RULE_INDEX_CACHE[key] = (rules, index)
    return index


def _item_info(rules, item_id):
    return _rule_index(rules).get(item_id)


def _item_name_by_id(rules, item_id):
    hit = _item_info(rules, item_id)
    return hit[0] if hit else None


def _item_footprint(rules, item_id):
    hit = _item_info(rules, item_id)
    return hit[1] if hit else (1, 1)


def _entity_rects(obs, rules):
    rects = []
    index = _rule_index(rules)
    for e in obs.get("entities", []):
        hit = index.get(e["kind"])
        fp = hit[1] if hit else (1, 1)
        rects.append((e["gx"], e["gy"], fp[0], fp[1]))
    return rects


def _own_building_rects(obs, rules):
    out = []
    index = _rule_index(rules)
    for e in obs.get("entities", []):
        if e["owner"] != obs["you"]:
            continue
        hit = index.get(e["kind"])
        if hit and rules.get(hit[0], {}).get("category") in ("building", "defense"):
            fp = hit[1]
            out.append((e["gx"], e["gy"], fp[0], fp[1]))
    return out


def _ring_offsets(rmax):
    """Chebyshev 环偏移表（按旧候选排序键预排好，按半径缓存）。"""
    hit = _RING_CACHE.get(rmax)
    if hit is not None:
        return hit
    if len(_RING_CACHE) >= 8:
        _RING_CACHE.clear()
    offs = []
    for dy in range(-rmax, rmax + 1):
        for dx in range(-rmax, rmax + 1):
            cheb = max(abs(dx), abs(dy))
            if cheb <= rmax:
                offs.append((cheb, abs(dx) + abs(dy), dy, dx))
    offs.sort()
    _RING_CACHE[rmax] = offs
    return offs


def find_place_cell(obs, rules, layers, item_id, tried, extra_rects=()):
    """给待放置建筑找第一个合法格（螺旋由近到远）；无解 → None。

    合法 = 界内 + footprint 每格 `walk!=0 && build!=0` + 不与任何实体重叠 +
    在己方建筑 8 格建造半径内 + `(item_id, x, y)` 没试过。
    """
    w, h = layers.get("w", 0), layers.get("h", 0)
    walk, build_l = layers.get("walk", []), layers.get("build", [])
    ore_l = layers.get("ore", [])
    if not w or not h or not walk or not build_l:
        return None
    if item_id not in _rule_index(rules):
        return None
    fw, fh = _item_footprint(rules, item_id)
    buildings = _own_building_rects(obs, rules)
    if not buildings:
        return None
    # 原点：己方建造厂中心（没有就任一己方建筑中心）。
    index = _rule_index(rules)
    cy = None
    for e in obs.get("entities", []):
        if e["owner"] != obs["you"]:
            continue
        hit = index.get(e["kind"])
        if hit and rules.get(hit[0], {}).get("is_conyard"):
            efp = hit[1]
            cy = (e["gx"] + efp[0] // 2, e["gy"] + efp[1] // 2)
            break
    if cy is None:
        bx0, by0, bw0, bh0 = buildings[0]
        cy = (bx0 + bw0 // 2, by0 + bh0 // 2)
    ox, oy = cy
    rects = _entity_rects(obs, rules) + list(extra_rects)
    occupied = set()
    for ex, ey, ew, eh in rects:
        for yy in range(ey, ey + eh):
            for xx in range(ex, ex + ew):
                occupied.add((xx, yy))

    rmax = min(max(w, h), 26)
    for _cheb, _man, dy, dx in _ring_offsets(rmax):
        x = ox + dx
        y = oy + dy
        if x < 0 or y < 0 or x + fw > w or y + fh > h:
            continue
        if (item_id, x, y) in tried:
            continue
        ok = True
        for fy in range(fh):
            row_walk = walk[y + fy]
            row_build = build_l[y + fy]
            for fx in range(fw):
                if (
                    (x + fx, y + fy) in occupied
                    or row_walk[x + fx] == 0
                    or row_build[x + fx] == 0
                    or (ore_l and ore_l[y + fy][x + fx] > 0)
                ):
                    ok = False
                    break
            if not ok:
                break
        if not ok:
            continue
        if not in_build_radius(x, y, fw, fh, buildings, int(rules.get("build_radius", 8))):
            continue
        return (x, y)
    return None


def _find_place_cell_ref(obs, rules, layers, item_id, tried, extra_rects=()):
    """旧 find_place_cell 参考实现（仅自测对拍用）。"""
    w, h = layers.get("w", 0), layers.get("h", 0)
    walk, build_l = layers.get("walk", []), layers.get("build", [])
    ore_l = layers.get("ore", [])
    if not w or not h or not walk or not build_l:
        return None
    name = _item_name_by_id(rules, item_id)
    if name is None:
        return None
    fp = rules[name].get("footprint", [1, 1])
    fw, fh = int(fp[0]), int(fp[1])
    buildings = _own_building_rects(obs, rules)
    if not buildings:
        return None
    cy = None
    for e in obs.get("entities", []):
        if e["owner"] != obs["you"]:
            continue
        en = _item_name_by_id(rules, e["kind"])
        if en and rules.get(en, {}).get("is_conyard"):
            efp = rules[en].get("footprint", [1, 1])
            cy = (e["gx"] + int(efp[0]) // 2, e["gy"] + int(efp[1]) // 2)
            break
    if cy is None:
        bx0, by0, bw0, bh0 = buildings[0]
        cy = (bx0 + bw0 // 2, by0 + bh0 // 2)
    ox, oy = cy
    rects = _entity_rects(obs, rules) + list(extra_rects)
    cands = []
    rmax = min(max(w, h), 26)
    for y in range(0, h):
        for x in range(0, w):
            cheb = max(abs(x - ox), abs(y - oy))
            if cheb > rmax:
                continue
            cands.append((cheb, abs(x - ox) + abs(y - oy), y, x))
    cands.sort()
    for _cheb, _man, y, x in cands:
        if (item_id, x, y) in tried:
            continue
        if x + fw > w or y + fh > h:
            continue
        ok = True
        for dy in range(fh):
            for dx in range(fw):
                if (
                    walk[y + dy][x + dx] == 0
                    or build_l[y + dy][x + dx] == 0
                    or (ore_l and ore_l[y + dy][x + dx] > 0)
                ):
                    ok = False
                    break
            if not ok:
                break
        if not ok:
            continue
        for ex, ey, ew, eh in rects:
            if x < ex + ew and ex < x + fw and y < ey + eh and ey < y + fh:
                ok = False
                break
        if not ok:
            continue
        if not in_build_radius(x, y, fw, fh, buildings, int(rules.get("build_radius", 8))):
            continue
        return (x, y)
    return None


def desired_counts(train, army_target):
    """配比 → 各类目标数量。`train` 是配比不是上限；`army_target` 是总量。"""
    if army_target <= 0:
        return {}
    items = [(k, int(train.get(k, 0))) for k in ("infantry", "vehicle") if int(train.get(k, 0)) > 0]
    total = sum(v for _, v in items)
    if total <= 0:
        return {}
    desired = {k: army_target * v // total for k, v in items}
    rem = army_target - sum(desired.values())
    # 余数按小数部分大者补；并列时 infantry 先。
    order = sorted(
        items,
        key=lambda kv: (-((army_target * kv[1]) % total), 0 if kv[0] == "infantry" else 1, kv[0]),
    )
    for i in range(rem):
        desired[order[i % len(order)][0]] += 1
    return desired


class Executor:
    """指挥模式的确定性执行器：意图 → 每帧指令（部署/放置/派发/采矿/出兵/部队）。"""

    def __init__(self, rules, layers, plan):
        self.rules = rules
        self.layers = layers
        self.plan = plan
        # 启动时预建 id → (name, footprint) 索引，热路径不再线性扫规则表。
        self._index = _rule_index(rules)
        # 决策线程（apply_intent）与读线程（tick）共享 intent/plan/队列状态：
        # 这把锁保证「新意图 + 队列替换 + last_build_order」对读线程原子可见。
        self.lock = threading.Lock()
        self.intent = None
        self.last_build_order = None
        self.deploy_sent = set()
        self.tried_cells = set()
        self.place_warned = set()
        self.place_wait = {}  # item_id -> (x, y, sent_tick)：已发 Place、等引擎确认
        self.place_none = {}  # item_id -> 上次找不到格子的 tick（避免每帧重扫）
        self.last_exec_tick = -10**9

    def apply_intent(self, intent):
        """新意图生效：同步计划队列（幂等），返回 `[I]` 行。"""
        with self.lock:
            self.intent = intent
            if self.last_build_order is None or intent.build_order != self.last_build_order:
                self.plan.replace(intent.build_order)
                self.last_build_order = list(intent.build_order)
        return ["意图：" + intent_summary(intent)]

    def _name_of(self, e):
        hit = self._index.get(e["kind"])
        return hit[0] if hit else None

    def tick(self, obs):
        """每帧（每次收到观察）调用一次。返回 `(kinds, notes)`，notes 已带前缀。"""
        with self.lock:
            return self._tick_locked(obs)

    def _tick_locked(self, obs):
        rules, layers = self.rules, self.layers
        kinds, notes = [], []
        you = obs["you"]
        own = [e for e in obs.get("entities", []) if e["owner"] == you]
        name_of = self._name_of

        # ① 开局部署：己方有 MCV 且没有建造厂 → Deploy（同一 id 只发一次）
        has_conyard = any(
            (nm := name_of(e)) and rules.get(nm, {}).get("is_conyard") for e in own
        )
        if not has_conyard:
            for e in own:
                nm = name_of(e)
                if nm and rules.get(nm, {}).get("can_deploy") and e["id"] not in self.deploy_sent:
                    kinds.append(protocol.kind_deploy(e["id"]))
                    self.deploy_sent.add(e["id"])
                    notes.append("执行：展开基地车 #%d" % e["id"])

        # ③ 建造派发闸门：只有「已完工的己方建造厂」才进行，否则会把 PlanQueue 的重试次数烧光
        conyard_done = any(
            (nm := name_of(e))
            and rules.get(nm, {}).get("is_conyard")
            and e.get("constructing") is None
            for e in own
        )

        # ② 放置：pending_placement 逐项找合法格；发 Place 后等 PLACE_TIMEOUT_TICKS 确认
        tick = obs["tick"]
        pending = list(obs.get("pending_placement", []) or [])
        for item_id in list(self.place_wait):
            if item_id not in pending:
                del self.place_wait[item_id]
        for item_id in list(self.place_warned):
            if item_id not in pending:
                self.place_warned.discard(item_id)
                self.place_none.pop(item_id, None)
        if not pending:
            self.tried_cells.clear()
        extra_rects = []
        for item_id in pending:
            wait = self.place_wait.get(item_id)
            if wait is not None:
                wx, wy, sent = wait
                if tick - sent <= PLACE_TIMEOUT_TICKS:
                    continue  # 还在等引擎确认这一格
                # 超时仍未生效：这一格算失败，换下一格
                self.tried_cells.add((item_id, wx, wy))
                del self.place_wait[item_id]
            last_none = self.place_none.get(item_id)
            if last_none is not None and tick - last_none < EXEC_EVERY:
                continue  # 刚才扫过全图没找到，别每帧重扫
            cell = find_place_cell(
                obs, rules, layers, item_id, self.tried_cells, extra_rects
            )
            if cell is not None:
                x, y = cell
                kinds.append(protocol.kind_place(item_id, x, y))
                self.place_wait[item_id] = (x, y, tick)
                self.place_none.pop(item_id, None)
                nm = _item_name_by_id(rules, item_id)
                notes.append("执行：放置 %s@(%d,%d)" % (nm, x, y))
                fp = rules.get(nm, {}).get("footprint", [1, 1])
                extra_rects.append((x, y, int(fp[0]), int(fp[1])))
            else:
                self.place_none[item_id] = tick
                if item_id not in self.place_warned:
                    self.place_warned.add(item_id)
                    notes.append("执行：找不到 %s 的合法位置" % _item_name_by_id(rules, item_id))

        # ③ 建造队列派发（沿用 PlanQueue：槽空 + 钱够 + 无待放置）
        if conyard_done and self.intent is not None and not pending:
            kind, note = self.plan.dispatch(obs, rules)
            if note:
                notes.append("自动：" + note)
            if kind is not None:
                kinds.append(kind)

        # ④ 周期调度（经济/出兵/部队）
        if tick - self.last_exec_tick >= EXEC_EVERY:
            self.last_exec_tick = tick
            ek, en = self._economy(obs, own)
            kinds.extend(ek)
            notes.extend(en)
        return kinds, notes

    def _economy(self, obs, own):
        rules = self.rules
        kinds, notes = [], []
        intent = self.intent
        name_of = self._name_of
        if intent is None:
            return kinds, notes

        # 采矿：所有矿车发 Mine（协议保证已自动时幂等）
        miners = [e for e in own if (nm := name_of(e)) and rules.get(nm, {}).get("mine_ore")]
        if miners:
            kinds.append(protocol.kind_mine([e["id"] for e in miners]))

        def has_producer(cat):
            return any(
                (nm := name_of(e))
                and rules.get(nm, {}).get("produces") == cat
                and e.get("constructing") is None
                for e in own
            )

        queues = obs.get("production", []) or []

        # 补矿车（欠款入队：不再看手头资金；无队列矿车才补，防刷屏）
        miner_name = next((n for n, r in rules.items() if r.get("mine_ore")), None)
        if miner_name and intent.miner_target > 0 and len(miners) < intent.miner_target:
            miner_id = rules[miner_name]["id"]
            queued_miners = sum(1 for q in queues if q.get("item") == miner_id)
            if not queued_miners and has_producer("vehicle"):
                kinds.append(protocol.kind_train(miner_id))
                notes.append("执行：补矿车")

        # 出兵：按配比算 deficit，取最大者
        desired = desired_counts(intent.train, intent.army_target)
        if desired:
            cur = {"infantry": 0, "vehicle": 0}
            for e in own:
                if e.get("constructing") is not None:
                    continue
                nm = name_of(e)
                if is_combat_unit(nm, rules):
                    cur[rules[nm]["category"]] += 1
            q_counts = {"infantry": 0, "vehicle": 0}
            for q in queues:
                nm = _item_name_by_id(rules, q.get("item"))
                if is_combat_unit(nm, rules):
                    q_counts[rules[nm]["category"]] += 1
            best = None
            for cat in ("infantry", "vehicle"):
                if cat not in desired:
                    continue
                deficit = desired[cat] - (cur[cat] + q_counts[cat])
                if deficit > 0 and (best is None or deficit > best[1]):
                    best = (cat, deficit)
            if best is not None:
                cat = best[0]
                item_name = next(
                    (
                        n
                        for n in sorted(rules, key=lambda k: rules[k]["id"])
                        if is_combat_unit(n, rules) and rules[n].get("category") == cat
                    ),
                    None,
                )
                if (
                    item_name
                    and q_counts[cat] < commander.MAX_TRAIN_QUEUED
                    and has_producer(cat)
                ):
                    # 欠款入队：是否买得起交给引擎按进度扣款（断钱即停滞）
                    kinds.append(protocol.kind_train(rules[item_name]["id"]))
                    notes.append("执行：出兵 %s" % item_name)

        # 部队调度（Task 5 填充）
        ak, an = self._army(obs, own)
        kinds.extend(ak)
        notes.extend(an)
        return kinds, notes

    def _army(self, obs, own):
        rules = self.rules
        intent = self.intent
        if intent is None:
            return [], []
        army = core_units(obs, rules)
        if not army:
            return [], []
        ids = [e["id"] for e in army]
        kinds, notes = [], []
        # 逐单位 10 格索敌（两种姿态通用）：有目标 → 全体 Attack 威胁最高者
        target = pick_attack_target(obs, rules, ids)
        if target is not None:
            kinds.append(protocol.kind_attack(ids, target))
            notes.append("执行：进攻 %d 单位→#%d" % (len(ids), target))
            return kinds, notes
        conyard = _find_conyard(obs, rules)
        if conyard is None:
            return kinds, notes
        cx, cy = _center(conyard, rules)
        if intent.stance == "defend":
            enemies = [
                e
                for e in obs.get("entities", [])
                if protocol.is_enemy(obs, e["owner"])
            ]
            near = [e for e in enemies if _cheb((e["gx"], e["gy"]), (cx, cy)) <= DEFEND_RADIUS]
            if near:
                t = min(near, key=lambda e: (_cheb((e["gx"], e["gy"]), (cx, cy)), e["id"]))
                kinds.append(protocol.kind_attack(ids, t["id"]))
                notes.append("执行：防守反击 %d 单位→#%d" % (len(ids), t["id"]))
                return kinds, notes
            w = int(self.layers.get("w", 0) or 0) or 96
            h = int(self.layers.get("h", 0) or 0) or 96
            rx = min(max(cx + RALLY_OFFSET, 0), w - 1)
            ry = min(max(cy + RALLY_OFFSET, 0), h - 1)
            if any(_cheb((e["gx"], e["gy"]), (rx, ry)) > RALLY_LEASH for e in army):
                kinds.append(protocol.kind_move(ids, rx, ry))
                notes.append("执行：集结 %d 单位→(%d,%d)" % (len(ids), rx, ry))
            return kinds, notes
        tx, ty = resolve_attack_point(obs, rules, self.layers, intent)
        kinds.append(protocol.kind_move(ids, tx, ty))
        notes.append("执行：推进 %d 单位→(%d,%d)" % (len(ids), tx, ty))
        return kinds, notes


DEFEND_RADIUS = 16
RALLY_OFFSET = 3
RALLY_LEASH = 4
ENGAGE_RADIUS = 10


def _cheb(a, b):
    return max(abs(a[0] - b[0]), abs(a[1] - b[1]))


def _center(e, rules):
    nm = _item_name_by_id(rules, e["kind"])
    fp = rules.get(nm, {}).get("footprint", [1, 1]) if nm else [1, 1]
    return (e["gx"] + int(fp[0]) // 2, e["gy"] + int(fp[1]) // 2)


def threat_score(name, rules):
    """威胁分（R3）：hp × damage / cooldown / cost²（整数放大 1e6）；无武器 = 0。"""
    r = rules.get(name, {}) if name else {}
    w = r.get("weapon")
    if not w:
        return 0
    cd = int(w.get("cooldown_ticks", 1)) or 1
    cost = int(r.get("cost", 0))
    if cost <= 0:
        return 0
    damage = int(w.get("damage", 0))
    if damage <= 0:
        return 0
    hp = int(r.get("hp", 0))
    return hp * damage * 1_000_000 // cd // (cost * cost)


def is_combat_unit(name, rules):
    """可作战单位：infantry/vehicle，且排除矿车、基地车（MCV）与任何建造手段。"""
    r = rules.get(name, {}) if name else {}
    if r.get("category") not in ("infantry", "vehicle"):
        return False
    return not (
        r.get("mine_ore")
        or r.get("can_deploy")
        or r.get("produces_conyard")
        or r.get("is_conyard")
    )


def core_units(obs, rules):
    """己方作战单位：is_combat_unit 且不在施工（MCV / 矿车不算）。"""
    out = []
    for e in obs.get("entities", []):
        if e["owner"] != obs["you"] or e.get("constructing") is not None:
            continue
        if is_combat_unit(_item_name_by_id(rules, e["kind"]), rules):
            out.append(e)
    return out


def _find_conyard(obs, rules):
    own = [e for e in obs.get("entities", []) if e["owner"] == obs["you"]]
    for e in own:
        nm = _item_name_by_id(rules, e["kind"])
        if nm and rules.get(nm, {}).get("is_conyard") and e.get("constructing") is None:
            return e
    return None


def pick_attack_target(obs, rules, unit_ids, radius=ENGAGE_RADIUS):
    """逐单位索敌：任一 `unit_ids` 单位 radius 格内的敌方实体为候选；
    先威胁分高、再离最近己方作战单位近、再 EntityId 小。"""
    you = obs["you"]
    id_set = set(unit_ids)
    units = [e for e in obs.get("entities", []) if e["owner"] == you and e["id"] in id_set]
    if not units:
        return None
    cands = []
    for e in obs.get("entities", []):
        if not protocol.is_enemy(obs, e["owner"]):
            continue
        nearest = min(_cheb((u["gx"], u["gy"]), (e["gx"], e["gy"])) for u in units)
        if nearest > radius:
            continue
        nm = _item_name_by_id(rules, e["kind"])
        cands.append((-threat_score(nm, rules) if nm else 0, nearest, e["id"]))
    if not cands:
        return None
    cands.sort()
    return cands[0][2]


def resolve_attack_point(obs, rules, layers, intent):
    """attack 姿态的战略目标点：坐标 / 方位走到边界 / 敌方基地（退化链）/ 地图中心。"""
    kind, val = intent.attack_target
    w = int(layers.get("w", 0) or 0) or 96
    h = int(layers.get("h", 0) or 0) or 96
    if kind == "cell":
        return val
    conyard = _find_conyard(obs, rules)
    if conyard is None:
        return (w // 2, h // 2)
    cx, cy = _center(conyard, rules)
    if kind == "dir":
        dx, dy = DIRS8[val]
        ks = []
        if dx > 0:
            ks.append((w - 1 - cx) // dx)
        elif dx < 0:
            ks.append((0 - cx) // dx)
        if dy > 0:
            ks.append((h - 1 - cy) // dy)
        elif dy < 0:
            ks.append((0 - cy) // dy)
        k = min(ks) if ks else 0
        return (
            max(0, min(w - 1, cx + dx * k)),
            max(0, min(h - 1, cy + dy * k)),
        )
    enemies = [
        e for e in obs.get("entities", []) if protocol.is_enemy(obs, e["owner"])
    ]
    if not enemies:
        return (w // 2, h // 2)
    conyards = [
        e
        for e in enemies
        if rules.get(_item_name_by_id(rules, e["kind"]) or "", {}).get("is_conyard")
    ]
    buildings = [
        e
        for e in enemies
        if rules.get(_item_name_by_id(rules, e["kind"]) or "", {}).get("category") in ("building", "defense")
    ]
    cands = conyards or buildings or enemies
    target = min(cands, key=lambda e: (_cheb((e["gx"], e["gy"]), (cx, cy)), e["id"]))
    return _center(target, rules)


def _intent_to_json(intent):
    """把规范化后的 Intent 写回紧凑 JSON（回显给模型看"当前生效的意图"）。"""
    kind, val = intent.attack_target
    if kind == "cell":
        target = {"x": val[0], "y": val[1]}
    elif kind == "dir":
        target = val
    else:
        target = "enemy_base"
    return json.dumps(
        {
            "build_order": intent.build_order,
            "miner_target": intent.miner_target,
            "train": intent.train,
            "army_target": intent.army_target,
            "stance": intent.stance,
            "attack_target": target,
        },
        ensure_ascii=False,
        separators=(",", ":"),
    )


def render_system_hybrid(rules):
    """指挥模式的系统提示手册：意图 schema + 执行器职责 + 条目表。"""
    lines = []
    lines.append("你是一局即时战略游戏的总指挥。你只做战略决定，具体操作由执行器完成。")
    lines.append("只输出 JSON，不要输出思考过程、不要解释、不要代码块。")
    lines.append("")
    lines.append("输出格式（严格）：")
    lines.append(
        '{"reasoning":"一句话为什么","build_order":["power_plant","refinery"],'
        '"miner_target":3,"train":{"infantry":3,"vehicle":1},"army_target":6,'
        '"stance":"defend","attack_target":"enemy_base"}'
    )
    lines.append("")
    lines.append("字段说明（只允许这些字段，未知字段会导致整份意图作废）：")
    lines.append(
        "- build_order：接下来要造的建筑名顺序（最多 10 项，只能列建筑）。"
        "只列【还没开工】的，正在施工/待放置的不要列；列表不变 = 不改队列；"
        "要追加就给出新的完整剩余列表。"
    )
    lines.append("- miner_target：希望保有的矿车数量（0..20，默认 2）。")
    lines.append(
        '- train：步兵/坦克配比（如 {"infantry":3,"vehicle":1}）；'
        "army_target：作战单位总量上限（0 = 不出兵）。"
    )
    lines.append("- stance：defend（守家）或 attack（进攻）。")
    lines.append(
        '- attack_target：enemy_base / 8 方位 N NE E SE S SW W NW / {"x":整数,"y":整数}。'
    )
    lines.append("")
    lines.append("执行器会自动做这些（不用你下指令）：展开基地车、把完成待放置的建筑放到合法位置、")
    lines.append("按 build_order 排队建造、让矿车采矿与补矿车、按配比出兵、按姿态把部队集结/进攻。")
    lines.append("不要输出坐标、单位 id 或逐条指令（如 place/move/attack/mine/train/build 都不要写）。")
    lines.append("")
    lines.append("条目表（名字 造价 类别 产能 电力 生命 建造耗时 占地）：")
    lines.extend(commander.item_table_lines(rules))
    lines.append("")
    lines.append("依赖关系：")
    lines.append("- 基地车(mcv) 由执行器自动 deploy 成建造厂(conyard)。")
    lines.append("- 兵营(barracks) 产步兵；战车工厂(war_factory) 产载具。")
    lines.append("- 精炼厂(refinery) 是矿车(miner) 的卸货点：没有它，采矿赚不到钱。")
    lines.append("- 电厂(power_plant) 提供电力；电力不足会拖慢生产。")
    lines.append("")
    lines.append("一条参考开局：电厂 → 精炼厂 → 兵营/战车工厂 → 矿车 → 出兵推线。")
    lines.append("")
    lines.append("/no_think")
    return "\n".join(lines)


def run_hybrid(args):
    """指挥模式主循环：模型只更新意图；执行器在 Link 回调里每帧跑。"""
    if not args.meta:
        commander.safe_print("提示：需要 --meta <host>.handshake.json")
        return 2
    if not args.model:
        commander.safe_print("提示：需要 --model <模型名>")
        return 2

    meta = protocol.load_meta(args.meta, args.slot)
    sock = socket.create_connection(commander._addr(args.addr), timeout=30)
    hs, leftover = commander.handshake(sock, args.slot, meta)
    commander.safe_print(
        "提示：握手通过（指挥模式）：coord_scale=%d hp_scale=%d money_scale=%d tick_hz=%d"
        % (hs["coord_scale"], hs["hp_scale"], hs["money_scale"], hs["tick_hz"])
    )

    rules = commander.load_rules(args.map)
    layers = commander.load_map_layers(args.map)
    w, h, walk = commander.load_walk(args.map)
    if not layers["w"]:
        layers["w"], layers["h"], layers["walk"] = w, h, walk
    if not layers["build"]:
        layers["build"] = layers["walk"]
    w, h = layers["w"], layers["h"]

    plan = commander.PlanQueue()
    ex = Executor(rules, layers, plan)
    link = commander.Link(
        sock, hs, args.slot, on_obs=ex.tick, initial_buf=leftover
    )
    link.start()

    fail = 0
    last_tick = -1
    history = []
    conv = commander.Conversation(render_system_hybrid(rules))
    key = protocol.api_key_from_env()
    cadence = float(args.cadence)
    timeout = float(getattr(args, "timeout", 60.0))
    max_tokens = int(getattr(args, "max_tokens", 1536))

    while not link.closed:
        started = time.time()
        obs = link.snapshot()
        wait_backoff = None
        if obs is not None and obs["tick"] != last_tick:
            last_tick = obs["tick"]
            digest = commander.build_digest(obs, rules, layers["walk"], history, (w, h), plan)
            cur = "\n\n== 当前生效的意图 ==\n" + (
                _intent_to_json(ex.intent) if ex.intent is not None else "（无）"
            )
            user_content = digest + cur
            msgs = conv.messages(user_content)
            commander.safe_print(
                "%.1f秒｜请求模型…" % (last_tick / float(hs["tick_hz"] or 20))
            )
            started_call = time.time()
            content, err, reply = commander.call_model_reply(
                args.base_url,
                args.model,
                key,
                msgs,
                timeout=timeout,
                max_tokens=max_tokens,
            )
            elapsed = time.time() - started_call
            if err:
                # 传输/超时：计入退避，继续执行上一份意图
                fail += 1
                wait_backoff = backoff_delay(fail)
                commander.safe_print(
                    "提示：模型超时/无响应：%s（继续执行上一份意图）" % err
                )
                history = push_history(history, "上一轮请求失败：%s" % err[:120])
                commander._log(
                    args.log,
                    "== tick %d ==\nERR %s\nPROMPT\n%s\n"
                    % (last_tick, err, digest[:4000]),
                )
            else:
                conv.commit(user_content, reply)
                intent, errs, kind = classify_content(content, rules, (w, h))
                if kind == "parse":
                    # 不是 JSON：同样算失败、进入退避
                    fail += 1
                    wait_backoff = backoff_delay(fail)
                    commander.safe_print(
                        "提示：模型没有返回 JSON：%s（继续执行上一份意图）" % errs[0]
                    )
                    history = push_history(history, "上一轮没有 JSON：%s" % errs[0][:120])
                    commander._log(
                        args.log,
                        "== tick %d ==\nRESPONSE\n%s\nINTENT_PARSE_ERROR %s\n"
                        % (last_tick, content[:4000], errs),
                    )
                elif kind == "schema":
                    # JSON 能解析但结构不合法：正常 cadence 重跑，错误回喂下一轮
                    commander.safe_print(
                        "提示：意图不合法：%s（继续执行上一份意图）" % errs[0]
                    )
                    history = push_history(
                        history, "上一轮意图不合法：%s" % "；".join(errs[:3])
                    )
                    commander._log(
                        args.log,
                        "== tick %d ==\nRESPONSE\n%s\nINTENT_ERRORS %s\n"
                        % (last_tick, content[:4000], errs),
                    )
                else:
                    fail = 0
                    tick_hz = max(1, int(hs.get("tick_hz", 20)))
                    sec_tag = "%.1f秒｜" % (last_tick / float(tick_hz))
                    for n in ex.apply_intent(intent):
                        # 带秒数前缀：面板与 --report 都能按「N.N秒｜」定位这一轮
                        commander.safe_print(sec_tag + n)
                    history = push_history(
                        history, "上一轮意图已生效：%s" % intent_summary(intent)
                    )
                    commander._log(
                        args.log,
                        "== tick %d ==\nPROMPT\n%s\nRESPONSE\n%s\nINTENT (%s) %s\n"
                        % (
                            last_tick,
                            digest[:4000],
                            content[:4000],
                            "%.1fs" % elapsed,
                            intent_summary(intent),
                        ),
                    )
                commander.safe_print(commander.status_line(obs, rules, plan))
            if not commander.stdout_ok():
                link.closed = True
                break
        time.sleep(next_wait(cadence, time.time() - started, wait_backoff))

    commander.safe_print("提示：对端关闭，正常收尾")
    try:
        sock.close()
    except OSError:
        pass
    if not commander.stdout_ok():
        commander.silence_stdout()
    return 0


def _layer8():
    return {"w": 8, "h": 8, "walk": [[1] * 8 for _ in range(8)], "build": [[1] * 8 for _ in range(8)]}


def selftest():
    rules = commander.load_rules("data/maps/field_96.toml")

    good = (
        '{"build_order":["power_plant","barracks"],"miner_target":3,'
        '"train":{"infantry":3,"vehicle":1},"army_target":6,'
        '"stance":"attack","attack_target":"NE","reasoning":"x"}'
    )
    it, errs = parse_intent(good, rules, (96, 96))
    assert errs == [] and it.build_order == ["power_plant", "barracks"], errs
    assert it.train == {"infantry": 3, "vehicle": 1} and it.stance == "attack"
    assert it.attack_target == ("dir", "NE"), it.attack_target
    assert "power_plant" in intent_summary(it) and "守家" not in intent_summary(it)
    assert "进攻" in intent_summary(it)

    it2, errs = parse_intent("{}", rules, (96, 96))
    assert errs == [] and it2.build_order == [] and it2.miner_target == 2
    assert it2.army_target == 0 and it2.stance == "defend"
    assert it2.attack_target == ("enemy_base", None)
    assert "守家" in intent_summary(it2)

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

    got, errs = parse_intent('{"attack_target":{"x":3,"y":4}}', rules, (96, 96))
    assert errs == [] and got.attack_target == ("cell", (3, 4))
    assert backoff_delay(1) == 2 and backoff_delay(2) == 4
    assert backoff_delay(3) == 8 and backoff_delay(9) == 15

    # ---- Task 3: 意图同步 + 放置搜索 ----
    ex = Executor(rules, _layer8(), commander.PlanQueue())
    i1 = Intent(build_order=["power_plant", "refinery"])
    notes = ex.apply_intent(i1)
    assert ex.plan.snapshot() == ["power_plant", "refinery"], ex.plan.snapshot()
    assert notes[0].startswith("意图：")
    ex.plan.items.pop(0)
    ex.plan.awaiting = ("power_plant", 0)  # 模拟已派发
    ex.apply_intent(i1)  # 同一列表再来一遍：幂等，不重新入队
    assert ex.plan.snapshot() == ["refinery"], ex.plan.snapshot()
    ex.apply_intent(Intent(build_order=["power_plant", "barracks"]))  # 变化→替换；开头 awaiting 同名被吞
    assert ex.plan.snapshot() == ["barracks"], ex.plan.snapshot()
    assert ex.plan.awaiting == ("power_plant", 0)

    lay = _layer8()
    lay["build"][1][1] = 0  # (1,1) 不可建
    fw, fh = rules["power_plant"]["footprint"]
    obs_p = {
        "you": 1,
        "entities": [
            {"id": 1, "owner": 1, "kind": 2, "gx": 2, "gy": 2, "hp": 1500, "constructing": None, "primary": False}
        ],
        "economy": {"funds": 0, "power_supply": 0, "power_demand": 0},
        "production": [],
        "pending_placement": [],
        "ore": [],
    }
    cell = find_place_cell(obs_p, rules, lay, 3, set())
    assert cell is not None
    x, y = cell
    assert not (x == 1 and y == 1)  # 不落在不可建格
    assert not (2 <= x < 5 and 2 <= y < 4)  # 不压在建造厂上
    assert in_build_radius(x, y, fw, fh, [(2, 2, 3, 2)])
    assert not in_build_radius(x, y, fw, fh, [(2 + 40, 2, 3, 2)])
    cell2 = find_place_cell(obs_p, rules, lay, 3, {(3, x, y)})
    assert cell2 is not None and cell2 != cell
    # 无己方建筑 → 没有合法位置
    assert find_place_cell({"you": 1, "entities": []}, rules, lay, 3, set()) is None

    # ---- Task 4: Executor.tick 非部队部分 ----
    def ent(i, kind, x, y, constructing=None):
        return {"id": i, "owner": 1, "kind": kind, "gx": x, "gy": y, "hp": 100,
                "constructing": constructing, "primary": False}

    def obs_of(tick, ents, funds=10000, production=None, pending=None):
        return {"you": 1, "tick": tick, "entities": ents,
                "economy": {"funds": funds, "power_supply": 0, "power_demand": 0},
                "production": production or [], "pending_placement": pending or [], "ore": []}

    # ① 开局部署：有 MCV 无建造厂 → 发一次 Deploy（不重复）
    obs0 = obs_of(1, [ent(7, 1, 3, 3)])
    ex = Executor(rules, lay, commander.PlanQueue())
    ex.apply_intent(Intent(build_order=["power_plant"]))
    kinds, notes = ex.tick(obs0)
    assert {"Deploy": {"unit": 7}} in kinds, kinds
    assert any(n.startswith("执行：") for n in notes), notes
    kinds, _ = ex.tick(obs0)
    assert {"Deploy": {"unit": 7}} not in kinds, "同一 MCV 不得重复发 Deploy"

    # ② 建造厂在建时不派发 Build（Review Focus 1）
    busy = obs_of(2, [ent(7, 2, 3, 3, (50, 100))])
    kinds, _ = ex.tick(busy)
    assert not any("Build" in k for k in kinds), kinds
    done = obs_of(120, [ent(7, 2, 3, 3)])
    kinds, notes = ex.tick(done)
    assert {"Build": {"item": 3}} in kinds and any(n.startswith("自动：") for n in notes), (kinds, notes)

    # ③ build_order 为空 → 永不 Build（Review Focus 2）
    ex2 = Executor(rules, lay, commander.PlanQueue())
    ex2.apply_intent(Intent(build_order=[]))
    kinds, _ = ex2.tick(done)
    assert not any("Build" in k for k in kinds), kinds

    # ④ 放置：pending_placement 非空 → Place 到合法格；同一格不重试
    pend = obs_of(121, [ent(7, 2, 3, 3)], pending=[3])
    kinds, notes = ex.tick(pend)
    pk = [k for k in kinds if "Place" in k]
    assert pk, (kinds, notes)
    at1 = (pk[0]["Place"]["at"]["x"], pk[0]["Place"]["at"]["y"])
    kinds2, _ = ex.tick(pend)
    pk2 = [k for k in kinds2 if "Place" in k]
    at2 = (pk2[0]["Place"]["at"]["x"], pk2[0]["Place"]["at"]["y"]) if pk2 else None
    assert at2 is None or at2 != at1, (at1, at2)

    # ⑤ 配比与出兵/采矿
    assert desired_counts({"infantry": 3, "vehicle": 1}, 6) == {"infantry": 5, "vehicle": 1}
    assert desired_counts({"infantry": 1, "vehicle": 1}, 3) == {"infantry": 2, "vehicle": 1}
    assert desired_counts({"infantry": 1}, 0) == {}

    # 基地完好 + 兵营 + 车厂 + 一台矿车
    base = [ent(1, 2, 3, 3), ent(2, 6, 5, 3), ent(3, 7, 7, 3), ent(4, 5, 10, 10)]
    o_mine = obs_of(200, base)
    ex3 = Executor(rules, lay, commander.PlanQueue())
    ex3.apply_intent(Intent(miner_target=2, train={"infantry": 1}, army_target=2))
    kinds, notes = ex3.tick(o_mine)
    assert {"Mine": {"units": [4], "target": None}} in kinds, kinds
    assert any("Train" in k and k["Train"]["item"] == 5 for k in kinds), kinds  # 补第二台矿车
    # 下一拍：矿车已达标（2 台）→ 只出兵
    o_two = obs_of(240, base + [ent(5, 5, 11, 10)])
    kinds, _ = ex3.tick(o_two)
    assert not any("Train" in k and k["Train"]["item"] == 5 for k in kinds), kinds
    assert any("Train" in k and k["Train"]["item"] == 8 for k in kinds), kinds  # 步兵
    # army_target=0 → 不出兵
    ex4 = Executor(rules, lay, commander.PlanQueue())
    ex4.apply_intent(Intent(miner_target=0, train={"infantry": 5}, army_target=0))
    kinds, _ = ex4.tick(obs_of(200, base))
    assert not any("Train" in k for k in kinds), kinds
    # 没有兵营 → 不出步兵
    ex5 = Executor(rules, lay, commander.PlanQueue())
    ex5.apply_intent(Intent(miner_target=0, train={"infantry": 5}, army_target=5))
    kinds, _ = ex5.tick(obs_of(200, [ent(1, 2, 3, 3)]))
    assert not any("Train" in k for k in kinds), kinds

    # 欠款入队：0 资金也照常下单（补矿车 / 出兵 / 开始建造），不必等攒够钱
    ex_zero = Executor(rules, lay, commander.PlanQueue())
    ex_zero.apply_intent(Intent(miner_target=2, train={"infantry": 1}, army_target=3))
    kz, _ = ex_zero.tick(obs_of(200, base, funds=0))
    assert any("Train" in k and k["Train"]["item"] == 5 for k in kz), kz
    assert any("Train" in k and k["Train"]["item"] == 8 for k in kz), kz
    ex_zero.apply_intent(Intent(build_order=["refinery"]))
    kb, nb = ex_zero.tick(obs_of(240, [ent(1, 2, 3, 3)], funds=0))
    assert {"Build": {"item": 4}} in kb, (kb, nb)

    # ---- Task 5: 部队调度 ----
    def u(i, kind, x, y):
        return {"id": i, "owner": 1, "kind": kind, "gx": x, "gy": y, "hp": 100,
                "constructing": None, "primary": False}

    def en(i, kind, x, y):
        return {"id": i, "owner": 0, "kind": kind, "gx": x, "gy": y, "hp": 100,
                "constructing": None, "primary": False}

    # R3：threat_score 改用 hp×damage/cooldown/cost² 公式（步兵 1953 / 载具 1122）。
    assert threat_score("vehicle", rules) == 1122 and threat_score("infantry", rules) == 1953
    assert threat_score("miner", rules) == 0 and threat_score("conyard", rules) == 0

    # 逐单位 10 格：高威胁步兵离我方第二个步兵 5 格 → 触发；且威胁高于更近的载具
    obs_a = {"you": 1, "entities": [u(1, 8, 10, 10), u(2, 8, 50, 50), en(9, 8, 55, 55), en(10, 9, 12, 10)]}
    assert pick_attack_target(obs_a, rules, [1, 2]) == 9
    obs_b = {"you": 1, "entities": [u(1, 8, 10, 10), en(9, 9, 55, 55)]}
    assert pick_attack_target(obs_b, rules, [1]) is None

    lay20 = {"w": 20, "h": 20, "walk": [], "build": []}
    obs_c = {"you": 1, "entities": [u(1, 2, 5, 5), en(8, 2, 12, 12)]}
    assert resolve_attack_point(obs_c, rules, lay20, Intent(attack_target=("dir", "NE"))) == (12, 0)
    assert resolve_attack_point(obs_c, rules, lay20, Intent(attack_target=("cell", (3, 4)))) == (3, 4)
    assert resolve_attack_point(obs_c, rules, lay20, Intent(attack_target=("enemy_base", None))) == (13, 13)
    obs_d = {"you": 1, "entities": [u(1, 2, 5, 5)]}
    assert resolve_attack_point(obs_d, rules, lay20, Intent(attack_target=("enemy_base", None))) == (10, 10)

    # attack 姿态：10 格内有敌人 → 全体 Attack 威胁最高者
    exa = Executor(rules, lay20, commander.PlanQueue())
    exa.apply_intent(Intent(stance="attack", attack_target=("dir", "NE")))
    k, notes = exa.tick(obs_of(200, obs_a["entities"]))
    atk = [x for x in k if "Attack" in x or "Move" in x]
    assert atk == [{"Attack": {"units": [1, 2], "target": 9}}], (kinds, notes)

    # attack 姿态：10 格内无敌人 → 全体 Move 朝目标点（NE → (12,0)）
    k, notes = exa.tick(obs_of(240, [u(1, 2, 5, 5), u(2, 8, 8, 8)]))
    mv = [x for x in k if "Move" in x]
    assert mv == [{"Move": {"units": [2], "to": {"x": 12, "y": 0}}}], (k, notes)

    # defend 姿态：敌人在建造厂 16 格内 → Attack；否则在集结点附近就不发指令
    exd = Executor(rules, lay20, commander.PlanQueue())
    exd.apply_intent(Intent(stance="defend"))
    k, _ = exd.tick(obs_of(200, [u(1, 2, 5, 5), u(2, 8, 8, 8), en(9, 9, 9, 9)]))
    assert [x for x in k if "Attack" in x] == [{"Attack": {"units": [2], "target": 9}}], k
    k, _ = exd.tick(obs_of(240, [u(1, 2, 5, 5), u(2, 8, 8, 8)]))   # 8,8 距集结点(9,9) ≤4
    assert not [x for x in k if "Attack" in x or "Move" in x], k
    k, _ = exd.tick(obs_of(280, [u(1, 2, 5, 5), u(2, 8, 15, 15)]))  # 离集结点远 → 集结
    assert [x for x in k if "Move" in x] == [{"Move": {"units": [2], "to": {"x": 9, "y": 9}}}], k

    # ---- Fix pass #1: MCV 不是作战单位/不能当坦克训 ----
    assert is_combat_unit("vehicle", rules) is True
    assert is_combat_unit("infantry", rules) is True
    assert is_combat_unit("mcv", rules) is False
    assert is_combat_unit("miner", rules) is False
    assert is_combat_unit("conyard", rules) is False
    assert [e["id"] for e in core_units(obs_of(200, [u(1, 1, 3, 3), u(2, 9, 5, 5), u(3, 8, 6, 6)]), rules)] == [2, 3]

    exv = Executor(rules, lay20, commander.PlanQueue())
    exv.apply_intent(Intent(miner_target=0, train={"vehicle": 1}, army_target=1))
    kv, _ = exv.tick(obs_of(200, [u(1, 2, 5, 5), u(2, 7, 8, 5)]))  # 建造厂 + 车厂
    trains = [k["Train"]["item"] for k in kv if "Train" in k]
    assert trains == [9], trains  # vehicle（坦克）id=9，不是 mcv(1)
    # MCV 在场时：不计入 cur["vehicle"]（否则 army_target=1 会认为已达标不出兵）
    kv, _ = exv.tick(obs_of(240, [u(1, 2, 5, 5), u(2, 7, 8, 5), u(3, 1, 9, 9)]))
    trains = [k["Train"]["item"] for k in kv if "Train" in k]
    assert trains == [9], trains
    # 敌军 MCV 不算高威胁：威胁分 0
    assert threat_score("mcv", rules) == 0

    # ---- Fix pass #2/#3/#4: 退避不被耗时抵扣 / 非 JSON 归类 / 错误回喂 ----
    assert next_wait(5, 60.0, 2) == 2.0
    assert next_wait(5, 1.0, None) == 4.0
    assert next_wait(5, 9.0, None) == 0.05
    it, errs, kind = classify_content("not json at all", rules, (96, 96))
    assert it is None and kind == "parse", (kind, errs)
    it, errs, kind = classify_content("", rules, (96, 96))
    assert it is None and kind == "parse"
    it, errs, kind = classify_content('{"unknown":1}', rules, (96, 96))
    assert it is None and kind == "schema" and "未知字段" in errs[0], errs
    it, errs, kind = classify_content(good, rules, (96, 96))
    assert kind == "ok" and it is not None and errs == []
    h = push_history(["a", "b", "c"], "d")
    assert h == ["b", "c", "d"], h
    d_h = commander.build_digest(
        obs_of(200, [ent(1, 2, 3, 3)]),
        rules,
        _layer8()["walk"],
        ["上一轮意图不合法：未知字段：foo"],
        (8, 8),
    )
    assert "上一轮" in d_h and "未知字段：foo" in d_h, d_h[-300:]

    # ---- Fix pass #5: Executor 并发安全（基础冒烟） ----
    import threading as _th

    exc = Executor(rules, lay20, commander.PlanQueue())
    errs_box = []

    def _writer():
        try:
            for i in range(300):
                exc.apply_intent(
                    Intent(build_order=["power_plant"] if i % 2 else ["barracks"])
                )
        except Exception as e:  # noqa: BLE001
            errs_box.append(e)

    def _reader():
        try:
            o = obs_of(200, [u(1, 2, 5, 5), u(2, 8, 8, 8), u(3, 7, 9, 5)])
            for i in range(300):
                o2 = dict(o)
                o2["tick"] = 200 + i
                exc.tick(o2)
        except Exception as e:  # noqa: BLE001
            errs_box.append(e)

    th1 = _th.Thread(target=_writer)
    th2 = _th.Thread(target=_reader)
    th1.start()
    th2.start()
    th1.join()
    th2.join()
    assert errs_box == [], errs_box
    assert all(n in ("power_plant", "barracks") for n in exc.plan.snapshot())

    # ---- Fix pass #6: 放置等待确认 / 超时换格 / 同帧多栋不重叠 ----
    ex6 = Executor(rules, lay, commander.PlanQueue())
    p1 = obs_of(100, [ent(7, 2, 3, 3)], pending=[3])
    k1, _ = ex6.tick(p1)
    pk1 = [k for k in k1 if "Place" in k]
    assert pk1
    a1 = (pk1[0]["Place"]["at"]["x"], pk1[0]["Place"]["at"]["y"])
    p2 = obs_of(105, [ent(7, 2, 3, 3)], pending=[3])
    assert not [k for k in ex6.tick(p2)[0] if "Place" in k], "等待确认期间不得重发 Place"
    p3 = obs_of(121, [ent(7, 2, 3, 3)], pending=[3])
    k3, _ = ex6.tick(p3)
    pk3 = [k for k in k3 if "Place" in k]
    assert pk3 and (pk3[0]["Place"]["at"]["x"], pk3[0]["Place"]["at"]["y"]) != a1, pk3

    ex7 = Executor(rules, lay, commander.PlanQueue())
    p_two = obs_of(100, [ent(7, 2, 3, 3)], pending=[3, 4])
    kt, _ = ex7.tick(p_two)
    rects = []
    for k in kt:
        if "Place" in k:
            at = k["Place"]["at"]
            itid = k["Place"]["item"]
            nm = _item_name_by_id(rules, itid)
            fp = rules[nm]["footprint"]
            rects.append((at["x"], at["y"], int(fp[0]), int(fp[1])))
    assert len(rects) == 2, rects
    (ax, ay, aw, ah), (bx, by, bw, bh) = rects
    assert not (ax < bx + bw and bx < ax + aw and ay < by + bh and by < ay + ah), rects

    # ---- Task 6: 指挥模式手册 ----
    sysmsg = render_system_hybrid(rules)
    assert "build_order" in sysmsg and "army_target" in sysmsg and "stance" in sysmsg, sysmsg[:200]
    assert "只列" in sysmsg and "不要输出坐标" in sysmsg and "/no_think" in sysmsg
    assert "power_plant" in sysmsg

    # ---- R1：规则表全局字段（build_radius）与矿格过滤 ----
    assert rules["build_radius"] == 8, rules.get("build_radius")
    assert rules.build_radius == 8
    assert in_build_radius(12, 2, 2, 2, [(2, 2, 3, 2)], rules["build_radius"])
    assert not in_build_radius(13, 2, 2, 2, [(2, 2, 3, 2)], rules["build_radius"])
    ore_lay = _layer8()
    ore_lay["ore"] = [[0] * 8 for _ in range(8)]
    for oy in range(8):
        for ox in range(4, 8):
            ore_lay["ore"][oy][ox] = 4000
    cell_ore = find_place_cell(obs_p, rules, ore_lay, 3, set())
    assert cell_ore is not None, "仍有不含矿的合法格"
    cx, cy = cell_ore
    for fy in range(fh):
        for fx in range(fw):
            assert ore_lay["ore"][cy + fy][cx + fx] == 0, ("落在矿上", cell_ore)
    assert cell_ore == _find_place_cell_ref(obs_p, rules, ore_lay, 3, set())

    # ---- R3：threat_score 使用 hp×damage/cooldown/cost² 公式 ----
    si = threat_score("infantry", rules)
    sv = threat_score("vehicle", rules)
    assert si == 125 * 15 * 1_000_000 // 24 // (200 * 200), si
    assert sv == 550 * 30 * 1_000_000 // 30 // (700 * 700), sv
    want_ratio = (125 * 15 / 24 / 200**2) / (550 * 30 / 30 / 700**2)
    assert abs(si / sv - want_ratio) < 0.01, (si, sv, si / sv, want_ratio)
