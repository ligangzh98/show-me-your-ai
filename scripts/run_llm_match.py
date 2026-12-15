#!/usr/bin/env python3
"""run_llm_match.py —— 本地 AI（LLM）代打的无头冒烟 + 可打性报告。

两种模式：

    python3 scripts/run_llm_match.py --mock --seeds 1 2
        起一个**假 OpenAI 端点**（返回固定指令）+ host + official + llm_commander，
        断言：宿主没踢席位、Bot 出了合法指令、对局真的在推进。

    python3 scripts/run_llm_match.py --report --seeds 7 --base-url http://127.0.0.1:11434/v1 --model qwen2.5:14b
        用真模型跑一局，把「首个电厂/精炼/兵营/车厂/矿车/作战单位/首次攻击」的 tick
        打成一张表 —— 回答「我这台模型到底会不会玩」。

只依赖标准库；对局本身仍走 `tcp_host` + 公开 NDJSON 协议。
"""

import argparse
import json
import pathlib
import re
import socket
import subprocess
import sys
import threading
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "bots" / "llm_commander"))

import commander  # noqa: E402


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def wait_port(port, timeout=30.0):
    """等宿主开始监听（短连接探活；宿主会把无握手的连接拒掉，不影响对局）。"""
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                return True
        except OSError:
            time.sleep(0.05)
    return False


def kinds_for_seat(log_path, seat=1):
    """从对局日志（ndjson）里读出某席位真发出去的指令种类名。"""
    names = []
    try:
        with open(log_path, "r", encoding="utf-8") as fh:
            for line in fh:
                try:
                    rec = json.loads(line)
                except ValueError:
                    continue
                for c in rec.get("cmds", []) or []:
                    if c.get("player") == seat:
                        k = c.get("kind")
                        if isinstance(k, dict) and len(k) == 1:
                            names.append(next(iter(k)))
    except OSError:
        pass
    return names


def pump(proc, sink, tag):
    """后台读子进程 stdout/stderr，带前缀塞进 sink（列表）。"""

    def _run(pipe, prefix):
        for line in pipe:
            sink.append("%s %s" % (prefix, line.rstrip()))

    for pipe, prefix in ((proc.stdout, tag), (proc.stderr, tag + "!")):
        if pipe is not None:
            threading.Thread(target=_run, args=(pipe, prefix), daemon=True).start()


def build(args):
    if args.no_build:
        return
    subprocess.run(
        ["cargo", "build", "--release", "--workspace"],
        cwd=ROOT,
        check=True,
    )


def run_one(seed, args, base_url, model, tag):
    port = free_port()
    addr = "127.0.0.1:%d" % port
    map_arg = str((ROOT / "data" / "maps" / ("%s.toml" % args.map)).resolve())
    out_dir = ROOT / "out" / "llm_smoke"
    out_dir.mkdir(parents=True, exist_ok=True)
    log = out_dir / ("%s-seed%d.ndjson" % (tag, seed))
    bot_log = ROOT / "out" / "llm" / ("%s-seed%d.log" % (tag, seed))

    host = subprocess.Popen(
        [
            str(ROOT / "target" / "release" / "tcp_host"),
            "--listen", addr,
            "--seats", "2",
            "--seed", str(seed),
            "--ticks", str(args.ticks),
            "--log", str(log),
            "--map", map_arg,
            "--speed", str(args.speed),
        ],
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    host_lines = []
    pump(host, host_lines, "[host]")

    if not wait_port(port):
        host.kill()
        return {"seed": seed, "ok": False, "why": "宿主没有开始监听", "lines": host_lines}

    procs = [host]
    try:
        official = subprocess.Popen(
            [
                str(ROOT / "target" / "release" / "official"),
                "--addr", addr,
                "--slot", "0",
                "--map", map_arg,
                "--level", args.level,
            ],
            cwd=ROOT,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        procs.append(official)
        pump(official, host_lines, "[official]")

        bot = subprocess.Popen(
            [
                sys.executable, "-u",
                str(ROOT / "bots" / "llm_commander" / "main.py"),
                "--addr", addr,
                "--slot", "1",
                "--meta", str(log.with_suffix(".handshake.json")),
                "--map", map_arg,
                "--cadence", "1",
                "--log", str(bot_log),
                "--base-url", base_url,
                "--model", model,
                "--mode", args.mode,
            ],
            cwd=ROOT,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        procs.append(bot)
        bot_lines = []
        pump(bot, bot_lines, "")

        try:
            host.wait(timeout=args.timeout)
        except subprocess.TimeoutExpired:
            pass

        # 给 Bot 一点时间把最后一行吐出来，再收尾。
        time.sleep(0.5)
    finally:
        for p in procs[1:]:
            if p.poll() is None:
                p.terminate()
        for p in procs[1:]:
            try:
                p.wait(timeout=5)
            except subprocess.TimeoutExpired:
                p.kill()

    time.sleep(0.2)
    joined_host = "\n".join(host_lines)
    joined_bot = "\n".join(bot_lines)
    kicked = "踢" in joined_host or "踢" in joined_bot
    # 「请求模型…」是进度行，不算一轮决策。两种模式每轮都有一行 `N.N秒｜…` 的输出
    # （全权 = 状态行，指挥 = `N.N秒｜意图：造 …`）。
    commands = [
        ln
        for ln in bot_lines
        if re.match(r"^\d+(?:\.\d+)?秒｜", ln.strip()) and "请求模型" not in ln
    ]
    built = any("造" in ln for ln in commands)
    placed = any("放置" in ln for ln in commands)
    # 计划队列自动派发（`自动：` 行）——证明 Bot 不用等模型下一轮就会发 Build
    dispatched = any(ln.strip().startswith("自动：") for ln in bot_lines)
    has_intent = any("｜意图：" in ln for ln in bot_lines)
    has_exec = any(ln.strip().startswith("执行：") for ln in bot_lines)
    # 直接看对局日志里席位 1 真发出去的指令种类（不靠文本猜）
    kinds_seat1 = kinds_for_seat(log, seat=1)
    need_kinds = {"Deploy", "Build", "Place", "Mine", "Train", "Move"}
    have_kinds = need_kinds <= set(kinds_seat1)
    ticks = 0
    m = re.search(r"ticks: (\d+)", joined_host)
    if m:
        ticks = int(m.group(1))
    log_ok = bot_log.exists() and bot_log.stat().st_size > 0
    crashed = any("Traceback" in ln for ln in bot_lines + host_lines)
    if args.mode == "hybrid":
        ok = (
            not kicked
            and not crashed
            and has_intent
            and has_exec
            and (dispatched or not args.mock)
            and (have_kinds or not args.mock)
            and ticks > 200
            and log_ok
            and host.returncode == 0
        )
    else:
        ok = (
            not kicked
            and not crashed
            and len(commands) >= args.min_rounds
            and built
            and placed
            and (dispatched or not args.mock)
            and ticks > 100
            and log_ok
            and host.returncode == 0
        )
    return {
        "seed": seed,
        "ok": ok,
        "why": ""
        if ok
        else (
            "kicked=%s crashed=%s rounds=%d built=%s placed=%s dispatched=%s intent=%s exec=%s kinds=%s ticks=%d log_ok=%s host_rc=%s"
            % (
                kicked,
                crashed,
                len(commands),
                built,
                placed,
                dispatched,
                has_intent,
                has_exec,
                sorted(set(kinds_seat1)),
                ticks,
                log_ok,
                host.returncode,
            )
        ),
        "rounds": len(commands),
        "ticks": ticks,
        "bot_lines": commands,
        "lines": host_lines,
    }


MILESTONES = [
    "conyard",
    "power_plant",
    "refinery",
    "barracks",
    "war_factory",
    "miner",
    "infantry",
    "vehicle",
]


def report(bot_lines):
    """从 Bot 的 stdout 摘要里抽里程碑 tick（「造/出 X」首次出现）。"""
    first = {}
    first_attack = None
    idle = 0
    rounds = 0
    for line in bot_lines:
        s = line.strip()
        if "请求模型" in s:
            continue
        m = re.match(r"^(\d+(?:\.\d+)?)秒｜(.*)", s)
        if not m:
            continue
        rounds += 1
        sec = float(m.group(1))
        text = m.group(2)
        for name in MILESTONES:
            if name in text and name not in first:
                first[name] = sec
        if ("攻击" in text or "进攻" in text) and first_attack is None:
            first_attack = sec
        if "本轮不动" in text:
            idle += 1
    return first, first_attack, idle, rounds


def main():
    ap = argparse.ArgumentParser(description="本地 AI 代打：冒烟 / 可打性报告")
    ap.add_argument("--seeds", type=int, nargs="+", default=[1])
    ap.add_argument("--mock", action="store_true", help="用假端点（固定指令）跑通链路")
    ap.add_argument("--report", action="store_true", help="真模型：打印里程碑表")
    ap.add_argument("--base-url", default="http://127.0.0.1:11434/v1")
    ap.add_argument("--model", default="")
    ap.add_argument("--map", default="field_96")
    ap.add_argument(
        "--mode",
        choices=("full", "hybrid"),
        default="full",
        help="Bot 代打风格：full=全权（默认）/ hybrid=指挥（意图+执行器）",
    )
    ap.add_argument("--level", default="weak")
    ap.add_argument("--speed", type=float, default=8.0, help="宿主实时倍速（默认 8×）")
    ap.add_argument("--ticks", type=int, default=2400)
    ap.add_argument("--timeout", type=float, default=180.0)
    ap.add_argument("--min-rounds", type=int, default=6)
    ap.add_argument("--no-build", action="store_true")
    args = ap.parse_args()

    build(args)

    srv = None
    if args.mock:
        if args.mode == "hybrid":
            # 指挥模式：固定一份意图 JSON（电厂+精炼排队、步兵配比、守家）
            hybrid_intent = (
                '{"reasoning":"mock","build_order":["power_plant","barracks","war_factory"],'
                '"miner_target":1,"train":{"infantry":1},"army_target":1,'
                '"stance":"attack","attack_target":"NE"}'
            )

            def mock_body(n):
                return hybrid_intent
        else:
            # 固定三段循环：排计划 → 放置 → 出兵。覆盖 plan_build / place / train
            # 以及「计划队列自动派发」这条新路径。
            script = [
                '{"commands":[{"op":"plan_build","items":["power_plant","refinery"]}]}',
                '{"commands":[{"op":"place","item":"power_plant","x":20,"y":20}]}',
                '{"commands":[{"op":"train","item":"infantry"}]}',
            ]

            def mock_body(n):
                return script[(n - 1) % len(script)]

        srv = commander.start_fake_openai(models=["mock"], chat_body=mock_body)
        base_url, model = srv.base_url, "mock"
    else:
        if not args.model:
            print("非 --mock 模式需要 --model（或直接用 --mock 冒烟）", file=sys.stderr)
            return 2
        base_url, model = args.base_url, args.model

    fail = 0
    try:
        for seed in args.seeds:
            tag = ("mock" if args.mock else "live") + "-" + args.mode
            if srv is not None:
                srv.payloads.clear()
            res = run_one(seed, args, base_url, model, tag)
            with_history = None
            if srv is not None:
                # 多轮续聊：第 2 轮起请求里应带上之前的 assistant 消息（命中前缀缓存的前提）
                with_history = sum(
                    1
                    for p in srv.payloads
                    if isinstance(p, dict)
                    and any(m.get("role") == "assistant" for m in p.get("messages", []))
                )
                if res["ok"] and res.get("rounds", 0) > 1 and with_history == 0:
                    res["ok"] = False
                    res["why"] = "多轮请求没有回传 assistant 历史"
            status = "OK" if res["ok"] else "FAIL"
            print("[%s] seed=%d %s" % (tag, seed, status))
            if not res["ok"]:
                fail += 1
                print("  " + res["why"])
            if args.mock:
                print(
                    "  rounds=%d ticks=%d history_reqs=%s"
                    % (res.get("rounds", 0), res.get("ticks", 0), with_history)
                )
            first, first_attack, idle, rounds = report(res.get("bot_lines", []))
            if rounds:
                cells = " ".join(
                    "%s@%s"
                    % (name, ("%.0fs" % first[name]) if name in first else "-")
                    for name in MILESTONES
                )
                print("  里程碑：%s 首攻@%s 空转=%d/%d"
                      % (cells, ("%.0fs" % first_attack) if first_attack is not None else "-", idle, rounds))
    finally:
        if srv is not None:
            srv.shutdown()
    return 1 if fail else 0


if __name__ == "__main__":
    sys.exit(main())
