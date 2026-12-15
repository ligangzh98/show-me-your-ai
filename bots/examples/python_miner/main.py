#!/usr/bin/env python3
"""python_miner —— 第三方跨语言示例 Bot（**只用 Python 标准库**）。

目的（Task 21）：用一个不依赖任何本仓 Rust 代码的独立进程，验证
**数值语义契约**对第三方可用——线格式 NDJSON、严格整数（禁浮点、|v| ≤ 2^53）、
坐标/血量/资金的 scale 换算**来自握手字段**（不许把 1024/256/1 硬编码进 Bot）。

- 线格式：每行一个 JSON 对象（UTF-8）；`json` 只做语法，**编解码与语义校验全部
  手写**（`strict_int` / `encode_line` / `decode_*`）。
- 握手：`--meta` 带宿主落盘的元数据真源（`*.handshake.json`，含哈希与换算表），
  本 Bot 据此**先发**握手、再收宿主回执并**逐字段核对**（`verify_handshake`，
  与 `crates/protocol` 同口径）——数值语义（scale/tick_hz）不硬编码。
- 指令纪律：`seq` 严格递增；选择集只放己方单位；发数一律协议整数。
- AI（弱水平，够演示）：部署基地车 → 电厂 → 精炼厂 → 战车工厂 → 2 矿车
  → `Mine{target: None}`（恢复/继续自动寻矿）→ 载具攒队后 `Move`/`Attack`
  推向敌方（敌方坐标来自观察）。

用法：
    python3 main.py --addr 127.0.0.1:9000 --slot 1 --meta /tmp/botmatch.handshake.json
    python3 main.py --selftest        # 编解码/握手/scale 解码自检（不连网）
"""

import argparse
import json
import socket
import sys

# ---------------------------------------------------------------------------
# 严格整数通道（协议契约：世界量一律整数，禁浮点，|v| <= 2^53）
# ---------------------------------------------------------------------------

MAX_SAFE = 1 << 53


def strict_int(value, name):
    """世界量整数校验：拒 bool/float/str，拒 |v| > 2^53（跨语言双精度安全）。"""
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError("%s 必须是整数（浮点禁止）: %r" % (name, value))
    if abs(value) > MAX_SAFE:
        raise ValueError("%s 超出 ±2^53: %r" % (name, value))
    return value


def _validate_ints(node, path):
    """递归校验待发消息里的每个数值都是严格整数（发出的协议数值必须整数）。"""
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
        pass  # 字符串只出现在握手元数据/枚举名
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
    """json 解析钩子：浮点字面量（1.5 / 1.0）与 NaN/Infinity 一律拒。"""
    raise ValueError("严格整数通道拒绝非整数 JSON number: %s" % token)


def decode_line(line):
    """手写 NDJSON 解码：json 只借语法，浮点在词法层就拒绝。"""
    return json.loads(line, parse_float=_reject_number, parse_constant=_reject_number)


# ---------------------------------------------------------------------------
# 数值语义契约：scale 换算（坐标/血量/资金）——**全部取自握手字段**
# ---------------------------------------------------------------------------


def to_grid(raw, coord_scale):
    """定点坐标 → 逻辑格：÷ coord_scale（向下取整 = 引擎 div_euclid 口径）。"""
    return raw // coord_scale


def to_hp(raw, hp_scale):
    """血量定点 → 语义血量（÷ hp_scale；Bot 侧允许浮点显示，发数仍整数）。"""
    return raw / hp_scale


def to_money(raw, money_scale):
    """资金定点 → 语义资金（÷ money_scale）。"""
    return raw // money_scale


# ---------------------------------------------------------------------------
# 消息编解码（手写，字段与 crates/protocol 逐一对表）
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


def verify_handshake(local, remote):
    """逐字段核对本地权威握手与宿主回执（比对序 = 字段契约序，同 crates/protocol）。"""
    for name in (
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
    ):
        if local[name] != remote[name]:
            raise RuntimeError("握手拒连：%s 不符（本地 %r ≠ 宿主 %r）" % (name, local[name], remote[name]))


def load_meta(path, slot):
    """宿主落盘的元数据真源 → 本地权威握手（slot/role 由本 Bot 补齐）。"""
    with open(path, "r", encoding="utf-8") as fh:
        meta = decode_handshake(
            dict(decode_line(fh.read()), slot=slot, role="Player")
        )
    return meta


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
    tick = strict_int(obj["tick"], "obs.tick")
    you = strict_int(obj["you"], "obs.you")
    coord_scale = hs["coord_scale"]
    hp_scale = hs["hp_scale"]
    money_scale = hs["money_scale"]
    entities = []
    for i, e in enumerate(obj["entities"]):
        for name in ("id", "owner", "kind", "pos_x", "pos_y", "hp"):
            if name not in e:
                raise ValueError("entities[%d] 缺字段: %s" % (i, name))
        entities.append(
            {
                "id": strict_int(e["id"], "entities[%d].id" % i),
                "owner": strict_int(e["owner"], "entities[%d].owner" % i),
                "kind": strict_int(e["kind"], "entities[%d].kind" % i),
                # 手写 scale 解码：定点 → 逻辑格（数值语义契约的核心演示）。
                "gx": to_grid(strict_int(e["pos_x"], "entities[%d].pos_x" % i), coord_scale),
                "gy": to_grid(strict_int(e["pos_y"], "entities[%d].pos_y" % i), coord_scale),
                "hp": to_hp(strict_int(e["hp"], "entities[%d].hp" % i), hp_scale),
            }
        )
    eco = obj["economy"]
    economy = {
        "funds": to_money(strict_int(eco["funds"], "economy.funds"), money_scale),
        "power_supply": strict_int(eco["power_supply"], "economy.power_supply"),
        "power_demand": strict_int(eco["power_demand"], "economy.power_demand"),
    }
    # 己方生产队列 / 完成未放置建筑：Build 确认与 Place 时机的权威来源。
    # （曾经漏解码这两个字段 → 永远确认不了 Build、也永远看不到 pending，
    #   建房链会卡死并留下一个不可摧毁的「已完成未放置」条目。）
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
    return {
        "tick": tick,
        "you": you,
        "entities": entities,
        "economy": economy,
        "production": production,
        "pending_placement": pending,
        "ore": effective_ore,
        "ore_tick": effective_ore_tick,
    }


# 指令 kind 构造（serde 外部标签枚举线格式，逐一对表 crates/protocol::CommandKind）。
def kind_deploy(unit):
    return {"Deploy": {"unit": unit}}


def kind_build(item):
    return {"Build": {"item": item}}


def kind_place(item, x, y):
    return {"Place": {"item": item, "at": {"x": x, "y": y}}}


def kind_train(item):
    return {"Train": {"item": item}}


def kind_mine(units, target=None):
    # target: None = 恢复/继续自动寻矿（缺键与显式 null 同义）；
    # (x, y) = 指定矿区。
    if target is not None:
        target = {"x": target[0], "y": target[1]}
    return {"Mine": {"units": list(units), "target": target}}


def kind_move(units, x, y):
    return {"Move": {"units": list(units), "to": {"x": x, "y": y}}}


def kind_attack(units, target):
    return {"Attack": {"units": list(units), "target": target}}


# ---------------------------------------------------------------------------
# 弱 AI（决议 2：Build 精炼 / Train 矿车 / Mine / 简单 Move·Attack）
# ---------------------------------------------------------------------------

# 条目 id（data/factions/first.toml 第一阵营数据表；示例按表硬编码）。
MCV, CONYARD, POWER_PLANT, REFINERY, MINER, WAR_FACTORY, VEHICLE = 1, 2, 3, 4, 5, 7, 9

# 建造链（最小可用：电厂保生产速度、精炼厂 = 矿车卸货点、车厂出矿车）。
BUILD_ORDER = ((POWER_PLANT, 600), (REFINERY, 2000), (WAR_FACTORY, 2000))
MINER_COST = 1400
VEHICLE_COST = 700
MINER_TARGET = 2
VEHICLE_TARGET = 4
PROBE_EVERY = 20
PLACE_EVERY = 10
PLACE_MAX = 40
EST_MARGIN = 5
TRAIN_EVERY = 20
PUSH_EVERY = 40
MINE_EVERY = 20


class MinerBot:
    """状态机弱 AI：只看解码后的观察、只产指令 kind（seq 由发送侧统一编号）。"""

    def __init__(self, player):
        self.player = player
        self.stage = 0
        self.sent_at = None
        self.funds_then = 0
        self.confirmed = False
        self.ready_est = 0
        self.place_attempts = 0
        self.next_action = 0
        self.cell_cursor = 0
        self.next_train = 0
        self.next_push = 0
        self.next_mine = 0
        self.last_enemy = None

    # -- 工具 ---------------------------------------------------------------
    def _own(self, obs, kind=None):
        out = [e for e in obs["entities"] if e["owner"] == self.player]
        if kind is not None:
            out = [e for e in out if e["kind"] == kind]
        return out

    def _count(self, obs, kind):
        return len(self._own(obs, kind))

    def _anchor(self, obs):
        cy = self._own(obs, CONYARD) or self._own(obs, MCV)
        return (cy[0]["gx"], cy[0]["gy"]) if cy else (0, 0)

    def _next_cell(self, obs):
        """锚点周围 [-6..=6] 步长 3 的 24 格确定性候选（间距 ≥ 最大 footprint）。"""
        ax, ay = self._anchor(obs)
        cells = [
            (ax + dx * 3, ay + dy * 3)
            for dy in range(-2, 3)
            for dx in range(-2, 3)
            if (dx, dy) != (0, 0)
        ]
        cells.sort(key=lambda c: (abs(c[0] - ax) + abs(c[1] - ay), c[1], c[0]))
        cell = cells[self.cell_cursor % len(cells)]
        self.cell_cursor += 1
        return cell

    # -- 每 tick 决策 --------------------------------------------------------
    def on_observation(self, obs):
        out = []
        tick = obs["tick"]
        funds = obs["economy"]["funds"]

        # ① 部署基地车（有 MCV 且无建造厂）。
        if self._count(obs, CONYARD) == 0 and tick >= self.next_action and self._own(obs, MCV):
            out.append(kind_deploy(self._own(obs, MCV)[0]["id"]))
            self.next_action = tick + PROBE_EVERY

        # ② 建造链：Build 确认（资金按价扣除）→ 到点试 Place（实体出现收敛）。
        if self.stage < len(BUILD_ORDER):
            item, cost = BUILD_ORDER[self.stage]
            if self._count(obs, item) > 0:
                self.stage += 1
                self.sent_at = None
                self.confirmed = False
                self.place_attempts = 0
                self.next_action = 0
            elif self.sent_at is None:
                if tick >= self.next_action and self._count(obs, CONYARD) > 0 and funds >= cost:
                    out.append(kind_build(item))
                    self.sent_at = tick
                    self.funds_then = funds
                    self.next_action = tick + PROBE_EVERY
            elif not self.confirmed:
                # 渐进扣款后：以「自己的生产队列/待放置」确认，而不是看扣款
                seen = any(q.get("item") == item for q in obs.get("production", [])) or (
                    item in obs.get("pending_placement", [])
                )
                if seen:
                    self.confirmed = True
                    if item in obs.get("pending_placement", []):
                        self.ready_est = 0  # 已完成待放置：立即放（不等 1× 估算）
                    else:
                        powered = obs["economy"]["power_supply"] >= obs["economy"]["power_demand"]
                        speed = cost if powered else cost * 4
                        self.ready_est = self.sent_at + speed + EST_MARGIN
                elif tick >= self.next_action:
                    self.sent_at = None  # 视为被拒（前置未就绪/资金不足），重探
                    self.next_action = tick + PROBE_EVERY
            else:
                if item in obs.get("pending_placement", []):
                    self.ready_est = 0
                if self.place_attempts >= PLACE_MAX:
                    self.sent_at = None
                    self.confirmed = False
                    self.place_attempts = 0
                    self.next_action = tick + PROBE_EVERY
                elif tick >= self.ready_est and tick >= self.next_action:
                    x, y = self._next_cell(obs)
                    out.append(kind_place(item, x, y))
                    self.place_attempts += 1
                    self.next_action = tick + PLACE_EVERY

        # ③ Train 矿车（车厂产载具类）→ 载具攒队。
        # 队列非空时不再下单：一次只造一个，避免把资金排空 / 排出一长串。
        vehicle_busy = any(
            str(q.get("category", "")).lower() == "vehicle"
            for q in obs.get("production", [])
        )
        if tick >= self.next_train and not vehicle_busy:
            if (
                self._count(obs, WAR_FACTORY) > 0
                and self._count(obs, MINER) < MINER_TARGET
                and funds >= MINER_COST + 200
            ):
                out.append(kind_train(MINER))
                self.next_train = tick + TRAIN_EVERY
            elif (
                self._count(obs, WAR_FACTORY) > 0
                and self._count(obs, VEHICLE) < VEHICLE_TARGET
                and funds >= VEHICLE_COST + 800
            ):
                out.append(kind_train(VEHICLE))
                self.next_train = tick + TRAIN_EVERY

        # ④ Mine{target: None}：恢复/继续自动寻矿（已自动时幂等，不打断）。
        miners = [e["id"] for e in self._own(obs, MINER)]
        if miners and tick >= self.next_mine:
            out.append(kind_mine(miners))
            self.next_mine = tick + MINE_EVERY

        # ⑤ 简单推进：载具攒队后 Move/Attack 推向敌方（坐标来自观察）。
        army = [e["id"] for e in self._own(obs, VEHICLE)]
        if army and tick >= self.next_push:
            self.next_push = tick + PUSH_EVERY
            enemies = [e for e in obs["entities"] if e["owner"] != self.player]
            if enemies:
                tgt = min(enemies, key=lambda e: abs(e["gx"]) + abs(e["gy"]))
                self.last_enemy = (tgt["gx"], tgt["gy"])
                out.append(kind_attack(army, tgt["id"]))
            elif self.last_enemy is not None:
                out.append(kind_move(army, self.last_enemy[0], self.last_enemy[1]))

        return out


# ---------------------------------------------------------------------------
# 连接与主循环
# ---------------------------------------------------------------------------


def configure_socket(sock):
    """握手完成后：取消连接超时（免得等另一席 >30s 时读超时退出），并开 TCP_NODELAY。"""
    sock.settimeout(None)
    try:
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    except OSError:
        pass  # socketpair 等非 TCP 测试桩不支持


def send_commands(sock, cmds):
    """同一帧多条指令合并成一次 sendall；返回发送条数。"""
    cmds = list(cmds)
    if not cmds:
        return 0
    sock.sendall(b"".join((encode_line(cmd) + "\n").encode("utf-8") for cmd in cmds))
    return len(cmds)


def handshake(sock, slot, meta):
    """握手：按元数据真源**先发**本地握手 → 收宿主回执 → 逐字段核对
    （`verify_handshake`，同 crates/protocol 口径；数值语义随回执再核一遍）。"""
    hs = dict(meta)
    hs["slot"] = slot
    hs["role"] = "Player"
    sock.sendall((encode_line(hs) + "\n").encode("utf-8"))
    f = sock.makefile("r", encoding="utf-8")
    line = f.readline()
    if not line:
        raise RuntimeError("宿主未回握手即关闭")
    remote = decode_handshake(decode_line(line))
    verify_handshake(hs, remote)
    configure_socket(sock)
    print(
        "[python_miner] 握手通过: coord_scale=%d hp_scale=%d money_scale=%d tick_hz=%d"
        % (hs["coord_scale"], hs["hp_scale"], hs["money_scale"], hs["tick_hz"]),
        flush=True,
    )
    return hs, f


def run(args):
    slot = args.slot
    if not args.meta:
        raise RuntimeError("需要 --meta <host>.handshake.json（宿主启动时落盘并打印路径）")
    meta = load_meta(args.meta, slot)
    sock = socket.create_connection(_addr(args.addr), timeout=30)
    hs, f = handshake(sock, slot, meta)
    bot = MinerBot(slot)
    seq = 0
    for line in f:
        obs = decode_observation(decode_line(line), hs)
        cmds = []
        for kind in bot.on_observation(obs):
            seq += 1  # seq 严格递增（指令纪律）
            cmds.append(
                {"player": slot, "seq": seq, "tick": obs["tick"], "kind": kind}
            )
        send_commands(sock, cmds)
    print("[python_miner] 对端关闭，正常收尾", flush=True)
    return 0


def _addr(s):
    host, _, port = s.rpartition(":")
    return (host or "127.0.0.1", int(port))


# ---------------------------------------------------------------------------
# --selftest：编解码 / 握手 / scale 解码自检（不连网；assert 即测试）
# ---------------------------------------------------------------------------


def _st_timeout_cleared_after_handshake():
    import contextlib
    import io
    import threading

    meta = decode_handshake(
        {
            "engine_version": "0.2.0",
            "ruleset_hash": "abc",
            "map_hash": "def",
            "coord_scale": 512,
            "hp_scale": 256,
            "money_scale": 1,
            "tick_hz": 20,
            "teams": [0, 1],
            "slot": 1,
            "role": "Player",
        }
    )
    a, b = socket.socketpair()
    a.settimeout(30)

    def peer():
        f = b.makefile("r", encoding="utf-8")
        line = f.readline()
        assert line
        b.sendall((encode_line(dict(meta)) + "\n").encode("utf-8"))

    th = threading.Thread(target=peer)
    th.start()
    try:
        with contextlib.redirect_stdout(io.StringIO()):
            hs, f = handshake(a, 1, meta)
        th.join(1.0)
        assert hs["slot"] == 1
        assert a.gettimeout() is None, a.gettimeout()
        f.close()
    finally:
        a.close()
        b.close()


def _st_nodelay_set():
    srv = socket.create_server(("127.0.0.1", 0))
    host, port = srv.getsockname()
    client = socket.create_connection((host, port), timeout=5)
    conn, _addr = srv.accept()
    try:
        configure_socket(client)
        assert client.gettimeout() is None
        # Linux 回 1；Darwin 的 TCP_NODELAY getsockopt 回 4，均为已开启（非 0）。
        assert client.getsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY) != 0
    finally:
        conn.close()
        client.close()
        srv.close()


def _st_send_commands_single_sendall():
    class _MockSock:
        def __init__(self):
            self.calls = []

        def sendall(self, payload):
            self.calls.append(payload)

    sock = _MockSock()
    cmds = [
        {"player": 1, "seq": i, "tick": 2, "kind": {"Deploy": {"unit": i}}}
        for i in (1, 2, 3)
    ]
    n = send_commands(sock, cmds)
    assert n == 3, n
    assert len(sock.calls) == 1, len(sock.calls)
    lines = sock.calls[0].split(b"\n")
    assert lines[-1] == b"" and len(lines) - 1 == 3, lines
    assert [decode_line(x)["seq"] for x in lines[:-1]] == [1, 2, 3]


def selftest():
    # ① 指令线格式 = serde 外部标签枚举（逐字节对表 crates/protocol）。
    assert encode_line({"player": 1, "seq": 2, "tick": 3, "kind": {"Deploy": {"unit": 0}}}) == (
        '{"player":1,"seq":2,"tick":3,"kind":{"Deploy":{"unit":0}}}'
    )
    assert encode_line({"player": 1, "seq": 2, "tick": 3, "kind": {"Build": {"item": 4}}}) == (
        '{"player":1,"seq":2,"tick":3,"kind":{"Build":{"item":4}}}'
    )
    assert encode_line(
        {"player": 1, "seq": 2, "tick": 3, "kind": {"Place": {"item": 4, "at": {"x": -3, "y": 7}}}}
    ) == '{"player":1,"seq":2,"tick":3,"kind":{"Place":{"item":4,"at":{"x":-3,"y":7}}}}'
    assert encode_line({"player": 1, "seq": 2, "tick": 3, "kind": {"Train": {"item": 5}}}) == (
        '{"player":1,"seq":2,"tick":3,"kind":{"Train":{"item":5}}}'
    )
    assert encode_line(
        {"player": 1, "seq": 2, "tick": 3, "kind": {"Mine": {"units": [5, 6], "target": None}}}
    ) == '{"player":1,"seq":2,"tick":3,"kind":{"Mine":{"units":[5,6],"target":null}}}'
    assert encode_line(
        {
            "player": 1,
            "seq": 2,
            "tick": 3,
            "kind": {"Mine": {"units": [5], "target": {"x": 4, "y": -5}}},  # 指定矿区
        }
    ) == '{"player":1,"seq":2,"tick":3,"kind":{"Mine":{"units":[5],"target":{"x":4,"y":-5}}}}'
    assert encode_line(
        {"player": 1, "seq": 2, "tick": 3, "kind": {"Move": {"units": [7], "to": {"x": 4, "y": -5}}}}
    ) == '{"player":1,"seq":2,"tick":3,"kind":{"Move":{"units":[7],"to":{"x":4,"y":-5}}}}'
    assert encode_line(
        {"player": 1, "seq": 2, "tick": 3, "kind": {"Attack": {"units": [7, 8], "target": 9}}}
    ) == '{"player":1,"seq":2,"tick":3,"kind":{"Attack":{"units":[7,8],"target":9}}}'

    # ② 严格整数通道：发出面拒绝浮点/超界/布尔。
    for bad in (1.5, 1.0, float("nan"), True, MAX_SAFE + 1):
        try:
            encode_line({"player": 1, "seq": bad, "tick": 3, "kind": "Resign"})
        except ValueError:
            pass
        else:
            raise AssertionError("必须拒绝: %r" % (bad,))

    # ③ 解码面：浮点字面量（含 1.0）与 NaN 在词法层拒绝。
    for bad in (
        '{"tick":1.5,"you":0,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0}}',
        '{"tick":1.0,"you":0,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0}}',
        '{"tick":NaN,"you":0,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0}}',
    ):
        try:
            decode_line(bad)
        except ValueError:
            pass
        else:
            raise AssertionError("必须拒绝: %s" % bad)

    # ④ 握手解码 + scale 来自握手字段（非硬编码）+ 逐字段核对（同 protocol 口径）。
    hs = decode_handshake(
        decode_line(
            '{"engine_version":"0.2.0","ruleset_hash":"abc","map_hash":"def",'
            '"coord_scale":512,"hp_scale":256,"money_scale":1,"tick_hz":20,"teams":[0,1],"slot":1,"role":"Player"}'
        )
    )
    assert hs["coord_scale"] == 512
    verify_handshake(hs, dict(hs))
    try:
        verify_handshake(hs, dict(hs, coord_scale=1024))
    except RuntimeError:
        pass
    else:
        raise AssertionError("元数据不符必须拒连")
    try:
        decode_handshake({"coord_scale": 512})
    except ValueError:
        pass
    else:
        raise AssertionError("缺字段的握手必须拒绝")

    # ⑤ 观察解码 + 手写 scale 换算（coord_scale=512 来自上一步握手）。
    obs = decode_observation(
        decode_line(
            '{"tick":7,"you":1,"entities":[],"economy":'
            '{"funds":123,"power_supply":100,"power_demand":60},'
            '"production":[{"item":3,"category":"building","progress":500,"total":600000}],'
            '"pending_placement":[4]}'
        ),
        hs,
    )
    assert obs["production"][0]["item"] == 3
    assert obs["production"][0]["progress"] == 500
    assert obs["pending_placement"] == [4], "必须保留 pending_placement（Place 时机）"
    obs = decode_observation(
        decode_line(
            '{"tick":7,"you":1,"entities":[{"id":9,"owner":1,"kind":5,"pos_x":1024,"pos_y":-512,"hp":1000}],'
            '"economy":{"funds":10000,"power_supply":100,"power_demand":50}}'
        ),
        hs,
    )
    e = obs["entities"][0]
    assert (e["gx"], e["gy"]) == (2, -1), "pos_x=1024 → 1024//512=2；pos_y=-512 → -1（div_euclid）"
    assert e["hp"] == 1000 / 256
    assert obs["economy"]["funds"] == 10000
    assert obs["tick"] == 7 and obs["you"] == 1

    # ⑥ 缺字段/坏类型的观察必须拒绝。
    try:
        decode_observation({"tick": 1, "you": 0, "entities": [{}], "economy": {}}, hs)
    except ValueError:
        pass
    else:
        raise AssertionError("坏观察必须拒绝")

    # ⑦ Mine 语义：None = 自动寻矿（null），(x,y) = 指定矿区。
    assert kind_mine([5])["Mine"]["target"] is None
    assert kind_mine([5], (4, -5))["Mine"]["target"] == {"x": 4, "y": -5}

    # ⑧ 弱 AI 决策面：构造观察 → 指令含 Mine/Train/Move/Attack 之一且只带己方单位。
    bot = MinerBot(1)
    fake = decode_observation(
        decode_line(
            '{"tick":1,"you":1,"entities":[{"id":5,"owner":1,"kind":5,"pos_x":0,"pos_y":0,"hp":600},'
            '{"id":9,"owner":1,"kind":9,"pos_x":512,"pos_y":0,"hp":300},'
            '{"id":77,"owner":0,"kind":1,"pos_x":5120,"pos_y":0,"hp":1000}],'
            '"economy":{"funds":5000,"power_supply":100,"power_demand":0}}'
        ),
        hs,
    )
    kinds = bot.on_observation(fake)
    assert kinds, "弱 AI 必须有指令产出"
    for kind in kinds:
        for key in ("Mine", "Move", "Attack"):
            if key in kind:
                units = kind[key]["units"]
                assert units and all(u in (5, 9) for u in units), "选择集只放己方单位"

    # ⑨ PF5：ore 每 20 tick 全量一次；空帧沿用缓存；ore_tick 严格整数。
    reset_ore_cache()
    full = decode_observation(
        decode_line(
            '{"tick":20,"you":1,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0},'
            '"ore":[{"x":12,"y":44,"amount":5000}],"ore_tick":20}'
        ),
        hs,
    )
    assert full["ore"] == [{"x": 12, "y": 44, "amount": 5000}], full
    assert full["ore_tick"] == 20, full
    empty = decode_observation(
        decode_line(
            '{"tick":21,"you":1,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0},'
            '"ore":[],"ore_tick":20}'
        ),
        hs,
    )
    assert empty["ore"] == [{"x": 12, "y": 44, "amount": 5000}], "空帧沿用缓存"
    assert empty["ore_tick"] == 20, "ore_tick 保持最近全量 tick"
    next_full = decode_observation(
        decode_line(
            '{"tick":40,"you":1,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0},'
            '"ore":[{"x":3,"y":4,"amount":9}],"ore_tick":40}'
        ),
        hs,
    )
    assert next_full["ore"] == [{"x": 3, "y": 4, "amount": 9}], next_full
    empty2 = decode_observation(
        decode_line(
            '{"tick":41,"you":1,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0},'
            '"ore":[],"ore_tick":40}'
        ),
        hs,
    )
    assert empty2["ore"] == [{"x": 3, "y": 4, "amount": 9}], "沿用最新缓存"
    drained = decode_observation(
        decode_line(
            '{"tick":60,"you":1,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0},'
            '"ore":[],"ore_tick":60}'
        ),
        hs,
    )
    assert drained["ore"] == [], "全量空帧必须清空旧矿缓存"
    try:
        decode_observation(
            decode_line(
                '{"tick":42,"you":1,"entities":[],"economy":{"funds":0,"power_supply":0,"power_demand":0},'
                '"ore":[],"ore_tick":40.0}'
            ),
            hs,
        )
    except ValueError:
        pass
    else:
        raise AssertionError("ore_tick 浮点必须拒绝")
    reset_ore_cache()

    for _fn in (
        _st_timeout_cleared_after_handshake,
        _st_nodelay_set,
        _st_send_commands_single_sendall,
    ):
        _fn()
    print("selftest OK")
    return 0


def main():
    ap = argparse.ArgumentParser(description="python_miner：第三方跨语言示例 Bot（标准库）")
    ap.add_argument("--addr", default="127.0.0.1:9000", help="宿主地址 host:port")
    ap.add_argument("--slot", type=int, default=1, help="席位号（本 Bot 声明，与官方错开）")
    ap.add_argument("--meta", default="", help="宿主落盘的握手元数据真源 *.handshake.json")
    ap.add_argument("--selftest", action="store_true", help="编解码/握手/scale 解码自检（不连网）")
    args = ap.parse_args()
    if args.selftest:
        return selftest()
    return run(args)


if __name__ == "__main__":
    sys.exit(main())
