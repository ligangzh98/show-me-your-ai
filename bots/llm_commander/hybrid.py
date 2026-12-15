"""「指挥」模式（hybrid）：模型只出高层意图 JSON，执行器落成每 tick 指令。

设计：docs/superpowers/specs/2026-12-15-hybrid-commander-design.md
本模块只被 `--mode hybrid` 使用；全权模式（`--mode full`）不碰这里。
"""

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


def parse_intent(text, rules, map_size):
    """模型回复 → `(Intent, [])` 或 `(None, errors)`（整份拒绝）。

    未知顶层字段、类型/范围不合法、未知或非建筑条目名、越界坐标 → 拒绝。
    """
    if not isinstance(text, str) or not text.strip():
        return None, ["模型输出为空（没有 JSON）"]
    obj = commander._extract_json_obj(text)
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
            elif rules[name].get("category") != "building":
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


# 与引擎 `engine::map::BUILD_RADIUS` 保持一致（引擎改半径这里要同步）。
BUILD_RADIUS = 8


def in_build_radius(x, y, fw, fh, own_buildings):
    """新建筑 `(x,y,fw,fh)` 是否在己方任意建筑足迹边到边 Chebyshev ≤ 8 内。"""
    for bx, by, bw, bh in own_buildings:
        dx = max(0, bx - (x + fw - 1), x - (bx + bw - 1))
        dy = max(0, by - (y + fh - 1), y - (by + bh - 1))
        if dx > dy:
            dx, dy = dy, dx
        if dy <= BUILD_RADIUS:
            return True
    return False


def _item_name_by_id(rules, item_id):
    for name, r in rules.items():
        if r.get("id") == item_id:
            return name
    return None


def _entity_rects(obs, rules):
    rects = []
    for e in obs.get("entities", []):
        name = _item_name_by_id(rules, e["kind"])
        fp = rules.get(name, {}).get("footprint", [1, 1]) if name else [1, 1]
        rects.append((e["gx"], e["gy"], int(fp[0]), int(fp[1])))
    return rects


def _own_building_rects(obs, rules):
    out = []
    for e in obs.get("entities", []):
        if e["owner"] != obs["you"]:
            continue
        name = _item_name_by_id(rules, e["kind"])
        r = rules.get(name, {}) if name else {}
        if r.get("category") == "building":
            fp = r.get("footprint", [1, 1])
            out.append((e["gx"], e["gy"], int(fp[0]), int(fp[1])))
    return out


def find_place_cell(obs, rules, layers, item_id, tried):
    """给待放置建筑找第一个合法格（螺旋由近到远）；无解 → None。

    合法 = 界内 + footprint 每格 `walk!=0 && build!=0` + 不与任何实体重叠 +
    在己方建筑 8 格建造半径内 + `(item_id, x, y)` 没试过。
    """
    w, h = layers.get("w", 0), layers.get("h", 0)
    walk, build_l = layers.get("walk", []), layers.get("build", [])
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
    # 原点：己方建造厂中心（没有就任一己方建筑中心）。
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
    rects = _entity_rects(obs, rules)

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
                if walk[y + dy][x + dx] == 0 or build_l[y + dy][x + dx] == 0:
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
        if not in_build_radius(x, y, fw, fh, buildings):
            continue
        return (x, y)
    return None


class Executor:
    """指挥模式的确定性执行器：意图 → 每帧指令（部署/放置/派发/采矿/出兵/部队）。"""

    def __init__(self, rules, layers, plan):
        self.rules = rules
        self.layers = layers
        self.plan = plan
        self.intent = None
        self.last_build_order = None

    def apply_intent(self, intent):
        """新意图生效：同步计划队列（幂等），返回 `[I]` 行。"""
        self.intent = intent
        if self.last_build_order is None or intent.build_order != self.last_build_order:
            self.plan.replace(intent.build_order)
            self.last_build_order = list(intent.build_order)
        return ["[I] " + intent_summary(intent)]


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
    assert notes[0].startswith("[I] ")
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
