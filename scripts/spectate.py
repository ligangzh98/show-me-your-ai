#!/usr/bin/env python3
"""旁观记录器：以 Spectator 身份连入一局，按抽样把全场摘要写成 JSONL。

它不是游戏代码、不能发指令；只读上帝视角，用于批量对局后的行为/平衡分析。
通常由 `scripts/run_multi_matches.py` 自动拉起，也可单独连一局：

    python3 scripts/spectate.py \
        --addr 127.0.0.1:9000 \
        --meta out/analysis/batch_1/match.handshake.json \
        --out  out/analysis/batch_1/summary.jsonl \
        --stride 50 --map-size 96

`summary.jsonl` 每行（每 `--stride` tick 或终局时）：
    tick, funds{seat:金额}, power{seat:[供给,需求]}, counts{seat:{kind:数量}},
    buildings[[owner,kind,id,gx,gy,hp,constructing]], units[[owner,kind,id,gx,gy,hp]],
    ore_total, out_of_bounds[], end_state（仅终局行）
"""

from __future__ import annotations

import argparse
import json
import socket
import sys
import time

HS_FIELDS = (
    "engine_version", "ruleset_hash", "map_hash",
    "coord_scale", "hp_scale", "money_scale", "tick_hz", "slot", "role",
)

BUILDING_KINDS = {2, 3, 4, 6, 7}  # conyard/power/refinery/barracks/war_factory
UNIT_KINDS = {1, 5, 8, 9}        # mcv/miner/infantry/vehicle


def grid(raw: int, scale: int) -> int:
    return raw // scale


def connect(addr: str, timeout: float = 10.0) -> socket.socket:
    """连接宿主；宿主 meta 落盘与 bind 之间有小窗口，做重试。"""
    host, _, port_s = addr.rpartition(":")
    deadline = time.time() + timeout
    last: OSError | None = None
    while time.time() < deadline:
        try:
            return socket.create_connection((host or "127.0.0.1", int(port_s)), timeout=2.0)
        except OSError as e:
            last = e
            time.sleep(0.1)
    raise OSError("连接宿主失败: %s" % last)


def main() -> int:
    ap = argparse.ArgumentParser(description="旁观一局并记录全场摘要 JSONL")
    ap.add_argument("--addr", required=True, help="宿主 host:port")
    ap.add_argument("--meta", required=True, help="宿主落盘的 *.handshake.json")
    ap.add_argument("--out", required=True, help="输出 summary.jsonl")
    ap.add_argument("--slot", type=int, default=99, help="旁观席位号（须 >= seats）")
    ap.add_argument("--stride", type=int, default=50, help="采样间隔 tick")
    ap.add_argument("--map-size", type=int, default=96, help="越界检查用地图边长")
    ap.add_argument("--timeout", type=float, default=300.0, help="读帧超时秒数")
    args = ap.parse_args()

    with open(args.meta, encoding="utf-8") as fh:
        meta = json.load(fh)
    hs = dict(meta, slot=args.slot, role="Spectator")

    sock = connect(args.addr)
    sock.settimeout(args.timeout)
    f = sock.makefile("rw", encoding="utf-8", newline="\n")
    f.write(json.dumps(hs, separators=(",", ":")) + "\n")
    f.flush()

    reply_line = f.readline()
    if not reply_line:
        print("spectate: 宿主未回握手", file=sys.stderr)
        return 2
    reply = json.loads(reply_line)
    bad = [k for k in HS_FIELDS if reply.get(k) != hs.get(k)]
    if bad:
        print("spectate: 握手字段不符 %r" % bad, file=sys.stderr)
        return 2
    print("spectate: 握手通过（旁观 slot %d）" % args.slot, file=sys.stderr)

    scale = hs["coord_scale"]
    last_tick = -1
    end_seen = False
    # PF5：`ore` 每 20 tick 才全量下发一次，非全量帧是空列表；沿用最近一次全量值。
    ore_total = 0
    with open(args.out, "w", encoding="utf-8") as out:
        while True:
            line = f.readline()
            if not line:
                break
            try:
                obs = json.loads(line)
            except ValueError:
                continue
            tick = obs.get("tick", -1)
            if tick == last_tick:
                continue
            last_tick = tick
            # 矿量缓存须在抽样跳帧之前更新（首次全量帧可能落在非 stride 帧上）。
            ore = obs.get("ore")
            ore_tick = int(obs.get("ore_tick", 0))
            # 新宿主：仅 ore_tick == tick 的帧是全量；旧宿主无 ore_tick（恒 0，每帧都带 ore）。
            if ore is not None and (ore_tick == tick or ore_tick == 0):
                ore_total = sum(int(o.get("amount", 0)) for o in ore)
            end = obs.get("end_state")
            if tick % args.stride != 0 and end is None:
                continue
            entities = obs.get("entities", [])
            eco = {p: e for p, e in (obs.get("spectator_economy") or [])}
            counts: dict[str, dict[str, int]] = {}
            buildings = []
            units = []
            for e in entities:
                owner = e["owner"]
                kind = e["kind"]
                bucket = counts.setdefault(str(owner), {})
                bucket[str(kind)] = bucket.get(str(kind), 0) + 1
                gx = grid(e["pos_x"], scale)
                gy = grid(e["pos_y"], scale)
                rec = [owner, kind, e["id"], gx, gy, e["hp"]]
                if kind in BUILDING_KINDS:
                    rec.append(1 if e.get("constructing") else 0)
                    buildings.append(rec)
                elif kind in UNIT_KINDS:
                    units.append(rec)
            row = {
                "tick": tick,
                "funds": {str(p): eco[p]["funds"] for p in eco},
                "power": {
                    str(p): [eco[p]["power_supply"], eco[p]["power_demand"]]
                    for p in eco
                },
                "counts": counts,
                "buildings": buildings,
                "units": units,
                "ore_total": ore_total,
                "out_of_bounds": [
                    [e["owner"], e["kind"], e["id"],
                     grid(e["pos_x"], scale), grid(e["pos_y"], scale)]
                    for e in entities
                    if not (0 <= grid(e["pos_x"], scale) < args.map_size
                            and 0 <= grid(e["pos_y"], scale) < args.map_size)
                ],
            }
            if end is not None:
                row["end_state"] = end
                end_seen = True
            out.write(json.dumps(row, separators=(",", ":")) + "\n")
            if end_seen:
                break
    f.close()
    sock.close()
    print("spectate: 结束 tick=%d end=%s" % (last_tick, end_seen), file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
