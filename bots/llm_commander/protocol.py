"""NDJSON 线格式 + 握手 + 观察解码（手写，字段与 `crates/protocol` 逐一对表）。

移植自 `bots/examples/python_miner/main.py`（同一套严格整数与 scale 口径），
只做两处扩展：观察解码保留 `constructing` / `primary` / `ore` 三个决策必需字段，
并补齐全部 12 个 `CommandKind` 构造函数。
"""

import json
import os

MAX_SAFE = 1 << 53
# 全局生产速率的缺省值（‰，相对条目总进度）：4000 = 建造耗时 = cost × 1000 / 4000 = cost/4 tick。
# P6 R1 已移入 first.toml；运行时由 commander.load_rules 读取 `production_rate_permille`
# 传入 build_ticks/item_table_lines。此常量仅作无规则表时的回退默认值。
PRODUCTION_RATE_PERMILLE = 4000


# ---------------------------------------------------------------------------
# 严格整数通道（协议契约：世界量一律整数，禁浮点，|v| <= 2^53）
# ---------------------------------------------------------------------------


def strict_int(value, name):
    """世界量整数校验：拒 bool/float/str，拒 |v| > 2^53（跨语言双精度安全）。"""
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError("%s 必须是整数（浮点禁止）: %r" % (name, value))
    if abs(value) > MAX_SAFE:
        raise ValueError("%s 超出 ±2^53: %r" % (name, value))
    return value


def _validate_ints(node, path):
    """递归校验待发消息里的每个数值都是严格整数。"""
    if isinstance(node, bool):
        raise ValueError("%s 布尔不是协议整数" % path)
    if isinstance(node, int):
        strict_int(node, path)
    elif isinstance(node, float):
        raise ValueError("%s 发出浮点违反协议: %r" % (path, node))
    elif isinstance(node, dict):
        for k, v in node.items():
            _validate_ints(v, "%s.%s" % (path, k))
    elif isinstance(node, (list, tuple)):
        for i, v in enumerate(node):
            _validate_ints(v, "%s[%d]" % (path, i))
    elif node is None or isinstance(node, str):
        pass
    else:
        raise ValueError("%s 不可序列化类型: %r" % (path, type(node)))


def encode_line(msg):
    """手写 NDJSON 编码：严格整数校验 → 单行紧凑 JSON（禁换行）。"""
    _validate_ints(msg, "$")
    line = json.dumps(msg, separators=(",", ":"), ensure_ascii=True)
    if "\n" in line or "\r" in line:
        raise ValueError("NDJSON 单行契约被破坏")
    return line


def _reject_number(token):
    """json 解析钩子：浮点字面量与 NaN/Infinity 一律拒。"""
    raise ValueError("严格整数通道拒绝非整数 JSON number: %s" % token)


def decode_line(line):
    """手写 NDJSON 解码：json 只借语法，浮点在词法层就拒绝。"""
    return json.loads(line, parse_float=_reject_number, parse_constant=_reject_number)


# ---------------------------------------------------------------------------
# scale 换算（坐标/血量/资金）——**全部取自握手字段**
# ---------------------------------------------------------------------------


def to_grid(raw, coord_scale):
    """定点坐标 → 逻辑格：÷ coord_scale（向下取整 = 引擎 div_euclid 口径）。"""
    return raw // coord_scale


def to_hp(raw, hp_scale):
    """血量定点 → 语义血量（÷ hp_scale；显示用，发数仍整数）。"""
    return raw / hp_scale


def to_money(raw, money_scale):
    """资金定点 → 语义资金（÷ money_scale）。"""
    return raw // money_scale


# ---------------------------------------------------------------------------
# 握手
# ---------------------------------------------------------------------------

HS_FIELDS = (
    "engine_version",
    "ruleset_hash",
    "map_hash",
    "coord_scale",
    "hp_scale",
    "money_scale",
    "tick_hz",
    "teams",
    "slot",
    "role",
)


def decode_handshake(obj):
    """握手逐字段校验（缺字段/类型错/浮点即拒）。返回字段 dict。"""
    if not isinstance(obj, dict):
        raise ValueError("握手必须是 JSON 对象")
    for name in HS_FIELDS:
        if name not in obj:
            raise ValueError("握手缺字段: %s" % name)
    for name in ("coord_scale", "hp_scale", "money_scale", "tick_hz"):
        strict_int(obj[name], "handshake.%s" % name)
    strict_int(obj["slot"], "handshake.slot")
    if not isinstance(obj["teams"], list):
        raise ValueError("handshake.teams 必须是数组")
    for i, team in enumerate(obj["teams"]):
        strict_int(team, "handshake.teams[%d]" % i)
        if team < 0 or team > 255:
            raise ValueError("handshake.teams[%d] 越界: %r" % (i, team))
    for name in ("engine_version", "ruleset_hash", "map_hash", "role"):
        if not isinstance(obj[name], str):
            raise ValueError("handshake.%s 必须是字符串" % name)
    return dict(obj)


# ---------------------------------------------------------------------------
# 行缓冲读取 / 握手 / 批量写 / TCP 选项
# ---------------------------------------------------------------------------


def read_line(sock, buf, limit=64 * 1024):
    """从 sock 读到第一个换行；buf 里多读的部分留给后续使用。"""
    while True:
        i = buf.find(b"\n")
        if i >= 0:
            line = bytes(buf[:i])
            del buf[: i + 1]
            return line
        if len(buf) > limit:
            raise ValueError("行过长")
        chunk = sock.recv(65536)
        if not chunk:
            raise ConnectionError("握手期间连接关闭")
        buf.extend(chunk)


def handshake_read(sock, limit=64 * 1024):
    """读一行握手回执，返回 `(reply_line, leftover)`；多读的帧留在 leftover。"""
    buf = bytearray()
    line = read_line(sock, buf, limit)
    return line, buf


def set_nodelay(sock):
    """TCP_NODELAY（socketpair 等非 TCP socket 不支持时静默跳过）。"""
    try:
        import socket

        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    except (OSError, AttributeError):
        pass


def send_commands(sock, cmds):
    """同一帧的多条指令合并成一次 sendall（NDJSON 行，返回发送条数）。"""
    cmds = list(cmds)
    if not cmds:
        return 0
    payload = b"".join((encode_line(cmd) + "\n").encode("utf-8") for cmd in cmds)
    sock.sendall(payload)
    return len(cmds)


def is_enemy(obs, owner):
    """owner 是否为本席位敌人（排除自己与盟友）。"""
    return owner != obs["you"] and owner not in (obs.get("allies") or [])


def verify_handshake(local, remote):
    """逐字段核对本地权威握手与宿主回执（比对序 = 字段契约序）。"""
    for name in HS_FIELDS:
        if local[name] != remote[name]:
            raise RuntimeError(
                "握手拒连：%s 不符（本地 %r ≠ 宿主 %r）"
                % (name, local[name], remote[name])
            )


def load_meta(path, slot):
    """宿主落盘的元数据真源 → 本地权威握手（slot/role 由本 Bot 补齐）。"""
    with open(path, "r", encoding="utf-8") as fh:
        meta = decode_handshake(dict(decode_line(fh.read()), slot=slot, role="Player"))
    return meta


# ---------------------------------------------------------------------------
# 观察解码
# ---------------------------------------------------------------------------

# PF5：`ore` 每 20 tick 才全量下发一次；空列表帧沿用上次缓存。
_ORE_CACHE = []
_ORE_TICK_CACHE = 0


def reset_ore_cache():
    """重置矿量缓存（单测隔离用；线上一个连接进程一份缓存）。"""
    global _ORE_TICK_CACHE
    _ORE_CACHE.clear()
    _ORE_TICK_CACHE = 0


def decode_observation(obj, hs):
    """观察帧手写解码 + scale 解码（返回可直接决策的轻量结构）。"""
    if not isinstance(obj, dict):
        raise ValueError("观察必须是 JSON 对象")
    for name in ("tick", "you", "entities", "economy"):
        if name not in obj:
            raise ValueError("观察缺字段: %s" % name)
    coord_scale = hs["coord_scale"]
    hp_scale = hs["hp_scale"]
    money_scale = hs["money_scale"]

    entities = []
    for i, e in enumerate(obj["entities"]):
        for name in ("id", "owner", "kind", "pos_x", "pos_y", "hp"):
            if name not in e:
                raise ValueError("entities[%d] 缺字段: %s" % (i, name))
        constructing = None
        if e.get("constructing") is not None:
            c = e["constructing"]
            constructing = (
                strict_int(c["progress"], "entities[%d].constructing.progress" % i),
                strict_int(c["total"], "entities[%d].constructing.total" % i),
            )
        entities.append(
            {
                "id": strict_int(e["id"], "entities[%d].id" % i),
                "owner": strict_int(e["owner"], "entities[%d].owner" % i),
                "kind": strict_int(e["kind"], "entities[%d].kind" % i),
                "gx": to_grid(strict_int(e["pos_x"], "entities[%d].pos_x" % i), coord_scale),
                "gy": to_grid(strict_int(e["pos_y"], "entities[%d].pos_y" % i), coord_scale),
                # 引擎 `entity_view` 发的是**原始 HP**（`hp: e.hp`），并未按 HP_SCALE 缩放；
                # 除以 256 会把 1000 血显示成 4，模型会误判「基地车快死了」。
                "hp": strict_int(e["hp"], "entities[%d].hp" % i),
                "constructing": constructing,
                "primary": bool(e.get("primary", False)),
            }
        )

    eco = obj["economy"]
    economy = {
        "funds": to_money(strict_int(eco["funds"], "economy.funds"), money_scale),
        "power_supply": strict_int(eco["power_supply"], "economy.power_supply"),
        "power_demand": strict_int(eco["power_demand"], "economy.power_demand"),
    }

    production = []
    for i, q in enumerate(obj.get("production", []) or []):
        for name in ("item", "category", "progress", "total"):
            if name not in q:
                raise ValueError("production[%d] 缺字段: %s" % (i, name))
        production.append(
            {
                "item": strict_int(q["item"], "production[%d].item" % i),
                "category": q["category"],
                "progress": strict_int(q["progress"], "production[%d].progress" % i),
                "total": strict_int(q["total"], "production[%d].total" % i),
            }
        )

    pending = [
        strict_int(v, "pending_placement[%d]" % i)
        for i, v in enumerate(obj.get("pending_placement", []) or [])
    ]

    ore = []
    for i, cell in enumerate(obj.get("ore", []) or []):
        ore.append(
            {
                "x": strict_int(cell["x"], "ore[%d].x" % i),
                "y": strict_int(cell["y"], "ore[%d].y" % i),
                "amount": strict_int(cell["amount"], "ore[%d].amount" % i),
            }
        )
    has_wire_tick = "ore_tick" in obj
    ore_tick = strict_int(obj["ore_tick"] if has_wire_tick else 0, "obs.ore_tick")
    tick = strict_int(obj["tick"], "obs.tick")
    global _ORE_TICK_CACHE
    # 全量帧：ore_tick == tick（矿采光空列表也算全量清空）；兼容旧宿主非空 ore。
    is_full = bool(ore) or (has_wire_tick and ore_tick == tick)
    if is_full:
        _ORE_CACHE[:] = [dict(c) for c in ore]
        _ORE_TICK_CACHE = ore_tick
        effective_ore = ore
        effective_ore_tick = ore_tick
    else:
        effective_ore = [dict(c) for c in _ORE_CACHE]
        effective_ore_tick = ore_tick if has_wire_tick else _ORE_TICK_CACHE

    allies = [
        strict_int(v, "allies[%d]" % i)
        for i, v in enumerate(obj.get("allies", []) or [])
    ]
    alive_players = [
        strict_int(v, "alive_players[%d]" % i)
        for i, v in enumerate(obj.get("alive_players", []) or [])
    ]
    eliminated = list(obj.get("eliminated", []) or [])

    return {
        "tick": strict_int(obj["tick"], "obs.tick"),
        "you": strict_int(obj["you"], "obs.you"),
        "entities": entities,
        "economy": economy,
        "production": production,
        "pending_placement": pending,
        "ore": effective_ore,
        "ore_tick": effective_ore_tick,
        "end_state": obj.get("end_state"),
        "allies": allies,
        "alive_players": alive_players,
        "eliminated": eliminated,
    }


# ---------------------------------------------------------------------------
# 指令构造（serde 外部标签枚举线格式，逐一对表 crates/protocol::CommandKind）
# ---------------------------------------------------------------------------


def kind_deploy(unit):
    return {"Deploy": {"unit": unit}}


def kind_cancel_deploy(unit):
    return {"CancelDeploy": {"unit": unit}}


def kind_build(item):
    return {"Build": {"item": item}}


def kind_place(item, x, y):
    return {"Place": {"item": item, "at": {"x": x, "y": y}}}


def kind_train(item):
    return {"Train": {"item": item}}


def kind_cancel_production(category):
    """取消该类别生产队列的**最后一条**（建筑单槽 = 取消正在造的那栋）。"""
    return {"CancelProduction": {"category": category}}


def kind_mine(units, target=None):
    """`target=None` = 恢复/继续自动寻矿；(x, y) = 指定矿区。"""
    cell = None if target is None else {"x": target[0], "y": target[1]}
    return {"Mine": {"units": list(units), "target": cell}}


def kind_move(units, x, y):
    return {"Move": {"units": list(units), "to": {"x": x, "y": y}}}


def kind_attack(units, target):
    return {"Attack": {"units": list(units), "target": target}}


def kind_stop(units):
    return {"Stop": {"units": list(units)}}


def kind_repair(building, on):
    return {"Repair": {"building": building, "on": bool(on)}}


def kind_sell(building):
    return {"Sell": {"building": building}}


def kind_set_primary(building):
    return {"SetPrimaryProducer": {"building": building}}


# ---------------------------------------------------------------------------
# 小工具（检测输出 / 密钥）
# ---------------------------------------------------------------------------


def api_key_from_env():
    """密钥只走环境变量（不进 argv，`ps` 看不到）。"""
    return os.environ.get("LLM_API_KEY", "")


def print_one_line(obj):
    """检测结果输出一行 JSON（stdout 只给客户端看这一行）。"""
    print(json.dumps(obj, ensure_ascii=False, separators=(",", ":")))
