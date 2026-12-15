#!/usr/bin/env python3
"""脚本共用的平台适配。只用标准库。"""

from __future__ import annotations

import os
import subprocess
import sys
import time

EXE = ".exe" if os.name == "nt" else ""


def exe(name: str) -> str:
    return name + EXE


def python_cmd() -> list[str]:
    """启动子 Python 进程时用当前解释器，避免 Windows 上 python3 是应用商店占位符。"""
    return [sys.executable]


def child_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    env = {**os.environ, "PYTHONUTF8": "1", "PYTHONIOENCODING": "utf-8"}
    if extra:
        env.update(extra)
    return env


def spawn(cmd: list[str], **kw):
    """启动子进程：统一注入 UTF-8 环境；text 模式强制 utf-8/replace 解码。"""
    env = dict(os.environ)
    env.update(kw.pop("env", None) or {})
    env.update({"PYTHONUTF8": "1", "PYTHONIOENCODING": "utf-8"})
    kw["env"] = env
    if kw.get("text"):
        kw.setdefault("encoding", "utf-8")
        kw.setdefault("errors", "replace")
    return subprocess.Popen(cmd, **kw)


def reap(procs) -> None:
    """清理全部子进程：先 terminate，超时再 kill；对已退出进程幂等。"""
    alive = [p for p in procs if p is not None and p.poll() is None]
    for p in alive:
        try:
            p.terminate()
        except Exception:
            pass
    for p in procs:
        if p is None:
            continue
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            try:
                p.kill()
            except Exception:
                pass
            try:
                p.wait(timeout=2)
            except subprocess.TimeoutExpired:
                pass
        except Exception:
            pass


def parse_listening(line: str) -> int | None:
    """解析宿主首行 `LISTENING 127.0.0.1:<port>`；不匹配返回 None。"""
    s = line.strip()
    if not s.startswith("LISTENING "):
        return None
    rest = s[len("LISTENING "):]
    host, sep, port_s = rest.rpartition(":")
    if not sep or not host:
        return None
    try:
        port = int(port_s)
    except ValueError:
        return None
    if not (1 <= port <= 65535):
        return None
    return port


def _selftest() -> int:
    # 1. exe 后缀
    assert (exe("x").endswith(".exe") if os.name == "nt" else exe("x") == "x")
    # 2. spawn 读中文
    p = spawn(python_cmd() + ["-c", "print('中文')"], stdout=subprocess.PIPE, text=True)
    out, _ = p.communicate(timeout=10)
    assert p.returncode == 0, p.returncode
    assert out.strip() == "中文", repr(out)
    # 3. 非法字节不抛 UnicodeDecodeError
    p = spawn(
        python_cmd() + ["-c", "import sys; sys.stdout.buffer.write(b'\\xff\\xfe\\n')"],
        stdout=subprocess.PIPE,
        text=True,
    )
    out, _ = p.communicate(timeout=10)
    assert "\ufffd" in out, repr(out)
    # 4. reap 清理存活进程
    p = spawn(python_cmd() + ["-c", "import time; time.sleep(30)"])
    t0 = time.time()
    reap([p])
    assert p.poll() is not None, "reap 后进程仍存活"
    assert time.time() - t0 < 4.0
    # 5. reap 对已退出进程幂等
    p = spawn(python_cmd() + ["-c", "pass"])
    p.wait(timeout=10)
    reap([p])
    # 6. 端口解析
    assert parse_listening("LISTENING 127.0.0.1:5") == 5
    assert parse_listening("[host] tick 200") is None
    assert parse_listening("LISTENING abc") is None
    print("_platform selftest OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(_selftest())
