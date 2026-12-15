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
        "slot": 1,
        "role": "Player",
    }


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
