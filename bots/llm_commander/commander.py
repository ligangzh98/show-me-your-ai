"""模型侧的全部「翻译」工作：规则表、状态摘要、prompt 渲染。

本模块**不做任何游戏决策**：它把权威观察压成文本，把模型输出翻成协议指令。
"""

import ast
import json
import pathlib
import os
import queue
import select
import socket
import sys
import threading
import time
import traceback
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer

import protocol

# ---------------------------------------------------------------------------
# 规则表（data/factions/first.toml）
# ---------------------------------------------------------------------------

try:  # Python ≥ 3.11
    import tomllib
except ImportError:  # pragma: no cover - 兜底解析器单独有测试
    tomllib = None


def _literal(text):
    """把 TOML 值文本转成 Python 值（覆盖本仓数据表用到的形态）。"""
    t = text.strip()
    if t.startswith("{") and t.endswith("}"):
        # 内联表：{ capacity = 300, amount_per_tick = 5 }
        out = {}
        for part in t[1:-1].split(","):
            if "=" in part:
                k, v = part.split("=", 1)
                out[k.strip()] = _literal(v)
        return out
    t = t.replace("true", "True").replace("false", "False")
    return ast.literal_eval(t)


def _parse_fallback(path):
    """极简 TOML 解析兜底（无 tomllib 时）：`[[table]]` + `key = value`。"""
    out = {}
    cur = None
    pending_key = None
    pending = ""
    depth = 0
    with open(path, "r", encoding="utf-8") as fh:
        for raw in fh:
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            if depth == 0 and line.startswith("[[") and line.endswith("]]"):
                name = line[2:-2].strip()
                out.setdefault(name, []).append({})
                cur = out[name][-1]
                continue
            if "=" not in line:
                continue
            key, val = line.split("=", 1)
            key = key.strip()
            val = val.strip()
            if pending_key is not None:
                pending += "\n" + val
                depth += val.count("[") - val.count("]")
                if depth <= 0:
                    target = cur if cur is not None else out
                    target[pending_key] = _literal(pending)
                    pending_key = None
                    pending = ""
                    depth = 0
                continue
            if val.startswith("[") and val.count("[") > val.count("]"):
                pending_key = key
                pending = val
                depth = val.count("[") - val.count("]")
                continue
            target = cur if cur is not None else out
            target[key] = _literal(val)
    return out


def _load_toml(path):
    path = pathlib.Path(path)
    if tomllib is not None:
        with open(path, "rb") as fh:
            return tomllib.load(fh)
    return _parse_fallback(path)


def factions_path(map_path):
    """`<map>/../../factions/first.toml`（与 `engine::load_data` 同口径）。"""
    p = pathlib.Path(map_path).resolve()
    return p.parent.parent / "factions" / "first.toml"


class Rules(dict):
    """条目名 → 字段的映射，同时携带顶层全局规则字段（R1）。

    `rules["build_radius"]` / `rules.build_radius` 读取全局字段；`in` 与迭代
    仍只包含条目名，避免污染 build_order 校验与条目表渲染。
    """

    def __init__(self, items, globals_):
        super().__init__(items)
        self.globals = dict(globals_)

    def __getitem__(self, key):
        if key in self.globals:
            return self.globals[key]
        return super().__getitem__(key)

    def get(self, key, default=None):
        if key in self.globals:
            return self.globals[key]
        return super().get(key, default)

    def __getattr__(self, name):
        globals_ = self.__dict__.get("globals", {})
        if name in globals_:
            return globals_[name]
        raise AttributeError(name)


def load_rules(map_path):
    """条目名 → 决策所需字段 + 顶层全局字段（build_radius 等，R1）。"""
    data = _load_toml(factions_path(map_path))
    items = {}
    for it in data.get("items", []):
        items[it["name"]] = {
            "id": it["id"],
            "cost": it.get("cost", 0),
            "category": it.get("category", ""),
            "produces": it.get("produces"),
            "power": it.get("power", 0),
            "hp": it.get("hp", 0),
            "build_time": it.get("build_time", 1),
            "footprint": it.get("footprint", [1, 1]),
            "is_refinery": bool(it.get("is_refinery", False)),
            "mine_ore": it.get("mine_ore"),
            "weapon": it.get("weapon"),
            # 混合执行器要用：MCV 部署 / 建造厂识别
            "can_deploy": bool(it.get("can_deploy", False)),
            "is_conyard": bool(it.get("is_conyard", False)),
            "produces_conyard": bool(it.get("produces_conyard", False)),
        }
    globals_ = {
        "build_radius": int(data.get("build_radius", 8)),
        "max_queue_per_category": int(data.get("max_queue_per_category", 100)),
        "production_rate_permille": int(data.get("production_rate_permille", 4000)),
    }
    return Rules(items, globals_)


def id_to_name(rules):
    return {v["id"]: k for k, v in rules.items()}


def load_walk(map_path):
    """地图尺寸与可通行格（`walk == 0` = 不可通行）。读不到 → `(0, 0, [])`。"""
    try:
        data = _load_toml(map_path)
    except (OSError, ValueError):
        return (0, 0, [])
    return (data.get("w", 0), data.get("h", 0), data.get("walk", []))


def load_map_layers(map_path):
    """地图两层（walk / build）+ 尺寸；放置合法性判定用。读不到 → 空结构。"""
    empty = {"w": 0, "h": 0, "walk": [], "build": []}
    try:
        data = _load_toml(map_path)
    except (OSError, ValueError):
        return empty
    return {
        "w": data.get("w", 0),
        "h": data.get("h", 0),
        "walk": data.get("walk", []),
        "build": data.get("build", []),
        "ore": data.get("ore", []),
    }


# ---------------------------------------------------------------------------
# 状态摘要（每轮喂给模型的「当前战场」）
# ---------------------------------------------------------------------------

DIRS8 = ["E", "SE", "S", "SW", "W", "NW", "N", "NE"]


def _dir8(dx, dy):
    """位移 → 8 方位名（与 protocol::facing8 同一套扇区直觉即可，只用于描述）。"""
    if dx == 0 and dy == 0:
        return "-"
    # 8 扇区：按角度分桶（atan2 不在 Bot 侧影响任何计算，仅用于文案）
    import math

    ang = math.atan2(dy, dx)
    idx = int(round(ang / (math.pi / 4))) % 8
    return DIRS8[idx]


def _item_name(rules, item_id):
    return id_to_name(rules).get(item_id, "item#%s" % item_id)


def _ascii_map(w, h, walk, obs):
    """1/2 降采样 ASCII：# 障碍/水 · 空地 o 矿 M 己方 E 敌方。"""
    if not w or not h or not walk:
        return "(地图不可用)"
    fw = max(1, w // 2)
    fh = max(1, h // 2)
    grid = [["." for _ in range(fw)] for _ in range(fh)]
    for y in range(min(h, fh * 2)):
        row = walk[y] if y < len(walk) else []
        for x in range(min(w, fw * 2)):
            blocked = (x < len(row) and row[x] == 0) or x >= len(row)
            if blocked:
                grid[y // 2][x // 2] = "#"
    for cell in obs.get("ore", []):
        gx, gy = cell["x"] // 2, cell["y"] // 2
        if 0 <= gy < fh and 0 <= gx < fw and grid[gy][gx] == ".":
            grid[gy][gx] = "o"
    for e in obs["entities"]:
        gx, gy = e["gx"] // 2, e["gy"] // 2
        if 0 <= gy < fh and 0 <= gx < fw:
            grid[gy][gx] = "M" if e["owner"] == obs["you"] else "E"
    return "\n".join("".join(row) for row in grid)


def _own(obs):
    return [e for e in obs["entities"] if e["owner"] == obs["you"]]


def _enemy(obs):
    return [e for e in obs["entities"] if protocol.is_enemy(obs, e["owner"])]


def _nearest(own, e):
    if not own:
        return 999
    return min(max(abs(o["gx"] - e["gx"]), abs(o["gy"] - e["gy"])) for o in own)


def _centroid(units):
    if not units:
        return (0, 0)
    return (
        sum(u["gx"] for u in units) / len(units),
        sum(u["gy"] for u in units) / len(units),
    )


def _enemy_summary(obs, rules):
    enemies = _enemy(obs)
    if not enemies:
        return "（视野内没有敌方单位）"
    own = _own(obs)
    cx, cy = _centroid(own)
    buckets = {}
    for e in enemies:
        name = _item_name(rules, e["kind"])
        b = buckets.setdefault(name, {"count": 0, "near": 999, "gx": 0.0, "gy": 0.0})
        b["count"] += 1
        b["near"] = min(b["near"], _nearest(own, e))
        b["gx"] += e["gx"]
        b["gy"] += e["gy"]
    lines = []
    for name in sorted(buckets):
        b = buckets[name]
        mx = b["gx"] / b["count"] - cx
        my = b["gy"] / b["count"] - cy
        lines.append(
            "- %s ×%d 最近 %d 格 方位 %s"
            % (name, b["count"], b["near"], _dir8(mx, my))
        )
    return "\n".join(lines)


def _own_summary(obs, rules):
    own = _own(obs)
    if not own:
        return "（本席位当前没有任何实体）"
    lines = []
    for e in sorted(own, key=lambda x: (x["id"])):
        name = _item_name(rules, e["kind"])
        extra = []
        if e.get("constructing"):
            prog, total = e["constructing"]
            extra.append("在建 %d/%d" % (prog, total))
        if e.get("primary"):
            extra.append("主厂")
        lines.append(
            "- #%d %s @ (%.0f,%.0f) hp %d/%d %s"
            % (
                e["id"],
                name,
                e["gx"],
                e["gy"],
                e["hp"],
                rules.get(name, {}).get("hp", 0),
                " ".join(extra),
            )
        )
    return "\n".join(lines)


def _queue_summary(obs, rules):
    parts = []
    for q in obs.get("production", []):
        parts.append(
            "%s %s %d/%d"
            % (
                q["category"],
                _item_name(rules, q["item"]),
                q["progress"],
                q["total"],
            )
        )
    if not parts:
        parts.append("（空闲）")
    return "；".join(parts)


def _pending_summary(obs, rules):
    if not obs.get("pending_placement"):
        return "（无）"
    return "、".join(_item_name(rules, i) for i in obs["pending_placement"])


def _ore_summary(obs):
    ore = obs.get("ore", [])
    if not ore:
        return "（视野内没有矿）"
    near = sorted(ore, key=lambda c: (c["x"] + c["y"]))[:3]
    return "未采完 %d 格；最近矿格 %s" % (
        len(ore),
        "、".join("(%d,%d)" % (c["x"], c["y"]) for c in near),
    )


def _split_walk(walk, map_size):
    """兼容两种入参：`load_walk()` 的三元组，或裸的 `walk` 网格 + 尺寸。"""
    if isinstance(walk, tuple) and len(walk) == 3 and isinstance(walk[2], list):
        return walk[0], walk[1], walk[2]
    w, h = map_size if map_size else (0, 0)
    return w, h, walk


def build_digest(obs, rules, walk, history, map_size, plan=None):
    """每轮的状态摘要（目标 ≤ 2k tokens）；超长时先裁地图，再裁敌情。"""
    w, h, walk = _split_walk(walk, map_size)
    eco = obs["economy"]
    sec = []
    sec.append("== 局面 ==")
    sec.append(
        "tick=%d (%.1fs) 席位=%d 资金=%d 电力=%d/%d"
        % (obs["tick"], obs["tick"] / 20.0, obs["you"], eco["funds"], eco["power_supply"], eco["power_demand"])
    )
    sec.append("生产队列：%s" % _queue_summary(obs, rules))
    sec.append("已完成未放置：%s" % _pending_summary(obs, rules))
    sec.append("")
    sec.append("== 己方实体 ==")
    sec.append(_own_summary(obs, rules))
    sec.append("")
    sec.append("== 敌方（视野内聚合） ==")
    sec.append(_enemy_summary(obs, rules))
    sec.append("")
    if plan is not None:
        snap = plan.snapshot()
        sec.append("== 建筑计划队列（最多 10 项；下次自动派发队头） ==")
        if snap:
            for i, name in enumerate(snap):
                sec.append("%d. %s" % (i + 1, name))
        else:
            sec.append("（空）")
        sec.append("")
    sec.append("== 矿脉 ==")
    sec.append(_ore_summary(obs))
    sec.append("")
    sec.append("== 地图 (1/2 采样；# 障碍/水 . 空地 o 矿 M 己方 E 敌方) ==")
    sec.append(_ascii_map(w, h, walk, obs))
    sec.append("")
    sec.append("== 上一轮 ==")
    sec.append("\n".join(history[-3:]) if history else "（无）")

    text = "\n".join(sec)
    # 篇幅保护：先丢地图，再丢敌情细节，最后丢矿脉。
    if len(text) > 12000:
        sec_map_dropped = [s for s in sec if s != "" and s != _ascii_map(w, h, walk, obs)]
        text = "\n".join(sec_map_dropped + ["", "== 地图 == (省略：篇幅)"])
    if len(text) > 12000:
        text = text[:11900] + "\n…（后略）"
    return text


# ---------------------------------------------------------------------------
# 模型输出解析与校验（只翻译，不决策）
# ---------------------------------------------------------------------------

MAX_TRAIN_QUEUED = 5
_CAT_LABEL = {"infantry": "兵营", "vehicle": "车厂", "building": "建筑"}

VALID_OPS = {
    "build",
    "place",
    "train",
    "mine",
    "move",
    "attack",
    "stop",
    "deploy",
    "cancel_deploy",
    "repair",
    "sell",
    "set_primary",
    # 建筑计划队列（Bot 侧，不改引擎/协议）
    "plan_build",
    "unplan_build",
    "cancel_build",
}


def _extract_json_obj(text, want_keys=("commands",), max_tries=200):
    """从文本里逐对象抽取 JSON（容忍思考内容里的非法花括号/代码块/多对象）。

    返回最后一个含 `want_keys` 任一键的 dict；`want_keys=None` 时接受任意 dict。
    找不到返回 None。最多尝试 `max_tries` 个 `{`（防病态输入 O(n²)）。
    """
    if not isinstance(text, str):
        return None
    dec = json.JSONDecoder()
    found = None
    i = text.find("{")
    tries = 0
    while i >= 0 and tries < max_tries:
        tries += 1
        try:
            obj, end = dec.raw_decode(text, i)
            if isinstance(obj, dict) and (
                not want_keys or any(k in obj for k in want_keys)
            ):
                found = obj  # 取最后一个合法候选
            i = text.find("{", end)
        except json.JSONDecodeError:
            i = text.find("{", i + 1)
    return found


def parse_model_output(text):
    """从模型回复里抽出 `commands`（容忍 ```json 包裹与前后闲聊）。

    返回 `(commands, errors)`；解析失败时 commands 为空、errors 说明原因。
    """
    if not isinstance(text, str):
        return [], ["模型输出不是字符串"]
    if not text.strip():
        return [], [
            "模型返回了空内容（thinking 模式把 token 用光了？可加 /no_think 或关思考）"
        ]
    obj = _extract_json_obj(text)
    if obj is None and len(text.strip()) > 200 and "{" not in text:
        return [], [
            "只输出了一堆思考、没等到 JSON（max_tokens 不够？换非思考模型更稳）"
        ]
    if obj is None:
        return [], ["输出里没有可解析的 JSON 对象"]
    if not isinstance(obj, dict):
        return [], ["顶层不是 JSON 对象"]
    raw = obj.get("commands")
    if raw is None:
        return [], ['缺少 "commands"']
    if not isinstance(raw, list):
        return [], ['"commands" 必须是数组']
    cmds = []
    errors = []
    for idx, c in enumerate(raw):
        if isinstance(c, dict):
            cmds.append(c)
        else:
            errors.append("commands[%d] 不是对象" % idx)
    return cmds, errors


def _is_int(v):
    return isinstance(v, int) and not isinstance(v, bool)


def validate_commands(cmds, obs, rules, map_size, plan=None):
    """把模型指令翻成协议 kind；不合法整条丢弃并给出原因（回喂下一轮）。

    这里**不做**资源/放置合法性判断（引擎是权威，失败靠观察回喂）。
    """
    kinds = []
    errors = []
    own = {e["id"] for e in obs["entities"] if e["owner"] == obs["you"]}
    visible = {e["id"] for e in obs["entities"]}
    w, h = map_size
    queued_by_cat = {}
    for q in obs.get("production", []) or []:
        cat = str(q.get("category", "")).lower()
        queued_by_cat[cat] = queued_by_cat.get(cat, 0) + 1
    train_added = {}

    def item_id(name):
        r = rules.get(name) if isinstance(name, str) else None
        return None if r is None else r["id"]

    def units(cmd):
        u = cmd.get("units")
        if not isinstance(u, list) or not u:
            errors.append("units 必须是非空数组")
            return None
        bad = [x for x in u if x not in own]
        if bad:
            errors.append("单位 %s 不属于本席位" % bad)
            return None
        return u

    def cell(cmd):
        x, y = cmd.get("x"), cmd.get("y")
        if not _is_int(x) or not _is_int(y):
            errors.append("坐标必须是整数：(%r,%r)" % (x, y))
            return None
        if not (0 <= x < w and 0 <= y < h):
            errors.append("坐标越界：(%d,%d)" % (x, y))
            return None
        return x, y

    for cmd in cmds:
        op = cmd.get("op")
        if op not in VALID_OPS:
            errors.append("未知 op：%r" % (op,))
            continue
        if op == "plan_build":
            items = cmd.get("items")
            if (
                not isinstance(items, list)
                or not items
                or not all(isinstance(x, str) for x in items)
            ):
                errors.append("plan_build 需要 items 数组（建筑名）")
                continue
            bad = [x for x in items if rules.get(x, {}).get("category") != "building"]
            if bad:
                errors.append("只能计划建筑：%s" % bad)
                continue
            if plan is None:
                errors.append("计划队列不可用")
                continue
            _, errs = plan.add(items, front=bool(cmd.get("front", False)))
            errors.extend(errs)
            continue
        if op == "unplan_build":
            if plan is None:
                errors.append("计划队列不可用")
                continue
            if cmd.get("all"):
                plan.clear()
                continue
            item = cmd.get("item")
            idx = cmd.get("index", 0)
            if not isinstance(item, str) or item not in rules:
                errors.append("unplan_build 需要已知条目名：%r" % (item,))
                continue
            if not _is_int(idx) or idx < 0:
                errors.append("index 必须是非负整数")
                continue
            if not plan.remove(item, idx):
                errors.append("计划队列里没有 %s（第 %d 个）" % (item, idx))
                continue
            continue
        if op == "cancel_build":
            kinds.append(protocol.kind_cancel_production("building"))
            continue
        if op in ("build", "train", "place"):
            iid = item_id(cmd.get("item"))
            if iid is None:
                errors.append("未知条目：%r" % (cmd.get("item"),))
                continue
        if op == "build":
            kinds.append(protocol.kind_build(iid))
        elif op == "train":
            name = cmd.get("item")
            cat = rules.get(name, {}).get("category", "")
            existing = queued_by_cat.get(cat, 0)
            added = train_added.get(cat, 0)
            if existing + added >= MAX_TRAIN_QUEUED:
                label = _CAT_LABEL.get(cat, cat or "同类")
                errors.append(
                    "%s队列已有 %d 个，最多 %d 个，已丢弃多余 train"
                    % (label, existing, MAX_TRAIN_QUEUED)
                )
                continue
            train_added[cat] = added + 1
            kinds.append(protocol.kind_train(iid))
        elif op == "place":
            at = cell(cmd)
            if at is None:
                continue
            kinds.append(protocol.kind_place(iid, at[0], at[1]))
        elif op == "mine":
            u = units(cmd)
            if u is not None:
                kinds.append(protocol.kind_mine(u))
        elif op == "move":
            u = units(cmd)
            at = cell(cmd)
            if u is not None and at is not None:
                kinds.append(protocol.kind_move(u, at[0], at[1]))
        elif op == "attack":
            u = units(cmd)
            target = cmd.get("target")
            if u is None:
                continue
            if target not in visible:
                errors.append("attack 目标 %r 不在观察里" % (target,))
                continue
            kinds.append(protocol.kind_attack(u, target))
        elif op == "stop":
            u = units(cmd)
            if u is not None:
                kinds.append(protocol.kind_stop(u))
        elif op in ("deploy", "cancel_deploy"):
            unit = cmd.get("unit")
            if unit not in own:
                errors.append("单位 %r 不属于本席位" % (unit,))
                continue
            kinds.append(
                protocol.kind_deploy(unit)
                if op == "deploy"
                else protocol.kind_cancel_deploy(unit)
            )
        elif op in ("repair", "sell", "set_primary"):
            b = cmd.get("building")
            if b not in own:
                errors.append("建筑 %r 不属于本席位" % (b,))
                continue
            if op == "repair":
                kinds.append(protocol.kind_repair(b, bool(cmd.get("on", True))))
            elif op == "sell":
                kinds.append(protocol.kind_sell(b))
            else:
                kinds.append(protocol.kind_set_primary(b))
    return kinds, errors


# ---------------------------------------------------------------------------
# prompt 渲染
# ---------------------------------------------------------------------------

OP_LIST = (
    '{"op":"build","item":"power_plant"}',
    '{"op":"place","item":"power_plant","x":30,"y":40}',
    '{"op":"train","item":"infantry"}',
    '{"op":"mine","units":[12,13]}',
    '{"op":"move","units":[21,22],"x":55,"y":60}',
    '{"op":"attack","units":[21,22],"target":77}',
    '{"op":"stop","units":[21]}',
    '{"op":"deploy","unit":3}',
    '{"op":"cancel_deploy","unit":3}',
    '{"op":"repair","building":8,"on":true}',
    '{"op":"sell","building":9}',
    '{"op":"set_primary","building":8}',
    '{"op":"plan_build","items":["refinery","barracks"]}',
    '{"op":"plan_build","items":["power_plant"],"front":true}',
    '{"op":"unplan_build","item":"refinery","index":0}',
    '{"op":"unplan_build","all":true}',
    '{"op":"cancel_build"}',
)


def build_ticks(rule, rate=protocol.PRODUCTION_RATE_PERMILLE):
    """条目真实建造 tick：部署产物（建造厂）用 build_time，其余按 cost/速率。

    A12 / R1：速率来自规则表 `production_rate_permille`（缺省回退协议常量）。
    """
    if rule.get("is_conyard"):
        return int(rule.get("build_time", 1))
    cost = int(rule.get("cost", 0))
    if not rate or int(rate) <= 0:
        rate = protocol.PRODUCTION_RATE_PERMILLE
    rate = int(rate)
    return (cost * 1000 + rate - 1) // rate


def item_table_lines(rules):
    """条目表（名字 造价 类别 产能 电力 生命 建造耗时 占地）；全权/指挥共用。"""
    lines = []
    rate = protocol.PRODUCTION_RATE_PERMILLE
    try:
        rate = int(rules.get("production_rate_permille", rate))
    except (TypeError, ValueError):
        rate = protocol.PRODUCTION_RATE_PERMILLE
    for name in sorted(rules, key=lambda n: rules[n]["id"]):
        r = rules[name]
        if r.get("is_conyard"):
            timing = "建造耗时=%d tick（部署 build_time）" % int(r.get("build_time", 1))
        else:
            ticks = build_ticks(r, rate)
            timing = "建造耗时≈%d tick（%.1f 秒，满电）" % (ticks, ticks / 20.0)
        lines.append(
            "- %-14s cost=%-5d %-9s produces=%-9s power=%-4d hp=%-5d %s fp=%sx%s"
            % (
                name,
                r["cost"],
                r["category"],
                r["produces"] or "-",
                r["power"],
                r["hp"],
                timing,
                r["footprint"][0],
                r["footprint"][1],
            )
        )
    return lines


def render_system(rules):
    lines = []
    lines.append("你是一局即时战略游戏的指挥官。你只能操作自己的阵营，输出必须是 JSON。")
    lines.append("")
    lines.append("只输出 JSON，不要输出思考过程、不要解释、不要代码块。")
    lines.append("（Qwen3 系模型请按 /no_think 处理：直接给 JSON。）")
    lines.append("")
    lines.append("输出格式（严格）：")
    lines.append('{"reasoning":"一句话为什么","commands":[ ... ]}')
    lines.append("commands 为空数组表示本轮不动。不要输出 JSON 以外的任何文字。")
    lines.append("")
    lines.append("可用指令（op）：")
    for op in OP_LIST:
        lines.append("  " + op)
    lines.append("")
    lines.append("规则：坐标是格子整数（不是像素）；单位/建筑用观察里的 #id；")
    lines.append("条目一律写名字（不是数字 id）；只能指挥己方实体。")
    lines.append("")
    lines.append("条目表（名字 造价 类别 产能 电力 生命 建造耗时 占地）：")
    lines.extend(item_table_lines(rules))
    lines.append("")
    lines.append("依赖关系：")
    lines.append("- 基地车(mcv) 先 deploy 成建造厂(conyard)，之后才能建建筑。")
    lines.append("- 兵营(barracks) 产步兵；战车工厂(war_factory) 产载具。")
    lines.append("- 精炼厂(refinery) 是矿车(miner) 的卸货点：没有它，采矿赚不到钱。")
    lines.append("- 电厂(power_plant) 提供电力；电力不足会拖慢生产。")
    lines.append("- 建筑完成后进入「已完成未放置」，必须再发 place 才会出现在地图上。")
    lines.append("")
    lines.append("【建造规则（重要，必须遵守）】")
    lines.append("- 造建筑一律用 plan_build 排队：即使只造一栋也用它，例如")
    lines.append('  {"op":"plan_build","items":["power_plant","refinery"]}。')
    lines.append("- 不要在 commands 里直接写 build（更不要连写多个 build）：引擎同一时间只能造一栋，")
    lines.append("  多余的会被直接拒绝，而你会误以为已经排上了。")
    lines.append("- 上限 10 项；front=true 插队；unplan_build 按「名字 + 同名序号」撤项（同一栋可排多次）；")
    lines.append("  cancel_build 取消正在造的那一栋（已付的钱会按进度退）。")
    lines.append("- Bot 会在上一栋造完后自动接着造，不需要你每轮重发；计划队列会回显在下一轮状态里。")
    lines.append("")
    lines.append("一条参考开局（参考，不强制）：")
    lines.append("deploy 基地车 → 建造厂 → 电厂 → 精炼厂 → 战车工厂/兵营 → 矿车 → 出兵推线。")
    lines.append("")
    lines.append("/no_think")
    return "\n".join(lines)


def render_user(digest):
    return "当前战场如下。请给出本轮指令（JSON）：\n\n" + digest


def render_prompt(digest, rules):
    return [
        {"role": "system", "content": render_system(rules)},
        {"role": "user", "content": render_user(digest)},
    ]


DEFAULT_HISTORY_TURNS = 16
DEFAULT_HISTORY_CHARS = 40000


def _history_assistant_message(message):
    out = {"role": "assistant", "content": ""}
    content = message.get("content")
    if isinstance(content, str):
        out["content"] = content
    elif content is not None:
        out["content"] = str(content)
    for key in ("reasoning_content", "reasoning"):
        val = message.get(key)
        if isinstance(val, str) and val:
            out[key] = val
    return out


class Conversation:
    """同一局游戏内跨轮次保留 user/assistant 历史，让推理端复用前缀缓存。

    每轮消息 = system + 之前所有成功的 (user, assistant) + 本轮 user。
    超过轮数/字符预算时整段清空：只删最旧的轮次会让前缀从头就对不上缓存，
    等于每轮都要重读保留的全部历史，不如重开一段对话。
    """

    def __init__(
        self,
        system_content,
        max_turns=DEFAULT_HISTORY_TURNS,
        max_chars=DEFAULT_HISTORY_CHARS,
    ):
        self.system = {"role": "system", "content": system_content}
        self.turns = []
        self.max_turns = max(1, int(max_turns))
        self.max_chars = max(1, int(max_chars))
        self._chars = 0

    def reset(self):
        self.turns = []
        self._chars = 0

    def messages(self, user_content):
        out = [self.system]
        for user, assistant in self.turns:
            out.append(user)
            out.append(assistant)
        out.append({"role": "user", "content": user_content})
        return out

    def commit(self, user_content, assistant_message):
        """记录一轮成功交换；返回 False 表示没有可记录的回复（如请求失败）。"""
        if not isinstance(assistant_message, dict):
            return False
        user = {"role": "user", "content": user_content}
        assistant = _history_assistant_message(assistant_message)
        self.turns.append((user, assistant))
        self._chars += len(user_content) + sum(
            len(v) for k, v in assistant.items() if k != "role" and isinstance(v, str)
        )
        if len(self.turns) > self.max_turns or self._chars > self.max_chars:
            self.reset()
        return True


# ---------------------------------------------------------------------------
# 失败策略 / 摘要行
# ---------------------------------------------------------------------------


_STDOUT_OK = True


def stdout_ok():
    """stdout 管道还活着吗（客户端关窗口会把读端关掉）。"""
    return _STDOUT_OK


def silence_stdout():
    """把 stdout 指向 /dev/null：解释器退出时就不会再 flush 到断掉的管道。"""
    try:
        devnull = os.open(os.devnull, os.O_WRONLY)
        os.dup2(devnull, sys.stdout.fileno())
    except (OSError, AttributeError, ValueError):
        pass


def safe_print(text, stream=None):
    """打一行到 stdout；父进程关掉管道（EPIPE）时返回 False，不抛栈。"""
    global _STDOUT_OK
    if stream is None:
        if not _STDOUT_OK:
            return False
        stream = sys.stdout
    try:
        stream.write(str(text) + "\n")
        stream.flush()
    except (BrokenPipeError, OSError):
        _STDOUT_OK = False
        return False
    return True


class AsyncLog:
    """非阻塞日志：调用线程只入队（满则丢弃），后台线程负责写 stdout。"""

    def __init__(self, maxsize=256, writer=None):
        self.q = queue.Queue(maxsize=maxsize)
        self.writer = writer
        self.dropped = 0
        self.thread = None
        self._start_lock = threading.Lock()

    def put(self, text):
        if self.thread is None:
            self._ensure_thread()
        try:
            self.q.put_nowait(str(text))
            return True
        except queue.Full:
            self.dropped += 1
            return False

    def _ensure_thread(self):
        if self.thread is not None:
            return
        with self._start_lock:
            if self.thread is None:
                self.thread = threading.Thread(target=self._run, daemon=True)
                self.thread.start()

    def _run(self):
        while True:
            text = self.q.get()
            writer = self.writer or safe_print
            try:
                writer(text)
            except Exception:  # noqa: BLE001 - 日志线程永不因写失败退出
                pass


_LOGGER = AsyncLog()


def log(text):
    """线程安全的异步日志（读线程热路径使用，绝不阻塞）。"""
    return _LOGGER.put(text)


class FailurePolicy:
    """连续失败计数：成功一次清零，连续 N 次返回 True（该退出）。"""

    def __init__(self, max_consecutive=3):
        self.max_consecutive = max_consecutive
        self.consecutive = 0

    def ok(self):
        self.consecutive = 0

    def fail(self, reason=""):
        self.consecutive += 1
        return self.consecutive >= self.max_consecutive


def should_count_failure(http_err, kinds):
    """只有传输/解析失败计入「掉线」计数；校验错误只是回喂，不算模型掉线。"""
    return bool(http_err)


def _names(names, item_id):
    if names is None:
        return "#%s" % item_id
    return names.get(item_id, "#%s" % item_id)


def _describe(kind, names):
    """协议 kind → 一句人话（stdout 摘要 / 日志）。"""
    (op, body), = kind.items()
    if op == "Build":
        return "造 %s" % _names(names, body["item"])
    if op == "Place":
        at = body["at"]
        return "放置 %s@(%d,%d)" % (_names(names, body["item"]), at["x"], at["y"])
    if op == "Train":
        return "出 %s" % _names(names, body["item"])
    if op == "Mine":
        return "采矿 ×%d" % len(body["units"])
    if op == "Move":
        to = body["to"]
        return "移动 ×%d→(%d,%d)" % (len(body["units"]), to["x"], to["y"])
    if op == "Attack":
        return "攻击 ×%d→#%s" % (len(body["units"]), body["target"])
    if op == "Stop":
        return "停止 ×%d" % len(body["units"])
    if op == "Deploy":
        return "部署 #%s" % body["unit"]
    if op == "CancelDeploy":
        return "取消部署 #%s" % body["unit"]
    if op == "Repair":
        return "维修 #%s%s" % (body["building"], "" if body.get("on") else "（停）")
    if op == "Sell":
        return "出售 #%s" % body["building"]
    if op == "SetPrimaryProducer":
        return "主厂 #%s" % body["building"]
    return op


class PlanQueue:
    """Bot 本地的**建筑**计划队列（引擎建筑生产是单槽，这里替模型排队）。

    - 上限 [`PlanQueue.MAX_PLAN`]（10 项）；`front=True` 可插队。
    - 取消按「名字 + 同名序号」寻址（同一栋可能出现多次）。
    - [`PlanQueue.dispatch`] 由读线程**每收到一帧观察**就调用：引擎建筑槽空闲且钱够，
      立刻把队头发成 `Build`——不用等模型下一轮（模型一轮 5–30 秒，这段空转才是大头）。
    """

    MAX_PLAN = 10
    DISPATCH_TIMEOUT_TICKS = 15
    MAX_ATTEMPTS = 3

    def __init__(self):
        self.items = []
        self.awaiting = None  # (name, sent_tick)
        self.attempts = {}
        self.lock = threading.Lock()

    def snapshot(self):
        with self.lock:
            return list(self.items)

    def add(self, items, front=False):
        """入队；返回 `(added, errors)`。"""
        added = 0
        errors = []
        with self.lock:
            room = self.MAX_PLAN - len(self.items)
            take = []
            for name in items:
                if len(take) >= room:
                    errors.append("计划队列已满（%d 项）" % self.MAX_PLAN)
                    break
                take.append(name)
            if take:
                if front:
                    self.items[0:0] = take
                else:
                    self.items.extend(take)
                added = len(take)
        return added, errors

    def remove(self, item, index=0):
        """删掉「第 `index` 个 `item`」（同名从 0 数）；找不到返回 False。"""
        with self.lock:
            seen = -1
            for i, name in enumerate(self.items):
                if name == item:
                    seen += 1
                    if seen == index:
                        del self.items[i]
                        return True
            return False

    def clear(self):
        with self.lock:
            n = len(self.items)
            self.items.clear()
            return n

    def replace(self, items):
        """整队替换（指挥模式意图同步用）；返回新队列长度。

        防御性去重：正在施工的那栋（`awaiting`）若恰好是新列表的第一项，
        先吞掉它（模型常把"正在造的"也算进"接下来要造的"）。不动 `awaiting`。
        """
        with self.lock:
            items = list(items)
            if self.awaiting and items and items[0] == self.awaiting[0]:
                items = items[1:]
            self.items = items[: self.MAX_PLAN]
            return len(self.items)

    def dispatch(self, obs, rules):
        """每次收到观察时调用；返回 `(kind 或 None, note 或 None)`。

        `note` 是给人看的一行（自动派发 / 被引擎拒绝后重排）。
        """
        id_name = {v["id"]: k for k, v in rules.items()}
        tick = obs["tick"]
        with self.lock:
            busy = any(q.get("category") == "building" for q in obs.get("production", []))
            pending = {id_name.get(i) for i in obs.get("pending_placement", [])}
            note = None
            retry_pending = False
            if self.awaiting:
                name, sent = self.awaiting
                if busy or name in pending:
                    self.awaiting = None
                    self.attempts.pop(name, None)
                elif tick - sent > self.DISPATCH_TIMEOUT_TICKS:
                    tries = self.attempts.get(name, 0) + 1
                    self.awaiting = None
                    retry_pending = True
                    if tries < self.MAX_ATTEMPTS:
                        self.attempts[name] = tries
                        if len(self.items) < self.MAX_PLAN:
                            self.items.insert(0, name)
                        note = "%s 没造出来，已重新排队（第 %d 次）" % (name, tries)
                    else:
                        self.attempts.pop(name, None)
                        note = "%s 连续 %d 次没造出来，先放弃" % (name, tries)
            # 刚判定「被拒后重排」的这一帧不再立刻重发，留给下一帧。
            # 欠款入队（引擎 0.30.0）：不再等「资金 ≥ 造价」，槽空就发；引擎按进度扣款。
            # 存在已完成未放置建筑时也先不派发：建筑单槽已被占用（A10）。
            has_pending = bool(obs.get("pending_placement"))
            if (
                not retry_pending
                and self.awaiting is None
                and not busy
                and not has_pending
                and self.items
            ):
                name = self.items[0]
                self.items.pop(0)
                self.awaiting = (name, tick)
                note = "开始建造 %s" % name
                return protocol.kind_build(rules[name]["id"]), note
            return None, note


def status_line(obs, rules, plan=None):
    """一行给观战者的「AI 当前在造什么」：生产队列 / 待放置 / 在建 / 部队。

    观战席位的观察里**没有**参赛方的生产队列（协议只把己方生产面发给参赛席位），
    所以这行由 Bot 自己拼好、随 stdout 发给客户端显示。
    """
    names = id_to_name(rules)
    own = [e for e in obs["entities"] if e["owner"] == obs["you"]]

    def pct(prog, total):
        return 0 if not total else int(prog * 100 / total)

    queues = []
    for q in obs.get("production", []):
        queues.append("%s %d%%" % (_names(names, q["item"]), pct(q["progress"], q["total"])))
    pending = [_names(names, i) for i in obs.get("pending_placement", [])]
    building = []
    for e in own:
        if e.get("constructing"):
            prog, total = e["constructing"]
            building.append("%s %d%%" % (_names(names, e["kind"]), pct(prog, total)))

    infantry = vehicle = miner = 0
    for e in own:
        if e.get("constructing"):
            continue
        name = names.get(e["kind"], "")
        r = rules.get(name, {})
        if r.get("category") == "infantry":
            infantry += 1
        elif r.get("category") == "vehicle":
            if r.get("mine_ore"):
                miner += 1
            else:
                vehicle += 1

    parts = ["生产：" + ("；".join(queues) if queues else "空闲")]
    if pending:
        parts.append("待放置：" + "、".join(pending))
    if plan is not None:
        snap = plan.snapshot()
        if snap:
            parts.append("计划：" + " → ".join(snap))
    parts.append("部队：步兵%d 载具%d 矿车%d" % (infantry, vehicle, miner))
    if building:
        parts.append("在建：" + "、".join(building))
    return "[Q] " + " ｜ ".join(parts)


def state_line(tick, kinds, errors, names=None, elapsed=None, seconds=None):
    """stdout 一行摘要：第几 tick/几秒、做了什么、被拒了什么、模型花了多久。"""
    parts = [_describe(k, names) for k in kinds]
    if errors:
        head = "拒绝：" + "；".join(errors[:3])
        if len(errors) > 3:
            head += " 等 %d 条" % len(errors)
        parts.append(head)
    if not parts:
        parts.append("本轮不动")
    # 通俗前缀：`16.1秒｜思考3.2秒｜造 …`（面板上不出现 T/E/I/P 这类代号）
    if seconds is not None:
        prefix = "%.1f秒" % seconds
    else:
        prefix = "第%d tick" % tick
    if elapsed is not None:
        prefix += "｜思考%.1f秒" % elapsed
    return prefix + "｜" + "；".join(parts)


# ---------------------------------------------------------------------------
# HTTP（OpenAI 兼容）
# ---------------------------------------------------------------------------


def extract_reply(obj):
    """从 `/chat/completions` 响应里取 `(content, error, assistant_message)`。

    thinking 模型（Qwen3 等）可能把内容全写进 `reasoning_content`、`content` 为空，
    这里回退到 reasoning 字段，保证「模型其实答了」的轮次不被当成空回复。
    `assistant_message` 保留原始字段，供下一轮续聊回传（命中前缀缓存）。
    """
    try:
        message = obj["choices"][0]["message"]
    except (KeyError, IndexError, TypeError):
        return "", "响应缺少 choices[0].message", None
    if not isinstance(message, dict):
        return "", "响应缺少 choices[0].message", None
    content = message.get("content") or ""
    if not content.strip():
        content = message.get("reasoning_content") or message.get("reasoning") or ""
    return content, "", message


def extract_content(obj):
    """从 `/chat/completions` 响应里取助手文本。"""
    content, err, _ = extract_reply(obj)
    return content, err


def call_model_reply(base_url, model, api_key, messages, timeout=60.0, max_tokens=1536):
    """调 `/chat/completions`；返回 `(content, error, assistant_message)`。

    `max_tokens` 默认 1536：deepseek-flash / qwen3 这类会先写思考过程的模型，
    512 会在思考中途被截断、永远等不到 JSON。
    """
    url = base_url.rstrip("/") + "/chat/completions"
    body = json.dumps(
        {"model": model, "messages": messages, "temperature": 0, "max_tokens": int(max_tokens)}
    ).encode("utf-8")
    req = urllib.request.Request(
        url, data=body, headers={"Content-Type": "application/json"}
    )
    if api_key:
        req.add_header("Authorization", "Bearer " + api_key)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", "replace")
    except Exception as exc:  # noqa: BLE001 - 端点不可信，一切异常都是「失败」
        return "", "请求失败：%s" % exc, None
    try:
        obj = json.loads(raw)
    except Exception:  # noqa: BLE001
        return "", "端点返回的不是 JSON（可能不是 OpenAI 兼容端点）", None
    return extract_reply(obj)


def call_model(base_url, model, api_key, messages, timeout=60.0, max_tokens=1536):
    """调 `/chat/completions`；返回 `(content, error)`（error 非空即失败）。"""
    content, err, _ = call_model_reply(
        base_url, model, api_key, messages, timeout=timeout, max_tokens=max_tokens
    )
    return content, err


# ---------------------------------------------------------------------------
# 连接（读线程常驻排空 socket + 决策线程按节奏产出）
# ---------------------------------------------------------------------------


def plan_on_obs(plan, rules):
    """全权模式的每帧回调：PlanQueue 自动派发（note 加 `[P] ` 前缀）。"""

    def on_obs(obs):
        kind, note = plan.dispatch(obs, rules)
        notes = ["自动：" + note] if note else []
        kinds = [kind] if kind is not None else []
        return kinds, notes

    return on_obs


class Link:
    """与宿主的连接：读线程独占 socket，决策线程只往队列里放指令。"""

    def __init__(self, sock, hs, slot, on_obs=None, initial_buf=None, log_fn=None):
        self.sock = sock
        self.hs = hs
        self.slot = slot
        # on_obs(obs) -> (kinds, notes)：每帧观察回调（全权 = PlanQueue 派发；指挥 = Executor.tick）
        self.on_obs = on_obs
        self.q = queue.Queue()
        self.lock = threading.Lock()
        self.latest = None
        self.tick = 0
        self.seq = 0
        self.closed = False
        self.initial_buf = bytearray(initial_buf or b"")
        self.log_fn = log_fn or log
        self.decode_failures = 0
        self.dropped_frames = 0
        self._bad = 0
        # 发送必须阻塞写（短超时会把 sendall 截半行）；读用 select 轮询。
        try:
            sock.settimeout(None)
        except OSError:
            pass
        protocol.set_nodelay(sock)
        self.thread = threading.Thread(target=self._read_loop, daemon=True)

    def start(self):
        self.thread.start()

    def snapshot(self):
        with self.lock:
            return self.latest

    def _flush(self):
        cmds = []
        while True:
            try:
                kind = self.q.get_nowait()
            except queue.Empty:
                break
            self.seq += 1
            cmds.append(
                {
                    "player": self.slot,
                    "seq": self.seq,
                    "tick": self.tick,
                    "kind": kind,
                }
            )
        if not cmds:
            return
        try:
            protocol.send_commands(self.sock, cmds)
        except OSError:
            self.closed = True

    def _process_line(self, line):
        """解码一行观察并回调；返回 False 表示连续坏帧过多应退出。"""
        try:
            obs = protocol.decode_observation(
                protocol.decode_line(line.decode("utf-8")), self.hs
            )
        except Exception as exc:  # noqa: BLE001 - 坏帧只丢这一帧
            self._bad += 1
            self.decode_failures += 1
            if self._bad == 1 or self._bad % 100 == 0:
                self.log_fn("[link] 观察解码失败 %d 次：%r" % (self._bad, exc))
            if self._bad >= 200:
                self.log_fn("[link] 连续解码失败，退出")
                return False
            return True
        self._bad = 0
        with self.lock:
            self.latest = obs
            self.tick = obs["tick"]
        if self.on_obs is not None:
            try:
                kinds, notes = self.on_obs(obs)
            except Exception:  # noqa: BLE001 - 回调异常不能杀死读线程
                self.log_fn("[link] on_obs 异常：\n" + traceback.format_exc())
                return True
            for n in notes:
                self.log_fn(n)
            for k in kinds:
                self.q.put(k)
            self._flush()
        return True

    def _read_loop(self):
        buf = bytearray(self.initial_buf)
        try:
            # 握手期间预读的开局帧逐行交付，不丢开局。
            while not self.closed:
                i = buf.find(b"\n")
                if i < 0:
                    break
                line = bytes(buf[:i])
                del buf[: i + 1]
                if line.strip() and not self._process_line(line):
                    return
            while not self.closed:
                self._flush()
                try:
                    ready, _, _ = select.select([self.sock], [], [], 0.05)
                except (OSError, ValueError):
                    break
                if not ready:
                    continue
                try:
                    chunk = self.sock.recv(65536)
                except (BlockingIOError, InterruptedError):
                    continue
                except OSError:
                    break
                if not chunk:
                    break
                buf.extend(chunk)
                end = buf.rfind(b"\n")
                if end < 0:
                    continue
                block = bytes(buf[:end])
                del buf[: end + 1]
                lines = [ln for ln in block.split(b"\n") if ln.strip()]
                if not lines:
                    continue
                # 只解码最新一帧；中间积压帧丢弃并计数（宿主队列本身也会丢旧帧）。
                self.dropped_frames += len(lines) - 1
                if not self._process_line(lines[-1]):
                    break
        except Exception:  # noqa: BLE001 - 读线程不得静默死掉
            self.log_fn("[link] 读线程异常：\n" + traceback.format_exc())
        finally:
            self.closed = True


def handshake(sock, slot, meta):
    """先发本地握手 → 收宿主回执 → 逐字段核对（与 python_miner 同口径）。

    返回 `(hs, leftover: bytearray)`；leftover 是握手期间一并读到的开局帧字节。
    """
    hs = dict(meta)
    hs["slot"] = slot
    hs["role"] = "Player"
    sock.sendall((protocol.encode_line(hs) + "\n").encode("utf-8"))
    reply, leftover = protocol.handshake_read(sock)
    remote = protocol.decode_handshake(protocol.decode_line(reply))
    protocol.verify_handshake(hs, remote)
    try:
        sock.settimeout(None)
    except OSError:
        pass
    protocol.set_nodelay(sock)
    return hs, leftover


# ---------------------------------------------------------------------------
# 主循环
# ---------------------------------------------------------------------------


def _log(path, text):
    if not path:
        return
    target = pathlib.Path(path)
    try:
        target.parent.mkdir(parents=True, exist_ok=True)
        with open(target, "a", encoding="utf-8") as fh:
            fh.write(text.rstrip() + "\n")
    except OSError:
        pass


def run(args):
    """棋盘循环：每 `cadence` 秒问一次模型，把指令交给读线程发出。"""
    if not args.meta:
        safe_print("[llm] 需要 --meta <host>.handshake.json")
        return 2
    if not args.model:
        safe_print("[llm] 需要 --model <模型名>")
        return 2

    meta = protocol.load_meta(args.meta, args.slot)
    sock = socket.create_connection(_addr(args.addr), timeout=30)
    hs, leftover = handshake(sock, args.slot, meta)
    safe_print(
        "[llm] 握手通过：coord_scale=%d hp_scale=%d money_scale=%d tick_hz=%d"
        % (hs["coord_scale"], hs["hp_scale"], hs["money_scale"], hs["tick_hz"])
    )

    rules = load_rules(args.map)
    w, h, walk = load_walk(args.map)
    names = id_to_name(rules)
    plan = PlanQueue()
    link = Link(
        sock, hs, args.slot, on_obs=plan_on_obs(plan, rules), initial_buf=leftover
    )
    link.start()

    policy = FailurePolicy(3)
    history = []
    conv = Conversation(render_system(rules))
    last_tick = -1
    key = protocol.api_key_from_env()

    while not link.closed:
        started = time.time()
        obs = link.snapshot()
        if obs is not None and obs["tick"] != last_tick:
            last_tick = obs["tick"]
            digest = build_digest(obs, rules, walk, history, (w, h), plan)
            user_content = render_user(digest)
            msgs = conv.messages(user_content)
            # 本地大模型一轮可能十几秒：先给一行「在等模型」，别让面板看着像死了。
            safe_print("%.1f秒｜请求模型…" % (last_tick / float(hs["tick_hz"])))
            started_call = time.time()
            content, err, reply = call_model_reply(
                args.base_url,
                args.model,
                key,
                msgs,
                timeout=float(getattr(args, "timeout", 60.0)),
                max_tokens=int(getattr(args, "max_tokens", 1536)),
            )
            elapsed = time.time() - started_call
            errors = []
            kinds = []
            if err:
                errors.append(err)
                _log(
                    args.log,
                    "== tick %d ==\nERR %s\nPROMPT\n%s\n"
                    % (last_tick, err, digest[:4000]),
                )
            else:
                conv.commit(user_content, reply)
                cmds, perrs = parse_model_output(content)
                kinds, verrs = validate_commands(cmds, obs, rules, (w, h), plan)
                # 刚改过计划（或模型直接发了 build 之后）立刻看一眼能否派发。
                kind, note = plan.dispatch(obs, rules)
                if note:
                    safe_print("自动：" + note)
                if kind is not None:
                    kinds.append(kind)
                errors = perrs + verrs
                _log(
                    args.log,
                    "== tick %d ==\nPROMPT\n%s\nRESPONSE\n%s\nKINDS %s\nERRORS %s\n"
                    % (last_tick, digest[:4000], content[:4000], kinds, errors),
                )
            if should_count_failure(bool(err), kinds):
                if policy.fail(err):
                    safe_print("[llm] AI 掉线：%s" % err)
                    return 2
            else:
                policy.ok()
            for kind in kinds:
                link.q.put(kind)
            line = state_line(
                last_tick,
                kinds,
                errors,
                names,
                elapsed=elapsed,
                seconds=last_tick / float(hs["tick_hz"]),
            )
            safe_print(line)
            safe_print(status_line(obs, rules, plan))
            if not stdout_ok():
                # 父进程（客户端）没了：静默退出，让宿主按掉线收尾。
                link.closed = True
                break
            history.append(line)
            history = history[-6:]
        elapsed = time.time() - started
        time.sleep(max(0.05, float(args.cadence) - elapsed))

    safe_print("[llm] 对端关闭，正常收尾")
    try:
        sock.close()
    except OSError:
        pass
    if not stdout_ok():
        silence_stdout()
    return 0


def _addr(addr):
    host, _, port = addr.rpartition(":")
    return (host or "127.0.0.1", int(port))


# ---------------------------------------------------------------------------
# 检测（--check）：两步真实请求，返回一行结果
# ---------------------------------------------------------------------------


def _http_json(url, data=None, api_key="", timeout=5.0):
    """GET/POST 一小段 JSON；返回 `(obj, error)`。"""
    req = urllib.request.Request(
        url,
        data=None if data is None else json.dumps(data).encode("utf-8"),
        headers={"Content-Type": "application/json"},
    )
    if api_key:
        req.add_header("Authorization", "Bearer " + api_key)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", "replace")
    except Exception as exc:  # noqa: BLE001 - 任何网络/状态错误都是失败
        return None, str(exc)
    try:
        return json.loads(raw), ""
    except Exception:  # noqa: BLE001
        return None, "返回的不是 JSON（可能不是 OpenAI 兼容端点）"


def check_endpoint(base_url, model, api_key, timeout_list=5.0, timeout_chat=10.0):
    """两步探活：列模型（含密钥）+ 一次 JSON 合规补全。"""
    started = time.time()
    base = base_url.rstrip("/")

    models, err = _http_json(base + "/models", None, api_key, timeout_list)
    if err:
        return {
            "ok": False,
            "step": "models",
            "error": "连接失败：%s" % err,
            "hint": "Ollama 未启动？先 `ollama serve`；地址一般以 /v1 结尾",
        }
    ids = []
    for row in (models or {}).get("data", []) or []:
        if isinstance(row, dict) and isinstance(row.get("id"), str):
            ids.append(row["id"])
    if not ids:
        return {
            "ok": False,
            "step": "models",
            "error": "端点没有列出任何模型",
            "hint": "先 `ollama pull <模型>`",
        }
    chosen = model or ids[0]
    if model and model not in ids:
        return {
            "ok": False,
            "step": "model_missing",
            "error": "端点没有这个模型：%s" % model,
            "hint": "可用：" + ", ".join(ids[:8]),
        }

    payload = {
        "model": chosen,
        "messages": [
            {"role": "system", "content": "只输出 JSON，不要代码块"},
            {"role": "user", "content": '输出 {"ok":true}'},
        ],
        "temperature": 0,
        "max_tokens": 32,
    }
    obj, err = _http_json(base + "/chat/completions", payload, api_key, timeout_chat)
    if err:
        return {
            "ok": False,
            "step": "chat",
            "error": "补全请求失败：%s" % err,
            "hint": "检查模型名/参数；部分端点不支持 chat/completions",
        }
    content, cerr = extract_content(obj)
    if cerr:
        return {
            "ok": False,
            "step": "chat_json",
            "error": cerr,
            "hint": "端点不是 OpenAI 兼容格式",
        }
    obj2 = _extract_json_obj(content, want_keys=("ok",))
    if not isinstance(obj2, dict) or "ok" not in obj2:
        snippet = (content or "").strip().replace("\n", " ")[:80]
        thinking = ("reasoner" in chosen.lower()) or ("r1" in chosen.lower())
        # 端点上如果有非思考模型，直接点名推荐。
        alt = next(
            (
                i
                for i in ids
                if "reasoner" not in i.lower()
                and "thinking" not in i.lower()
                and "r1" not in i.lower()
            ),
            None,
        )
        if not snippet:
            error = "模型返回了空 content（thinking 模型把 token 用在思考上了）"
            hint = (
                ("换成 %s，或在端点侧关掉思考" % alt)
                if (thinking and alt)
                else "换成非思考模型，或在端点侧关掉思考"
            )
        else:
            error = "模型没有按约定返回 JSON；返回内容前 80 字：%s" % snippet
            hint = "换成 instruct 模型；若内容是 HTML，说明被反向代理/网关替换了响应"
        return {
            "ok": False,
            "step": "chat_json",
            "error": error,
            "hint": hint,
        }
    return {
        "ok": True,
        "model": chosen,
        "latency_ms": int((time.time() - started) * 1000),
        "json_ok": True,
    }


# ---------------------------------------------------------------------------
# 假端点（仅 selftest 用；也给 scripts/run_llm_match.py 复用）
# ---------------------------------------------------------------------------


class _FakeHandler(BaseHTTPRequestHandler):
    def _send(self, code, body, ctype="application/json"):
        raw = body if isinstance(body, bytes) else body.encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):  # noqa: N802 - stdlib 命名
        srv = self.server
        if srv.status != 200:
            self._send(srv.status, "")
            return
        self._send(200, json.dumps({"data": [{"id": m} for m in srv.models]}))

    def do_POST(self):  # noqa: N802
        srv = self.server
        length = int(self.headers.get("Content-Length", "0") or 0)
        raw = self.rfile.read(length) if length else b""
        try:
            srv.payloads.append(json.loads(raw.decode("utf-8")))
        except Exception:  # noqa: BLE001 - 记录测试请求，坏 JSON 也留 None
            srv.payloads.append(None)
        if srv.status != 200:
            self._send(srv.status, "")
            return
        if callable(srv.chat_body):
            srv.calls += 1
            body = srv.chat_body(srv.calls)
        else:
            body = srv.chat_body
        message = body if isinstance(body, dict) else {"content": body}
        self._send(200, json.dumps({"choices": [{"message": message}]}))

    def log_message(self, *args):  # 安静
        pass


def start_fake_openai(models, chat_body='{"ok":true}', status=200):
    """本机假 OpenAI 端点（127.0.0.1 随机端口；调用方负责 `shutdown()`）。"""
    srv = HTTPServer(("127.0.0.1", 0), _FakeHandler)
    srv.models = list(models)
    srv.chat_body = chat_body
    srv.calls = 0
    srv.payloads = []
    srv.status = status
    host, port = srv.server_address
    srv.base_url = "http://%s:%d/v1" % (host, port)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv
