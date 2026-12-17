#!/usr/bin/env python3
"""并发无头对局：一次跑多局「宿主 + 双 Bot + 旁观记录器」，统一汇总。

与 `scripts/run_bot_match.sh` 的区别：
- `run_bot_match.sh` 一次只跑一局（串行）；本脚本用线程池并发跑多局；
- 每局独立端口 / 目录，互不覆盖；
- 旁观记录器把全场摘要采样写成 `summary.jsonl`（资金/电力/建筑/单位/矿量）；
- 可分别指定两边 AI 等级，方便做「弱 vs 中」「中 vs 大师」对比。

用法示例：
    python3 scripts/run_multi_matches.py --seeds 1 2 3 4 --jobs 4
    python3 scripts/run_multi_matches.py --seeds 11 12 --level medium
    python3 scripts/run_multi_matches.py --seeds 21 22 --level0 weak --level1 master
    python3 scripts/run_multi_matches.py --mode 1v2 --seeds 31 32 --jobs 2
    python3 scripts/run_multi_matches.py --players 5 --mode ffa --levels rookie,weak,medium,master,weak --seeds 41
    python3 scripts/run_multi_matches.py --seeds 51 --opponent python --speed 20
    python3 scripts/run_multi_matches.py --self-check
    # 每 2 局录制（seed 偶数）、其中每 4 局额外打包 *.match.json
    python3 scripts/run_multi_matches.py --seeds 1 2 3 4 --record-every 2 --bundle-every 4

产物（默认 `out/analysis/<tag>_<seed>/`）：
    host.log / official0.log / official1.log / spectate.log
    match.ndjson                 权威指令日志（可回放）
    match.handshake.json         宿主落盘的握手元数据（≤64KiB，不含地图）
    match.replay.json            录制旁车（地图 TOML 快照；录制开启时）
    match.match.json             单文件对局包（--bundle-every 选中且录制开启时）
    summary.jsonl                旁观采样（每 --spectator-every tick 一行）
以及 `out/analysis/<tag>_results.tsv` 汇总表。

确定性说明：每局日志可逐 tick 回放；但在线跑时 Bot 指令到达宿主的 tick 会受
进程调度影响，因此同一 seed 的两次“在线”运行不保证 final_hash 相同。严格对拍请
回放同一份 match.ndjson，而不是重跑在线 Bot。
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import pathlib
import re
import shutil
import socket
import stat
import subprocess
import sys
import time

from _platform import exe, parse_listening, python_cmd, reap, spawn as spawn_proc

ROOT = pathlib.Path(__file__).resolve().parents[1]
BIN = ROOT / "target" / "release"
SPECTATE = pathlib.Path(__file__).resolve().with_name("spectate.py")
DEFAULT_OUT = ROOT / "out" / "analysis"


def free_port() -> int:
    s = socket.socket()
    try:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])
    finally:
        s.close()


def wait_port(host: str, port: int, timeout: float) -> bool:
    """等待宿主监听（探测连接会触发宿主一条「未握手」噪声日志，属正常）。"""
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with socket.create_connection((host, port), timeout=0.3):
                return True
        except OSError:
            time.sleep(0.05)
    return False


def read_map_size(path: pathlib.Path) -> int:
    """从地图 TOML 读最大边长（旁观记录器的越界检查用）。"""
    try:
        import tomllib  # Python 3.11+

        with path.open("rb") as fh:
            data = tomllib.load(fh)
        return max(int(data.get("w", 0)), int(data.get("h", 0))) or 96
    except Exception:
        text = path.read_text(encoding="utf-8", errors="replace")
        w = re.search(r"^\s*w\s*=\s*(\d+)", text, re.MULTILINE)
        h = re.search(r"^\s*h\s*=\s*(\d+)", text, re.MULTILINE)
        if w and h:
            return max(int(w.group(1)), int(h.group(1)))
        return 96


def parse_host_log(path: pathlib.Path) -> dict[str, str]:
    keys = ("ticks:", "final_hash:", "end_state:", "矿量:")
    out: dict[str, str] = {}
    if not path.exists():
        return out
    for raw in path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = raw[7:] if raw.startswith("[host] ") else raw
        for key in keys:
            if line.startswith(key):
                out[key.rstrip(":")] = line[len(key):].strip()
    return out


def parse_end_state(line: str) -> dict | None:
    """解析终局行；未终局（null/none）返回 None，不做子串匹配。

    支持两类行：
    - JSON 行：`{"end_state": {...}}` 或 `{"end_state": null}`（或直接 end 对象）；
    - 宿主 stdout 文本行：`end_state: winner seat 0; seat 0: WIN (...); ...`。
    返回 dict 至少含 `winner` 与 `reason` 字段。
    """
    s = line.strip()
    if s.startswith("[host] "):
        s = s[len("[host] "):].strip()
    if not s:
        return None
    if s.startswith("{"):
        try:
            rec = json.loads(s)
        except ValueError:
            return None
        if not isinstance(rec, dict):
            return None
        end = rec["end_state"] if "end_state" in rec else rec
        if end is None:
            return None
        if isinstance(end, dict):
            out = dict(end)
            out.setdefault("winner", end.get("winner", end.get("outcome")))
            out.setdefault("reason", end.get("reason", ""))
            return out
        return {"winner": end, "reason": ""}
    if s.startswith("end_state:"):
        val = s[len("end_state:"):].strip()
        if val in ("", "none", "null"):
            return None
        m = re.search(r"winner seat (\d+)", val)
        winner: object = ("winner seat " + m.group(1)) if m else ("draw" if val.startswith("draw") else val.split(";")[0])
        reasons = re.findall(r"(?:LOSE|WIN|DRAW) \(([^)]*)\)", val)
        reason = "; ".join(reasons)
        return {"winner": winner, "reason": reason, "text": val}
    return None


def terminate(p: subprocess.Popen | None) -> None:
    reap([p])


def spawn(cmd: list[str], log_path: pathlib.Path):
    """启动子进程并把 stdout/stderr 落盘；返回 (进程, 文件句柄)。"""
    fh = log_path.open("w", encoding="utf-8")
    p = spawn_proc(cmd, stdout=fh, stderr=subprocess.STDOUT)
    return p, fh


def _retry_chmod(func, path, exc_info) -> None:
    for _ in range(3):
        try:
            os.chmod(path, stat.S_IWRITE)
            func(path)
            return
        except Exception:
            time.sleep(0.2)
    exc = exc_info[1] if isinstance(exc_info, tuple) and len(exc_info) > 1 else exc_info
    raise exc


def _error_result(seed: int, notes: str) -> dict:
    return {
        "seed": seed,
        "dir": "",
        "status": "error",
        "host_rc": None,
        "ticks": "",
        "final_hash": "",
        "end_state": "",
        "ore": "",
        "notes": [notes],
    }


def _run_one_inner(seed: int, args: argparse.Namespace, map_path: pathlib.Path,
                   map_size: int) -> dict:
    tag = args.tag.replace("/", "_")
    d = args.out_dir / ("%s_%d" % (tag, seed))
    result: dict = {"seed": seed, "dir": str(d), "status": "ok", "host_rc": None,
                    "ticks": "", "final_hash": "", "end_state": "", "ore": "",
                    "notes": []}
    if d.exists():
        try:
            shutil.rmtree(d, onerror=_retry_chmod)
        except Exception as e:
            result["notes"].append("rmtree: %r" % e)
    d.mkdir(parents=True, exist_ok=True)
    log = d / "match.ndjson"
    meta = d / "match.handshake.json"
    record = args.record_every > 0 and seed % args.record_every == 0
    bundle = record and args.bundle_every > 0 and seed % args.bundle_every == 0
    if args.teams:
        teams_csv = args.teams
    elif args.mode == "ffa":
        teams_csv = ",".join(str(i) for i in range(args.players))
    else:
        teams_csv = "0," + ",".join(["1"] * (args.players - 1))
    host = None
    spec = None
    bots: list[subprocess.Popen] = []
    handles = []

    def spawn_tracked(cmd: list[str], name: str):
        p, fh = spawn(cmd, d / name)
        handles.append(fh)
        return p

    try:
        port = 0
        for attempt in range(3):
            port = free_port()
            host_cmd = [
                str(BIN / exe("tcp_host")), "--listen", "127.0.0.1:%d" % port,
                "--seats", str(args.players), "--teams", teams_csv,
                "--seed", str(seed), "--ticks", str(args.ticks),
                "--meta", str(meta), "--map", str(map_path),
            ]
            if record:
                host_cmd += ["--log", str(log)]
            if bundle:
                host_cmd += ["--bundle"]
            host_cmd += (["--speed", str(args.speed)] if args.speed > 0 else ["--fast"])
            if args.stats:
                host_cmd += ["--stats"]
            host = spawn_tracked(host_cmd, "host.log")
            # 宿主先落 meta 再 bind；等两件事都就绪再拉旁观与 Bot。
            deadline = time.time() + 20.0
            while time.time() < deadline:
                if host.poll() is not None:
                    break
                if meta.exists():
                    break
                time.sleep(0.02)
            if host.poll() is not None and attempt < 2:
                # 极可能端口被抢：换一个端口重试（最多 3 次）。
                reap([host])
                host = None
                continue
            break
        if host is None or host.poll() is not None:
            result["notes"].append("host exited before listen")
            return result
        if not meta.exists():
            result["notes"].append("meta timeout")
            return result
        if not wait_port("127.0.0.1", port, 10.0):
            result["notes"].append("port timeout")
            return result

        spec = spawn_tracked(
            python_cmd() + [
                str(SPECTATE),
                "--addr", "127.0.0.1:%d" % port,
                "--meta", str(meta),
                "--out", str(d / "summary.jsonl"),
                "--stride", str(args.spectator_every),
                "--map-size", str(map_size),
            ],
            "spectate.log",
        )

        for slot in range(args.players):
            if args.players == 2 and slot == 1 and args.opponent == "python":
                cmd = python_cmd() + [
                    str(ROOT / "bots/examples/python_miner/main.py"),
                    "--addr", "127.0.0.1:%d" % port,
                    "--slot", "1",
                    "--meta", str(meta),
                ]
                name = "python1.log"
            else:
                if args.levels:
                    level = args.levels[slot]
                else:
                    level = (
                        args.level0 if slot == 0 and args.level0
                        else args.level1 if slot == 1 and args.level1
                        else args.level
                    )
                cmd = [
                    str(BIN / exe("official")),
                    "--addr", "127.0.0.1:%d" % port,
                    "--slot", str(slot),
                    "--map", str(map_path),
                    "--level", level,
                    "--teams", teams_csv,
                ]
                name = "official%d.log" % slot
            bots.append(spawn_tracked(cmd, name))

        try:
            host.wait(timeout=args.timeout)
        except subprocess.TimeoutExpired:
            result["notes"].append("host timeout")
            terminate(host)
        result["host_rc"] = host.returncode

        for p in bots + ([spec] if spec else []):
            try:
                p.wait(timeout=3)
            except subprocess.TimeoutExpired:
                terminate(p)

        summary = parse_host_log(d / "host.log")
        result["ticks"] = summary.get("ticks", "")
        result["final_hash"] = summary.get("final_hash", "")
        result["end_state"] = summary.get("end_state", "")
        result["ore"] = summary.get("矿量", "")
        if not result["end_state"]:
            result["notes"].append("end_state missing")
        elif parse_end_state("end_state: " + result["end_state"]) is None:
            result["notes"].append("end_state none (ticks exhausted)")
        for p in bots:
            if p.returncode not in (0, None):
                result["notes"].append("bot rc=%r" % p.returncode)
        if spec is not None and spec.returncode not in (0, None):
            result["notes"].append("spectate rc=%r" % spec.returncode)
        return result
    finally:
        reap(bots + ([spec] if spec else []) + ([host] if host else []))
        for fh in handles:
            try:
                fh.close()
            except Exception:
                pass


def run_one(seed: int, args: argparse.Namespace, map_path: pathlib.Path,
            map_size: int) -> dict:
    try:
        return _run_one_inner(seed, args, map_path, map_size)
    except Exception as e:
        return _error_result(seed, repr(e))


def run_one_isolated(fn, seed: int, args, map_path: pathlib.Path, map_size: int) -> dict:
    """单局异常隔离：任意一局抛异常只毁这一局，返回 status=error。"""
    try:
        return fn(seed, args, map_path, map_size)
    except Exception as e:
        return _error_result(seed, repr(e))


def summary_lines(results: list[dict]) -> list[str]:
    """汇总输出：每个 seed 一行（成功/错误都在内）。"""
    out: list[str] = []
    for r in results:
        st = r.get("status", "ok")
        line = "seed %s  status=%s  host_rc=%r  ticks=%s" % (
            r.get("seed"), st, r.get("host_rc"), r.get("ticks") or "?")
        if r.get("end_state"):
            line += "  " + r["end_state"]
        if r.get("notes"):
            line += "  | " + "; ".join(r["notes"])
        out.append(line)
    return out


def self_check() -> int:
    logic_ok = True
    try:
        d = parse_end_state('{"end_state":{"winner":"seat 0","reason":"rout"}}')
        assert isinstance(d, dict) and "winner" in d and "reason" in d, d
        assert parse_end_state('{"end_state": null}') is None
        assert parse_end_state("end_state: none") is None
        d2 = parse_end_state('{"end_state":{"winner":1,"reason":"none of the above"}}')
        assert d2 is not None and "none" in str(d2["reason"]), d2
        d3 = parse_end_state(
            "end_state: winner seat 0; seat 0: WIN (opponent routed); seat 1: LOSE (routed)")
        assert isinstance(d3, dict) and "winner" in d3 and "reason" in d3, d3
        assert parse_listening("LISTENING 127.0.0.1:5") == 5
        assert parse_listening("[host] tick 200…") is None

        def boom(seed, args, mp, ms):
            raise RuntimeError("boom")

        err = run_one_isolated(boom, 7, None, None, None)
        assert err["status"] == "error" and "boom" in err["notes"][0], err
        okr = {"seed": 1, "status": "ok", "host_rc": 0, "ticks": "10",
               "end_state": "winner seat 0", "notes": []}
        assert len(summary_lines([okr, err])) == 2
        # R4：--mode ffa 默认 ring_128_{N}p，1vN 仍为 arena_128_{N+1}p
        assert default_map("ffa", 3) == "ring_128_3p"
        assert default_map("ffa", 4) == "ring_128_4p"
        assert default_map("ffa", 5) == "ring_128_5p"
        assert default_map("1v4", 5) == "arena_128_5p"
        assert default_map("1v3", 4) == "arena_128_4p"
        assert default_map("1v2", 3) == "arena_128_3p"
        assert default_map("1v1", 2) == "field_96"
    except AssertionError as e:
        logic_ok = False
        print("[self-check] logic check failed: %r" % (e,), file=sys.stderr)

    missing = False
    for name in ("tcp_host", "official"):
        p = BIN / exe(name)
        exists = p.exists()
        print("[self-check] %s exists=%s" % (p, exists))
        if not exists:
            missing = True
    if missing:
        print("[self-check] 缺二进制；先 cargo build --release --workspace", file=sys.stderr)
        return 2
    if not logic_ok:
        return 1
    print("[self-check] OK")
    return 0


def default_map(mode: str, players: int) -> str:
    """未指定 --map 时的默认地图：FFA 用 ring 系列，1vN 仍用 arena（R4）。"""
    if players == 2:
        return "field_96"
    if mode == "ffa" and players in (3, 4, 5):
        return "ring_128_%dp" % players
    return "arena_128_%dp" % players


def main() -> int:
    ap = argparse.ArgumentParser(
        description="并发无头对局（官方 AI / Python 示例）+ 旁观摘要记录",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=__doc__.split("用法示例：", 1)[-1],
    )
    ap.add_argument("--self-check", action="store_true",
                    help="只检查二进制路径与脚本内置逻辑，不启动对局")
    ap.add_argument("--seeds", nargs="+", type=int, default=None, help="对局种子（每局一个）")
    ap.add_argument("--ticks", type=int, default=24000, help="宿主 tick 上限（默认 24000）")
    ap.add_argument("--players", type=int, choices=(2, 3, 4, 5), default=None,
                    help="席位数（2–5；缺省由 --mode 推断，否则 2；5 默认 arena_128_5p）")
    ap.add_argument("--mode", choices=["ffa", "1v1", "1v2", "1v3", "1v4"], default=None,
                    help="对战模式：ffa 自由混战 / 1vN 席位 0 对 N 个结盟 AI（缺省 2 席为 1v1，其余 ffa）")
    ap.add_argument("--teams", default="",
                    help="自定义队伍 CSV（如 0,1,1）；给出时覆盖 --mode 推导")
    ap.add_argument("--map", default="", help="data/maps/<name>.toml 的 name（缺省按席位数选）")
    ap.add_argument("--tag", default="batch", help="输出目录前缀")
    ap.add_argument("--jobs", type=int, default=4, help="并发局数（默认 4）")
    ap.add_argument("--timeout", type=float, default=240.0, help="单局宿主超时秒数")
    ap.add_argument("--spectator-every", type=int, default=50, help="旁观采样间隔 tick")
    ap.add_argument("--speed", type=float, default=20.0,
                    help="实时倍速（默认 20；0 = --fast 不限速）")
    ap.add_argument("--opponent", choices=["official", "python"], default="official",
                    help="席位 1 的对手（python 示例只用于连通性/跨语言测试）")
    ap.add_argument("--level", choices=["rookie", "weak", "medium", "master"], default="weak",
                    help="两边官方 AI 等级（默认弱版）")
    ap.add_argument("--level0", choices=["rookie", "weak", "medium", "master"],
                    help="只覆盖席位 0 等级（跨档对比用）")
    ap.add_argument("--level1", choices=["rookie", "weak", "medium", "master"],
                    help="只覆盖席位 1 等级（跨档对比用）")
    ap.add_argument("--levels", default="",
                    help="逐席位等级 CSV（如 rookie,weak,medium,master,weak）；覆盖 --level/--level0/--level1")
    ap.add_argument("--out-dir", type=pathlib.Path, default=DEFAULT_OUT,
                    help="输出根目录（默认 out/analysis）")
    ap.add_argument("--stats", action="store_true", help="宿主打印每 tick p50/p95/max 耗时")
    ap.add_argument("--record-every", type=int, default=1,
                    help="每 N 局开启录制（seed %% N == 0；默认 1 = 全部；0 = 不录制）")
    ap.add_argument("--bundle-every", type=int, default=0,
                    help="已录制局中每 N 局生成单个 *.match.json（seed %% N == 0；默认 0 = 不打包）")
    ap.add_argument("--no-build", action="store_true", help="跳过 cargo build（假定已构建）")
    args = ap.parse_args()

    if args.self_check:
        return self_check()
    if not args.seeds:
        ap.error("--seeds is required unless --self-check")
    if args.record_every < 0 or args.bundle_every < 0:
        ap.error("--record-every/--bundle-every 不能为负")
    if args.bundle_every > 0 and args.record_every == 0:
        ap.error("--bundle-every 需要录制开启（--record-every > 0）")

    mode_players = {"1v1": 2, "1v2": 3, "1v3": 4, "1v4": 5}
    if args.mode is None:
        args.mode = "1v1" if args.players in (None, 2) else "ffa"
    if args.mode in mode_players:
        expected = mode_players[args.mode]
        if args.players is not None and args.players != expected:
            print("--mode %s 需要 --players %d" % (args.mode, expected), file=sys.stderr)
            return 2
        args.players = expected
    if args.players is None:
        args.players = 2
    if args.teams:
        parts = [p for p in args.teams.replace(" ", "").split(",") if p != ""]
        if len(parts) != args.players:
            print("--teams 长度 %d 与 --players %d 不一致" % (len(parts), args.players),
                  file=sys.stderr)
            return 2
    if args.levels:
        args.levels = [p.strip() for p in args.levels.split(",") if p.strip()]
        valid = {"rookie", "weak", "medium", "master"}
        if len(args.levels) != args.players or any(x not in valid for x in args.levels):
            print("--levels 须为 %d 个 rookie/weak/medium/master，得到 %r"
                  % (args.players, args.levels), file=sys.stderr)
            return 2
    if not args.map:
        args.map = default_map(args.mode, args.players)
    map_path = ROOT / "data" / "maps" / (args.map + ".toml")
    if not map_path.exists():
        print("地图不存在: %s" % map_path, file=sys.stderr)
        return 2
    if not SPECTATE.exists():
        print("缺旁观记录器: %s" % SPECTATE, file=sys.stderr)
        return 2
    if args.out_dir.is_absolute():
        args.out_dir = args.out_dir.resolve()
    else:
        args.out_dir = (ROOT / args.out_dir).resolve()

    if not args.no_build:
        print("[batch] cargo build --release --workspace …", flush=True)
        try:
            subprocess.run(["cargo", "build", "--release", "--workspace"],
                           cwd=str(ROOT), check=True)
        except subprocess.CalledProcessError as e:
            print("[batch] 构建失败: %s" % e, file=sys.stderr)
            return 2
    for name in ("tcp_host", "official"):
        if not (BIN / exe(name)).exists():
            print("[batch] 缺二进制 %s；先 cargo build --release --workspace" % (BIN / exe(name)),
                  file=sys.stderr)
            return 2

    args.out_dir.mkdir(parents=True, exist_ok=True)
    map_size = read_map_size(map_path)
    jobs = max(1, min(args.jobs, len(args.seeds)))
    level_desc = (
        ",".join(args.levels) if args.levels
        else args.level + (" (l0=%s l1=%s)" % (args.level0, args.level1)
                           if args.level0 or args.level1 else "")
    )
    print("[batch] seeds=%s jobs=%d players=%d mode=%s teams=%s map=%s speed=%s level=%s" % (
        args.seeds, jobs, args.players, args.mode,
        args.teams or ("ffa" if args.mode == "ffa" else "0," + ",".join(["1"] * (args.players - 1))),
        args.map,
        "fast" if args.speed <= 0 else ("%gx" % args.speed),
        level_desc,
    ), flush=True)

    with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as pool:
        results = list(pool.map(
            lambda s: run_one_isolated(run_one, s, args, map_path, map_size), args.seeds))

    print("\n===== 结果 =====")
    failures = 0
    for line in summary_lines(results):
        print(line)
    for r in results:
        raw_end = r.get("end_state", "")
        parsed_end = parse_end_state("end_state: " + raw_end) if raw_end else None
        if r.get("status") == "error" or r.get("host_rc") != 0 or parsed_end is None:
            failures += 1

    tsv = args.out_dir / ("%s_results.tsv" % args.tag.replace("/", "_"))
    with tsv.open("w", encoding="utf-8") as fh:
        fh.write("seed\tticks\tend_state\tfinal_hash\tore\thost_rc\tdir\tnotes\n")
        for r in results:
            fh.write("%d\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n" % (
                r["seed"], r.get("ticks", ""), r.get("end_state", "").replace("\t", " "),
                r.get("final_hash", ""), r.get("ore", "").replace("\t", " "),
                r.get("host_rc"), r.get("dir", ""),
                "; ".join(r.get("notes", [])).replace("\t", " "),
            ))
    print("\n[batch] 汇总: %s" % tsv)
    if failures:
        print("[batch] %d 局未正常终局" % failures, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
