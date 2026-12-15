#!/usr/bin/env python3
"""llm_commander —— 用本地 OpenAI 兼容模型**全权**代打玩家席位的 Bot。

设计文档：`docs/superpowers/specs/2026-12-14-local-llm-commander-design.md`

- 只用标准库：`socket` / `json` / `urllib.request` / `threading` / `tomllib`。
- 走公开 NDJSON 协议（与官方 AI、`python_miner` 同一条），无引擎后门。
- 所有游戏指令都由模型发出；本进程只做「观察 → prompt → 校验 → 指令」与失败回喂。

用法：
    python3 main.py --addr 127.0.0.1:9000 --slot 1 --meta out/x.handshake.json \
        --map data/maps/field_96.toml --cadence 3 --log out/llm/x.log \
        --base-url http://127.0.0.1:11434/v1 --model qwen2.5:14b
    python3 main.py --check --base-url http://127.0.0.1:11434/v1 --model qwen2.5:14b
    python3 main.py --selftest
"""

import argparse
import sys

import commander
import protocol


def sample_handshake():
    return {
        "engine_version": "0.23.0",
        "ruleset_hash": "deadbeef",
        "map_hash": "cafebabe",
        "coord_scale": 1024,
        "hp_scale": 256,
        "money_scale": 1,
        "tick_hz": 20,
        "teams": [0, 1],
        "slot": 1,
        "role": "Player",
    }


def _st_raw_obs(tick):
    return {
        "tick": tick,
        "you": 1,
        "entities": [],
        "economy": {"funds": 0, "power_supply": 0, "power_demand": 0},
    }


def _st_obs(tick=100, entities=None, funds=10000, production=None, pending=None, **extra):
    obs = {
        "tick": tick,
        "you": 1,
        "entities": list(entities or []),
        "economy": {"funds": funds, "power_supply": 0, "power_demand": 0},
        "production": list(production or []),
        "pending_placement": list(pending or []),
        "ore": [],
    }
    obs.update(extra)
    return obs


# ---------------------------------------------------------------------------
# P5 A8–A16 回归自测（每个 Task 一个或多个独立 `_st_xxx`）
# ---------------------------------------------------------------------------


def _st_read_line_split_across_recv():
    import socket
    import threading
    import time

    a, b = socket.socketpair()

    def peer():
        for part in (b'{"ti', b'ck":1}', b"\n"):
            b.sendall(part)
            time.sleep(0.005)

    th = threading.Thread(target=peer)
    th.start()
    try:
        buf = bytearray()
        line = protocol.read_line(a, buf)
        th.join(1.0)
        assert line == b'{"tick":1}', line
        assert bytes(buf) == b"", buf
    finally:
        a.close()
        b.close()


def _st_read_line_too_long():
    import socket
    import threading

    a, b = socket.socketpair()

    def sender():
        try:
            b.sendall(b"x" * (70 * 1024))
        except OSError:
            pass

    th = threading.Thread(target=sender, daemon=True)
    th.start()
    try:
        try:
            protocol.read_line(a, bytearray())
        except ValueError:
            pass
        else:
            raise AssertionError("超过 limit 的行必须抛 ValueError")
    finally:
        a.close()
        b.close()
        th.join(1.0)


def _st_handshake_keeps_leftover():
    import socket
    import threading
    import time

    a, b = socket.socketpair()
    hs = sample_handshake()
    payload = (
        protocol.encode_line(hs).encode("utf-8")
        + b"\n"
        + protocol.encode_line(_st_raw_obs(1)).encode("utf-8")
        + b"\n"
        + protocol.encode_line(_st_raw_obs(2)).encode("utf-8")
        + b"\n"
    )
    th = threading.Thread(target=lambda: b.sendall(payload))
    th.start()
    try:
        reply, left = protocol.handshake_read(a)
        th.join(1.0)
        assert protocol.decode_line(reply) == hs, reply
        got = []
        ev = threading.Event()

        def on_obs(obs):
            got.append(obs["tick"])
            ev.set()
            return [], []

        link = commander.Link(a, hs, 1, on_obs=on_obs, initial_buf=left)
        link.start()
        deadline = time.time() + 2.0
        while len(got) < 2 and time.time() < deadline:
            time.sleep(0.005)
        link.closed = True
        link.thread.join(1.0)
        assert got == [1, 2], got
    finally:
        a.close()
        b.close()


def _st_on_obs_exception_does_not_kill_reader():
    import socket
    import threading
    import time

    a, b = socket.socketpair()
    hs = sample_handshake()
    logs = []
    attempts = []
    cond = threading.Condition()

    def on_obs(obs):
        with cond:
            attempts.append(obs["tick"])
            cond.notify_all()
            if obs["tick"] == 3:
                raise KeyError("boom")
        return [], []

    link = commander.Link(a, hs, 1, on_obs=on_obs, log_fn=logs.append)
    link.start()
    try:
        for t in (1, 2, 3, 4, 5):
            b.sendall(
                (protocol.encode_line(_st_raw_obs(t)) + "\n").encode("utf-8")
            )
            deadline = time.time() + 2.0
            with cond:
                while t not in attempts and time.time() < deadline:
                    cond.wait(0.02)
            assert t in attempts, attempts
        link.closed = True
        link.thread.join(1.0)
        assert attempts == [1, 2, 3, 4, 5], attempts
        tbs = [ln for ln in logs if "Traceback" in ln]
        assert len(tbs) == 1 and "KeyError" in tbs[0], logs
    finally:
        a.close()
        b.close()


def _st_decode_failures_close_link():
    import socket
    import time

    a, b = socket.socketpair()
    hs = sample_handshake()
    logs = []
    link = commander.Link(a, hs, 1, on_obs=None, log_fn=logs.append)
    link.start()
    try:
        for i in range(200):
            b.sendall(b"{not json\n")
            deadline = time.time() + 2.0
            while link.decode_failures < i + 1 and time.time() < deadline:
                time.sleep(0.002)
            assert link.decode_failures == i + 1, (i, link.decode_failures)
        deadline = time.time() + 2.0
        while not link.closed and time.time() < deadline:
            time.sleep(0.005)
        assert link.closed is True
    finally:
        a.close()
        b.close()


def _st_closed_set_on_eof():
    import socket
    import time

    a, b = socket.socketpair()
    hs = sample_handshake()
    link = commander.Link(a, hs, 1, on_obs=None, log_fn=lambda s: None)
    link.start()
    try:
        b.close()
        deadline = time.time() + 2.0
        while not link.closed and time.time() < deadline:
            time.sleep(0.005)
        assert link.closed is True
    finally:
        a.close()


def _st_send_is_blocking():
    import socket

    a, b = socket.socketpair()
    a.settimeout(30)
    try:
        link = commander.Link(a, sample_handshake(), 1, on_obs=None, log_fn=lambda s: None)
        assert link.sock.gettimeout() is None, a.gettimeout()
    finally:
        a.close()
        b.close()


def _st_send_commands_single_sendall():
    class _MockSock:
        def __init__(self):
            self.calls = []

        def sendall(self, payload):
            self.calls.append(payload)

    sock = _MockSock()
    cmds = [
        {"player": 1, "seq": i, "tick": 2, "kind": {"Stop": {"units": [i]}}}
        for i in (1, 2, 3)
    ]
    n = protocol.send_commands(sock, cmds)
    assert n == 3, n
    assert len(sock.calls) == 1, len(sock.calls)
    lines = sock.calls[0].split(b"\n")
    assert lines[-1] == b"" and len(lines) - 1 == 3, lines
    assert [protocol.decode_line(x)["seq"] for x in lines[:-1]] == [1, 2, 3]


def _st_dispatch_waits_for_pending():
    rules = commander.load_rules("data/maps/field_96.toml")
    obs = _st_obs(tick=100, funds=0, pending=[3])
    plan = commander.PlanQueue()
    plan.add(["barracks"])
    kind, _note = plan.dispatch(obs, rules)
    assert kind is None, (kind, _note)
    assert plan.snapshot() == ["barracks"], plan.snapshot()


def _st_dispatch_when_clear():
    rules = commander.load_rules("data/maps/field_96.toml")
    obs = _st_obs(tick=100, funds=0, pending=[])
    plan = commander.PlanQueue()
    plan.add(["barracks"])
    kind, note = plan.dispatch(obs, rules)
    assert kind == {"Build": {"item": 6}} and note, (kind, note)


def _st_train_capped_with_feedback():
    rules = commander.load_rules("data/maps/field_96.toml")
    queued = [
        {"item": 8, "category": "infantry", "progress": 0, "total": 200000}
        for _ in range(4)
    ]
    obs = _st_obs(tick=100, production=queued)
    cmds = [{"op": "train", "item": "infantry"} for _ in range(3)]
    kinds, errs = commander.validate_commands(cmds, obs, rules, (96, 96))
    assert kinds == [{"Train": {"item": 8}}], (kinds, errs)
    joined = "；".join(errs)
    assert "最多 5" in joined and "兵营" in joined, errs


def _st_hybrid_economy_respects_pending():
    import hybrid

    rules = commander.load_rules("data/maps/field_96.toml")
    lay = {
        "w": 20,
        "h": 20,
        "walk": [[1] * 20 for _ in range(20)],
        "build": [[1] * 20 for _ in range(20)],
    }
    ex = hybrid.Executor(rules, lay, commander.PlanQueue())
    ex.apply_intent(hybrid.Intent(build_order=["barracks"]))
    conyard = {
        "id": 1,
        "owner": 1,
        "kind": 2,
        "gx": 5,
        "gy": 5,
        "hp": 1500,
        "constructing": None,
        "primary": True,
    }
    obs = _st_obs(tick=100, entities=[conyard], funds=1000, production=[], pending=[3])
    kinds, _notes = ex.tick(obs)
    assert not any("Build" in k for k in kinds), kinds
    obs2 = dict(obs, tick=101, pending_placement=[])
    kinds2, _notes2 = ex.tick(obs2)
    assert {"Build": {"item": 6}} in kinds2, kinds2


def _st_extract_after_thinking_braces():
    text = '思考 {a:1} 例子\n```json\n{"commands":[]}\n```'
    obj = commander._extract_json_obj(text)
    assert obj == {"commands": []}, obj


def _st_extract_last_valid():
    text = '先 {"commands":[1]} 中间 {"commands":[2]} 结束'
    obj = commander._extract_json_obj(text)
    assert obj == {"commands": [2]}, obj


def _st_extract_none():
    text = "只有非法花括号 {a:1} 和 {b: 2，没有合法 JSON"
    obj = commander._extract_json_obj(text)
    assert obj is None, obj


def _st_extract_hybrid_keys():
    text = '{"foo":1} 然后 {"build_order":["barracks"]}'
    obj = commander._extract_json_obj(text, want_keys=("build_order",))
    assert obj == {"build_order": ["barracks"]}, obj


def _st_extract_bounded():
    import time

    text = "{" * 10000
    started = time.time()
    obj = commander._extract_json_obj(text)
    elapsed = time.time() - started
    assert obj is None and elapsed < 1.0, (obj, elapsed)


def _st_item_table_shows_real_build_time():
    import hybrid

    rules = commander.load_rules("data/maps/field_96.toml")
    sysmsg = commander.render_system(rules)
    power_lines = [
        line for line in sysmsg.splitlines() if "power_plant" in line and "cost=" in line
    ]
    assert power_lines and "150 tick" in power_lines[0] and "7.5 秒" in power_lines[0], power_lines
    conyard_lines = [
        line for line in sysmsg.splitlines() if line.strip().startswith("- conyard")
    ]
    assert conyard_lines and "100 tick" in conyard_lines[0], conyard_lines
    sys2 = hybrid.render_system_hybrid(rules)
    assert "150 tick" in sys2 and "7.5 秒" in sys2
    # A12/R1：速率从规则表读取（缺省回退常量）。
    assert rules["production_rate_permille"] == 4000, rules.get("production_rate_permille")
    assert commander.build_ticks(rules["power_plant"], 1000) == 600
    assert commander.build_ticks(rules["power_plant"], rules["production_rate_permille"]) == 150


def _st_ore_cache_keeps_last_on_empty_frame():
    hs = sample_handshake()
    protocol.reset_ore_cache()
    full = {
        "tick": 20,
        "you": 1,
        "entities": [],
        "economy": {"funds": 0, "power_supply": 0, "power_demand": 0},
        "ore": [{"x": 12, "y": 44, "amount": 5000}],
        "ore_tick": 20,
    }
    obs = protocol.decode_observation(full, hs)
    assert obs["ore"] == [{"x": 12, "y": 44, "amount": 5000}], obs
    assert obs["ore_tick"] == 20
    empty = {
        "tick": 21,
        "you": 1,
        "entities": [],
        "economy": {"funds": 0, "power_supply": 0, "power_demand": 0},
        "ore": [],
        "ore_tick": 20,
    }
    obs2 = protocol.decode_observation(empty, hs)
    assert obs2["ore"] == [{"x": 12, "y": 44, "amount": 5000}], "空帧沿用缓存"
    assert obs2["ore_tick"] == 20, "ore_tick 保持最近全量 tick"
    next_full = dict(full, tick=40, ore_tick=40, ore=[{"x": 3, "y": 4, "amount": 9}])
    obs3 = protocol.decode_observation(next_full, hs)
    assert obs3["ore"] == [{"x": 3, "y": 4, "amount": 9}], obs3
    obs4 = protocol.decode_observation(dict(empty, tick=41, ore_tick=40), hs)
    assert obs4["ore"] == [{"x": 3, "y": 4, "amount": 9}], "沿用最新缓存"
    # 全量帧矿已采光（ore_tick == tick 且 ore 空）→ 清空缓存。
    obs5 = protocol.decode_observation(dict(empty, tick=60, ore_tick=60), hs)
    assert obs5["ore"] == [], "全量空帧必须清空旧矿缓存"
    # ore_tick 走严格整数通道，浮点拒绝。
    try:
        protocol.decode_observation(dict(empty, ore_tick=20.0), hs)
    except ValueError:
        pass
    else:
        raise AssertionError("ore_tick 浮点必须拒绝")
    protocol.reset_ore_cache()


def _st_decode_keeps_allies():
    hs = sample_handshake()
    obj = sample_obs()
    obj["allies"] = [2]
    obj["alive_players"] = [0, 1, 2]
    obj["eliminated"] = [[2, {"verdict": "lose", "reason": "rout"}]]
    obs = protocol.decode_observation(obj, hs)
    assert obs["allies"] == [2], obs
    assert obs["alive_players"] == [0, 1, 2], obs
    assert obs["eliminated"] == [[2, {"verdict": "lose", "reason": "rout"}]], obs


def _st_executor_skips_allies():
    import hybrid

    rules = commander.load_rules("data/maps/field_96.toml")

    def ent(i, owner, kind, x, y):
        return {
            "id": i,
            "owner": owner,
            "kind": kind,
            "gx": x,
            "gy": y,
            "hp": 100,
            "constructing": None,
            "primary": False,
        }

    obs = {
        "you": 0,
        "tick": 200,
        "allies": [2],
        "entities": [
            ent(1, 0, 8, 10, 10),   # 己方步兵
            ent(10, 2, 9, 13, 10),  # 盟友坦克，3 格内
            ent(20, 1, 8, 18, 10),  # 敌方步兵，8 格内
        ],
        "economy": {"funds": 0, "power_supply": 0, "power_demand": 0},
        "production": [],
        "pending_placement": [],
        "ore": [],
    }
    assert protocol.is_enemy(obs, 2) is False
    assert protocol.is_enemy(obs, 1) is True
    assert protocol.is_enemy(obs, 0) is False
    ex = hybrid.Executor(rules, {"w": 96, "h": 96, "walk": [], "build": []}, commander.PlanQueue())
    ex.apply_intent(hybrid.Intent(stance="defend"))
    kinds, _notes = ex.tick(obs)
    atks = [k for k in kinds if "Attack" in k]
    assert atks == [{"Attack": {"units": [1], "target": 20}}], kinds


def _st_handshake_checks_teams():
    local = sample_handshake()
    remote = dict(local, teams=[0, 0])
    try:
        protocol.verify_handshake(local, remote)
    except RuntimeError:
        pass
    else:
        raise AssertionError("teams 不一致必须拒连")
    try:
        protocol.decode_handshake({"coord_scale": 1024})
    except ValueError:
        pass
    else:
        raise AssertionError("缺字段握手必须拒绝")


def _st_reader_processes_latest_frame_only():
    import socket
    import threading
    import time

    a, b = socket.socketpair()
    hs = sample_handshake()
    calls = []
    ev = threading.Event()

    def on_obs(obs):
        calls.append(obs["tick"])
        ev.set()
        return [], []

    link = commander.Link(a, hs, 1, on_obs=on_obs, log_fn=lambda s: None)
    raw = b"".join(
        (protocol.encode_line(_st_raw_obs(t)) + "\n").encode("utf-8")
        for t in range(1, 11)
    )
    b.sendall(raw)
    link.start()
    try:
        assert ev.wait(1.0), calls
        deadline = time.time() + 1.0
        while link.dropped_frames < 9 and time.time() < deadline:
            time.sleep(0.005)
        time.sleep(0.05)
        link.closed = True
        link.thread.join(1.0)
        assert calls == [10], calls
        assert link.dropped_frames == 9, link.dropped_frames
    finally:
        a.close()
        b.close()


def _st_find_place_cell_matches_reference():
    import random

    import hybrid

    rules = commander.load_rules("data/maps/field_96.toml")
    rng = random.Random(20261216)
    for case in range(50):
        w = rng.randint(6, 14)
        h = rng.randint(6, 14)
        walk = [
            [1 if rng.random() < 0.85 else 0 for _ in range(w)] for _ in range(h)
        ]
        build = [
            [1 if (walk[y][x] and rng.random() < 0.85) else 0 for x in range(w)]
            for y in range(h)
        ]
        ents = [
            {
                "id": 1,
                "owner": 1,
                "kind": 2 if rng.random() < 0.8 else 6,
                "gx": rng.randint(0, w - 1),
                "gy": rng.randint(0, h - 1),
            }
        ]
        for j in range(rng.randint(0, 4)):
            ents.append(
                {
                    "id": 10 + j,
                    "owner": rng.choice([0, 1]),
                    "kind": rng.choice([2, 4, 5, 6, 7, 8, 9]),
                    "gx": rng.randint(0, w - 1),
                    "gy": rng.randint(0, h - 1),
                }
            )
        obs = {"you": 1, "entities": ents}
        item_id = rng.choice([3, 4, 6, 7, 8, 9])
        tried = {
            (item_id, rng.randint(0, w - 1), rng.randint(0, h - 1))
            for _ in range(rng.randint(0, 3))
        }
        extra = [
            (
                rng.randint(0, w - 1),
                rng.randint(0, h - 1),
                rng.randint(1, 2),
                rng.randint(1, 2),
            )
            for _ in range(rng.randint(0, 2))
        ]
        layers = {"w": w, "h": h, "walk": walk, "build": build}
        got = hybrid.find_place_cell(obs, rules, layers, item_id, tried, extra)
        ref = hybrid._find_place_cell_ref(obs, rules, layers, item_id, tried, extra)
        assert got == ref, (case, got, ref)


def _st_log_nonblocking():
    import threading
    import time

    entered = threading.Event()
    release = threading.Event()

    def writer(_text):
        entered.set()
        release.wait(2.0)

    logger = commander.AsyncLog(maxsize=4, writer=writer)
    saved = getattr(commander, "_LOGGER", None)
    commander._LOGGER = logger
    try:
        commander.log("first")
        assert entered.wait(1.0)
        started = time.time()
        for i in range(1000):
            commander.log("line %d" % i)
        elapsed = time.time() - started
    finally:
        release.set()
        if saved is not None:
            commander._LOGGER = saved
    assert elapsed < 0.2, elapsed
    assert logger.dropped > 0, logger.dropped


def sample_obs():
    return {
        "tick": 120,
        "you": 1,
        "entities": [
            {"id": 5, "owner": 1, "kind": 2, "pos_x": 5 * 1024, "pos_y": 6 * 1024, "hp": 1500},
            {"id": 77, "owner": 0, "kind": 8, "pos_x": 40 * 1024, "pos_y": 42 * 1024, "hp": 200},
        ],
        "economy": {"funds": 10000, "power_supply": 200, "power_demand": 120},
        "production": [
            {"item": 3, "category": "building", "progress": 500, "total": 600000}
        ],
        "pending_placement": [7],
        "ore": [{"x": 12, "y": 44, "amount": 5000}],
    }


def selftest():
    hs = sample_handshake()
    assert protocol.decode_line('{"a":1}')["a"] == 1
    obs = protocol.decode_observation(sample_obs(), hs)
    assert obs["entities"][0]["gx"] == 5, obs["entities"][0]
    # 原始 HP（引擎未应用 HP_SCALE）：1000 血不能显示成 4
    assert obs["entities"][0]["hp"] == 1500, obs["entities"][0]
    assert obs["entities"][0]["gy"] == 6
    assert obs["pending_placement"] == [7]
    assert obs["ore"][0]["amount"] == 5000
    assert protocol.kind_place(2, 30, 40) == {"Place": {"item": 2, "at": {"x": 30, "y": 40}}}
    assert protocol.kind_repair(8, True) == {"Repair": {"building": 8, "on": True}}

    import commander

    rules = commander.load_rules("data/maps/field_96.toml")
    assert rules["power_plant"]["id"] == 3, rules.get("power_plant")
    # Task 1: weapon 字段（威胁分用）+ 地图 build 层（放置合法性用）
    assert rules["infantry"]["weapon"]["damage"] == 15
    assert rules["vehicle"]["weapon"]["damage"] == 30
    assert rules["infantry"]["weapon"]["cooldown_ticks"] == 24
    assert rules["power_plant"]["weapon"] is None
    assert rules["mcv"]["can_deploy"] is True and rules["conyard"]["is_conyard"] is True
    assert rules["infantry"]["can_deploy"] is False
    layers = commander.load_map_layers("data/maps/field_96.toml")
    assert layers["w"] == 96 and len(layers["build"]) == 96 and len(layers["build"][0]) == 96
    assert layers["walk"] != layers["build"], "build 层是读出来的，不是 walk 的拷贝"
    fb = commander._parse_fallback("data/factions/first.toml")
    assert any(
        it.get("weapon", {}).get("damage") == 30 for it in fb["items"] if it.get("name") == "vehicle"
    ), fb
    assert rules["barracks"]["id"] == 6
    assert rules["war_factory"]["produces"] == "vehicle"
    walk = commander.load_walk("data/maps/field_96.toml")
    assert walk[0] == 96 and walk[1] == 96 and len(walk[2]) == 96

    digest = commander.build_digest(obs, rules, walk, [], (96, 96))
    assert "power_plant" in digest, digest[:200]
    assert "hp 1500/1500" in digest, digest[:400]
    assert "资金" in digest or "funds" in digest
    assert len(digest) < 12000, len(digest)

    # 兜底解析器（无 tomllib 的旧 Python）必须能读出同一张表。
    fallback = commander._parse_fallback("data/factions/first.toml")
    assert any(it["id"] == 3 and it["name"] == "power_plant" for it in fallback["items"]), fallback

    msgs = commander.render_prompt(digest, rules)
    assert msgs[0]["role"] == "system"
    assert "commands" in msgs[0]["content"]
    assert "power_plant" in msgs[0]["content"]
    assert msgs[1]["role"] == "user" and len(msgs[1]["content"]) > 100
    sysmsg = msgs[0]["content"]
    assert "plan_build" in sysmsg and "建造规则" in sysmsg and "一律" in sysmsg, sysmsg[:400]

    # ---- 多轮续聊：后续请求带上历史，让推理端复用前缀缓存 ----
    conv = commander.Conversation(sysmsg)
    m1 = conv.messages("第一轮局面")
    assert m1 == [{"role": "system", "content": sysmsg}, {"role": "user", "content": "第一轮局面"}], m1
    conv.commit(
        "第一轮局面",
        {"role": "assistant", "content": '{"commands":[]}', "reasoning_content": "先想想"},
    )
    m2 = conv.messages("第二轮局面")
    assert [m["role"] for m in m2] == ["system", "user", "assistant", "user"], m2
    assert m2[0]["content"] == sysmsg and m2[1]["content"] == "第一轮局面"
    assert m2[2]["content"] == '{"commands":[]}' and m2[2]["reasoning_content"] == "先想想", m2[2]
    assert m2[3]["content"] == "第二轮局面"
    # 请求失败（没有 assistant 消息）不写入历史，避免出现连续两条 user 消息
    conv.commit("第二轮局面", None)
    assert [m["role"] for m in conv.messages("第三轮局面")] == ["system", "user", "assistant", "user"]
    # 超预算清空整段历史（而不是剪掉最旧的轮次，否则前缀全部对不上）
    conv_small = commander.Conversation("sys", max_turns=1)
    conv_small.commit("u1", {"role": "assistant", "content": "a1"})
    conv_small.commit("u2", {"role": "assistant", "content": "a2"})
    m_small = conv_small.messages("u3")
    assert [m["role"] for m in m_small] == ["system", "user"], m_small
    conv_chars = commander.Conversation("sys", max_chars=8)
    conv_chars.commit("12345", {"role": "assistant", "content": "67890"})
    assert [m["role"] for m in conv_chars.messages("u")] == ["system", "user"]

    # ---- 模型输出解析与校验（Task 9）----
    cmds, errs = commander.parse_model_output(
        '```json\n{"commands":[{"op":"build","item":"barracks"}]}\n```'
    )
    assert errs == [], errs
    assert cmds[0]["item"] == "barracks"

    cmds, errs = commander.parse_model_output("随便说点话")
    assert cmds == [] and errs, (cmds, errs)

    cmds, errs = commander.parse_model_output('{"commands":[{"op":"build"}, 3]}')
    assert errs, (cmds, errs)

    kinds, errs = commander.validate_commands(
        [
            {"op": "build", "item": "no_such"},
            {"op": "move", "units": [999], "x": 1, "y": 1},
            {"op": "place", "item": "barracks", "x": 300, "y": 40},
            {"op": "attack", "units": [12], "target": 77},
        ],
        obs,
        rules,
        (96, 96),
    )
    assert kinds == [] and len(errs) == 4, (kinds, errs)

    kinds, errs = commander.validate_commands(
        [
            {"op": "build", "item": "barracks"},
            {"op": "mine", "units": [5]},
            {"op": "attack", "units": [5], "target": 77},
            {"op": "place", "item": "barracks", "x": 30, "y": 40},
        ],
        obs,
        rules,
        (96, 96),
    )
    assert errs == [], errs
    assert kinds[0] == {"Build": {"item": 6}}, kinds
    assert kinds[1] == {"Mine": {"units": [5], "target": None}}
    assert kinds[2] == {"Attack": {"units": [5], "target": 77}}
    assert kinds[3] == {"Place": {"item": 6, "at": {"x": 30, "y": 40}}}

    # 客户端→Bot 的旗标契约：客户端 `llm::llm_bot_argv` 拼的每个旗标都必须在这里存在。
    opts = {a.dest for a in build_parser()._actions}
    assert {
        "addr",
        "slot",
        "meta",
        "map",
        "cadence",
        "log",
        "base_url",
        "model",
    } <= opts, opts

    # ---- thinking 模型：content 空时回退 reasoning_content（review 后修复）----
    content, err = commander.extract_content(
        {"choices": [{"message": {"content": "", "reasoning_content": '{"commands":[]}'}}]}
    )
    assert err == "" and '"commands"' in content, (content, err)
    content, err = commander.extract_content({"choices": [{"message": {"content": "  "}}]})
    assert err == "" and content == ""
    empty_cmds, empty_errs = commander.parse_model_output("")
    assert empty_cmds == [] and "空内容" in empty_errs[0], empty_errs
    # 只有长段思考、没有 JSON 的回复：报错要指出「可能被 max_tokens 截断」
    ramble = "We need answer only JSON. " * 20
    rcmds, rerrs = commander.parse_model_output(ramble)
    assert rcmds == [] and "思考" in rerrs[0], rerrs

    # ---- 客户端关窗口 → stdout 管道断开：不许抛 BrokenPipeError ----
    class _Boom:
        def write(self, _s):
            raise BrokenPipeError

        def flush(self):
            raise BrokenPipeError

    assert commander.safe_print("x", _Boom()) is False

    # ---- PlanQueue.replace（混合模式意图同步用）----
    pq_r = commander.PlanQueue()
    pq_r.awaiting = ("power_plant", 10)
    n = pq_r.replace(["power_plant", "refinery"])
    assert pq_r.snapshot() == ["refinery"] and n == 1, pq_r.snapshot()
    n = pq_r.replace(["barracks"])
    assert pq_r.snapshot() == ["barracks"] and n == 1 and pq_r.awaiting == ("power_plant", 10)

    # ---- 建筑计划队列（方案 A）----
    pq = commander.PlanQueue()
    added, errs = pq.add(["refinery"] * 12)
    assert added == 10 and errs and "已满" in errs[0], (added, errs)
    assert len(pq.snapshot()) == 10

    pq2 = commander.PlanQueue()
    assert pq2.add(["refinery", "barracks"])[0] == 2
    assert pq2.add(["power_plant"], front=True)[0] == 1
    assert pq2.snapshot() == ["power_plant", "refinery", "barracks"], pq2.snapshot()

    pq3 = commander.PlanQueue()
    pq3.add(["refinery", "barracks", "refinery"])
    assert pq3.remove("refinery", 1) is True
    assert pq3.snapshot() == ["refinery", "barracks"]
    assert pq3.remove("refinery", 1) is False

    # 槽空 → 自动派发队头（不用等模型；欠款入队后也不再等钱够）
    free = dict(obs)
    free["production"] = []
    free["pending_placement"] = []
    zero = dict(free)
    zero["economy"] = {"funds": 0, "power_supply": 0, "power_demand": 0}
    pq_zero = commander.PlanQueue()
    pq_zero.add(["power_plant"])
    kz, notez = pq_zero.dispatch(zero, rules)
    assert kz == {"Build": {"item": 3}} and "开始建造" in notez, (kz, notez)
    k, note = pq2.dispatch(free, rules)
    assert k == {"Build": {"item": 3}} and "开始建造" in note, (k, note)
    assert pq2.snapshot() == ["refinery", "barracks"], pq2.snapshot()
    # 槽忙（正在造）→ 不派发
    pq_busy = commander.PlanQueue()
    pq_busy.add(["barracks"])
    assert pq_busy.dispatch(obs, rules)[0] is None
    assert pq_busy.snapshot() == ["barracks"]
    # 被引擎拒绝（15 tick 后仍不在队列/待放置）→ 重新排队、本帧不重发
    pq_rej = commander.PlanQueue()
    pq_rej.add(["barracks"])
    k, note = pq_rej.dispatch(free, rules)
    assert k == {"Build": {"item": 6}}, k
    late = dict(free)
    late["tick"] = free["tick"] + 20
    k, note = pq_rej.dispatch(late, rules)
    assert k is None and "重新排队" in note, (k, note)
    assert pq_rej.snapshot() == ["barracks"], pq_rej.snapshot()

    # 三个新 op 的校验与效果
    pq4 = commander.PlanQueue()
    kinds, errs = commander.validate_commands(
        [
            {"op": "plan_build", "items": ["refinery", "barracks"]},
            {"op": "plan_build", "items": ["infantry"]},
            {"op": "plan_build", "items": ["power_plant"], "front": True},
        ],
        obs,
        rules,
        (96, 96),
        pq4,
    )
    assert kinds == [] and len(errs) == 1, (kinds, errs)
    assert pq4.snapshot() == ["power_plant", "refinery", "barracks"], pq4.snapshot()
    kinds, errs = commander.validate_commands(
        [
            {"op": "unplan_build", "item": "refinery", "index": 0},
            {"op": "unplan_build", "item": "refinery", "index": 0},
            {"op": "cancel_build"},
        ],
        obs,
        rules,
        (96, 96),
        pq4,
    )
    assert len(errs) == 1 and kinds == [{"CancelProduction": {"category": "building"}}], (kinds, errs)
    assert pq4.snapshot() == ["power_plant", "barracks"], pq4.snapshot()

    d_plan = commander.build_digest(obs, rules, walk, [], (96, 96), pq4)
    assert "建筑计划队列" in d_plan and "power_plant" in d_plan, d_plan[:300]

    # ---- 失败策略与摘要行（Task 10）----
    # 校验错误不算掉线（模型答了、只是指令不合法：回喂即可）。
    assert commander.should_count_failure(True, []) is True
    assert commander.should_count_failure(False, ["未知条目：x"]) is False
    assert commander.should_count_failure(False, []) is False

    # 日志目录不存在时要自建（review fix：`out/llm/` 之前永远不存在）。
    import os
    import tempfile

    with tempfile.TemporaryDirectory() as d:
        log_path = os.path.join(d, "nested", "run.log")
        commander._log(log_path, "hello")
        assert os.path.exists(log_path)

    policy = commander.FailurePolicy(3)
    assert [policy.fail("x") for _ in range(2)] == [False, False]
    assert policy.fail("x") is True
    policy2 = commander.FailurePolicy(3)
    policy2.fail("x")
    policy2.ok()
    assert policy2.fail("x") is False

    names = commander.id_to_name(rules)
    line = commander.state_line(1234, [protocol.kind_build(3)], [], names)
    assert "造" in line and "power_plant" in line, line
    line = commander.state_line(1240, [], ["未知条目：'foo'"], names)
    assert "拒绝" in line and "foo" in line, line

    q = commander.status_line(obs, rules)
    assert q.startswith("[Q] ") and "生产：" in q and "部队：" in q, q
    assert "power_plant" in q and "war_factory" in q, q
    assert "0%" in q, q

    # ---- 检测（--check）对着本机假端点（Task 11）----
    srv = commander.start_fake_openai(models=["m1"], chat_body='{"ok":true}')
    try:
        r = commander.check_endpoint(srv.base_url, "m1", "")
        assert r["ok"] is True and r["model"] == "m1", r

        r = commander.check_endpoint(srv.base_url, "", "")
        assert r["ok"] is True and r["model"] == "m1", r

        r = commander.check_endpoint(srv.base_url, "zzz", "")
        assert r["ok"] is False and r["step"] == "model_missing", r
    finally:
        srv.shutdown()

    srv = commander.start_fake_openai(models=["m1"], chat_body="<html>proxy error</html>")
    try:
        r = commander.check_endpoint(srv.base_url, "m1", "")
        assert r["ok"] is False and r["step"] == "chat_json", r
    finally:
        srv.shutdown()

    srv = commander.start_fake_openai(models=["m1"], status=401)
    try:
        r = commander.check_endpoint(srv.base_url, "m1", "sk-x")
        assert r["ok"] is False and r["step"] == "models", r
    finally:
        srv.shutdown()

    srv = commander.start_fake_openai(models=["a", "b"], chat_body='```json\n{"ok":true}\n```')
    try:
        assert commander.check_endpoint(srv.base_url, "b", "")["ok"] is True
    finally:
        srv.shutdown()

    # thinking 模型（content 空、内容在 reasoning_content）也能过检测
    srv = commander.start_fake_openai(
        models=["deepseek-reasoner"],
        chat_body={"content": "", "reasoning_content": '思考…… {"ok":true}'},
    )
    try:
        r = commander.check_endpoint(srv.base_url, "deepseek-reasoner", "")
        assert r["ok"] is True, r
    finally:
        srv.shutdown()

    # 真空 content：错误里要说清楚是 thinking 把 token 用光了
    srv = commander.start_fake_openai(
        models=["deepseek-reasoner", "deepseek-chat"], chat_body=""
    )
    try:
        r = commander.check_endpoint(srv.base_url, "deepseek-reasoner", "")
        assert r["ok"] is False and "空 content" in r["error"], r
        assert "deepseek-chat" in r["hint"], r
    finally:
        srv.shutdown()

    # HTML 页：错误里带返回内容片段，便于判断是网关替换
    srv = commander.start_fake_openai(models=["m"], chat_body="<html>bad gateway</html>")
    try:
        r = commander.check_endpoint(srv.base_url, "m", "")
        assert r["ok"] is False and "bad gateway" in r["error"], r
    finally:
        srv.shutdown()

    # call_model_reply 保留原始 assistant message（含 reasoning_content）供续聊回传
    srv = commander.start_fake_openai(
        models=["m"], chat_body={"content": '{"ok":true}', "reasoning_content": "思考"}
    )
    try:
        content, err, raw = commander.call_model_reply(
            srv.base_url, "m", "", [{"role": "user", "content": "hi"}]
        )
        assert err == "" and '"ok"' in content, (content, err)
        assert raw and raw.get("reasoning_content") == "思考", raw
    finally:
        srv.shutdown()

    r = commander.check_endpoint("http://127.0.0.1:1/v1", "m", "", timeout_list=0.5)
    assert r["ok"] is False and r["step"] in ("models", "connect"), r
    import hybrid

    hybrid.selftest()

    # ---- P5 A8–A16 独立用例 ----
    for _fn in (
        _st_read_line_split_across_recv,
        _st_read_line_too_long,
        _st_handshake_keeps_leftover,
        _st_on_obs_exception_does_not_kill_reader,
        _st_decode_failures_close_link,
        _st_closed_set_on_eof,
        _st_send_is_blocking,
        _st_send_commands_single_sendall,
        _st_dispatch_waits_for_pending,
        _st_dispatch_when_clear,
        _st_train_capped_with_feedback,
        _st_hybrid_economy_respects_pending,
        _st_extract_after_thinking_braces,
        _st_extract_last_valid,
        _st_extract_none,
        _st_extract_hybrid_keys,
        _st_extract_bounded,
        _st_item_table_shows_real_build_time,
        _st_ore_cache_keeps_last_on_empty_frame,
        _st_decode_keeps_allies,
        _st_executor_skips_allies,
        _st_handshake_checks_teams,
        _st_reader_processes_latest_frame_only,
        _st_find_place_cell_matches_reference,
        _st_log_nonblocking,
    ):
        _fn()
    print("selftest OK")
    return 0


def build_parser():
    """CLI 定义单独抽出：客户端拼 argv 时必须与这里逐字对得上（契约测试）。"""
    ap = argparse.ArgumentParser(description="llm_commander：本地模型全权代打")
    ap.add_argument("--addr", default="127.0.0.1:9000", help="宿主地址 host:port")
    ap.add_argument("--slot", type=int, default=1, help="席位号（默认 1 = 玩家位）")
    ap.add_argument("--meta", default="", help="宿主落盘的握手元数据 *.handshake.json")
    ap.add_argument("--map", default="data/maps/field_96.toml", help="地图 TOML（读规则/地形）")
    ap.add_argument(
        "--cadence",
        type=int,
        default=None,
        help="决策节奏（秒/轮）；缺省：全权 3、指挥 5",
    )
    ap.add_argument(
        "--mode",
        choices=("full", "hybrid"),
        default="full",
        help="全权（默认，逐条指令）或 指挥（意图 JSON + 本地执行器）",
    )
    ap.add_argument(
        "--timeout",
        type=float,
        default=60.0,
        help="单轮模型请求超时秒数（本地大模型建议 60+）",
    )
    ap.add_argument(
        "--max-tokens",
        dest="max_tokens",
        type=int,
        default=1536,
        help="单轮回复 token 上限（思考型模型需要更大；非思考模型 512 足够）",
    )
    ap.add_argument("--log", default="", help="完整日志路径（prompt 摘要/响应/指令）")
    ap.add_argument("--base-url", default="http://127.0.0.1:11434/v1", help="OpenAI 兼容端点")
    ap.add_argument("--model", default="", help="模型名")
    ap.add_argument("--check", action="store_true", help="只做端点检测并输出一行 JSON")
    ap.add_argument("--selftest", action="store_true", help="离线自检（不连网）")
    return ap


def main():
    args = build_parser().parse_args()
    if args.selftest:
        return selftest()
    if args.cadence is None:
        args.cadence = 5 if args.mode == "hybrid" else 3
    if args.check:
        import importlib

        commander = importlib.import_module("commander")
        result = commander.check_endpoint(args.base_url, args.model, protocol.api_key_from_env())
        protocol.print_one_line(result)
        return 0 if result.get("ok") else 1
    import importlib

    if args.mode == "hybrid":
        return importlib.import_module("hybrid").run_hybrid(args)
    return importlib.import_module("commander").run(args)


if __name__ == "__main__":
    sys.exit(main())
