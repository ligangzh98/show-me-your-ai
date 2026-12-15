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

产物（默认 `out/analysis/<tag>_<seed>/`）：
    host.log / official0.log / official1.log / spectate.log
    match.ndjson                 权威指令日志（可回放）
    match.handshake.json         宿主落盘的握手元数据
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
import pathlib
import re
import shutil
import socket
import subprocess
import sys
import time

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


def terminate(p: subprocess.Popen | None) -> None:
    if p is None or p.poll() is not None:
        return
    p.terminate()
    try:
        p.wait(timeout=3)
    except subprocess.TimeoutExpired:
        p.kill()
        try:
            p.wait(timeout=2)
        except subprocess.TimeoutExpired:
            pass


def spawn(cmd: list[str], log_path: pathlib.Path):
    """启动子进程并把 stdout/stderr 落盘；返回 (进程, 文件句柄)。"""
    fh = log_path.open("w", encoding="utf-8")
    p = subprocess.Popen(cmd, stdout=fh, stderr=subprocess.STDOUT)
    return p, fh


def run_one(seed: int, args: argparse.Namespace, map_path: pathlib.Path,
            map_size: int) -> dict:
    tag = args.tag.replace("/", "_")
    d = args.out_dir / ("%s_%d" % (tag, seed))
    if d.exists():
        shutil.rmtree(d)
    d.mkdir(parents=True, exist_ok=True)
    log = d / "match.ndjson"
    meta = d / "match.handshake.json"
    port = free_port()
    if args.teams:
        teams_csv = args.teams
    elif args.mode == "ffa":
        teams_csv = ",".join(str(i) for i in range(args.players))
    else:
        teams_csv = "0," + ",".join(["1"] * (args.players - 1))
    host = spec = None
    bots: list[subprocess.Popen] = []
    handles = []
    result: dict = {"seed": seed, "dir": str(d), "host_rc": None,
                    "ticks": "", "final_hash": "", "end_state": "", "ore": "",
                    "notes": []}

    def spawn_tracked(cmd: list[str], name: str):
        p, fh = spawn(cmd, d / name)
        handles.append(fh)
        return p

    try:
        host = spawn_tracked(
            [
                str(BIN / "tcp_host"), "--listen", "127.0.0.1:%d" % port,
                "--seats", str(args.players), "--teams", teams_csv,
                "--seed", str(seed), "--ticks", str(args.ticks),
                "--log", str(log), "--map", str(map_path),
            ]
            + (["--speed", str(args.speed)] if args.speed > 0 else ["--fast"])
            + (["--stats"] if args.stats else []),
            "host.log",
        )

        # 宿主先落 meta 再 bind；等两件事都就绪再拉旁观与 Bot。
        deadline = time.time() + 20.0
        while time.time() < deadline:
            if meta.exists():
                break
            if host.poll() is not None:
                result["notes"].append("host exited before meta")
                return result
            time.sleep(0.02)
        if not meta.exists():
            result["notes"].append("meta timeout")
            return result
        if not wait_port("127.0.0.1", port, 10.0):
            result["notes"].append("port timeout")
            return result

        spec = spawn_tracked(
            [
                sys.executable, str(SPECTATE),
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
                cmd = [
                    sys.executable,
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
                    str(BIN / "official"),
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
        elif "none" in result["end_state"]:
            result["notes"].append("end_state none (ticks exhausted)")
        for p in bots:
            if p.returncode not in (0, None):
                result["notes"].append("bot rc=%r" % p.returncode)
        if spec is not None and spec.returncode not in (0, None):
            result["notes"].append("spectate rc=%r" % spec.returncode)
        return result
    finally:
        for p in bots + ([spec] if spec else []) + ([host] if host else []):
            terminate(p)
        for fh in handles:
            try:
                fh.close()
            except Exception:
                pass


def main() -> int:
    ap = argparse.ArgumentParser(
        description="并发无头对局（官方 AI / Python 示例）+ 旁观摘要记录",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=__doc__.split("用法示例：", 1)[-1],
    )
    ap.add_argument("--seeds", nargs="+", type=int, required=True, help="对局种子（每局一个）")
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
    ap.add_argument("--no-build", action="store_true", help="跳过 cargo build（假定已构建）")
    args = ap.parse_args()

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
        args.map = {
            2: "field_96",
            3: "arena_128_3p",
            4: "arena_128_4p",
            5: "arena_128_5p",
        }[args.players]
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
        if not (BIN / name).exists():
            print("[batch] 缺二进制 %s；先 cargo build --release --workspace" % (BIN / name),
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
            lambda s: run_one(s, args, map_path, map_size), args.seeds))

    print("\n===== 结果 =====")
    failures = 0
    for r in results:
        print("seed %d  host_rc=%r  ticks=%s" % (
            r["seed"], r["host_rc"], r["ticks"] or "?"))
        if r["end_state"]:
            print("   " + r["end_state"])
        if r["notes"]:
            print("   注意: " + "; ".join(r["notes"]))
        if r["host_rc"] != 0 or not r["end_state"] or "none" in r["end_state"]:
            failures += 1

    tsv = args.out_dir / ("%s_results.tsv" % args.tag.replace("/", "_"))
    with tsv.open("w", encoding="utf-8") as fh:
        fh.write("seed\tticks\tend_state\tfinal_hash\tore\thost_rc\tdir\tnotes\n")
        for r in results:
            fh.write("%d\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n" % (
                r["seed"], r["ticks"], r["end_state"].replace("\t", " "),
                r["final_hash"], r["ore"].replace("\t", " "),
                r["host_rc"], r["dir"], "; ".join(r["notes"]).replace("\t", " "),
            ))
    print("\n[batch] 汇总: %s" % tsv)
    if failures:
        print("[batch] %d 局未正常终局" % failures, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
