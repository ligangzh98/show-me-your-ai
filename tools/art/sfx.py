"""程序化音效（无外部素材）：爆炸 / 枪声 / 建造循环 / UI 点击 / 采矿。

跑法：
    python3 -m tools.art.sfx
产出：
    assets/audio/sfx/{boom,shot,build,click,harvest}.wav   （16-bit 单声道 44.1k）

为什么程序化：音效素材要么有版权、要么风格不统一。这里用噪声包络 + 扫频 +
低通近似，做「90 年代 RTS 的粗粝感」占位；以后有 CC0 素材可原位替换，
文件名与调用点不变。
"""

from __future__ import annotations

import math
import struct
import wave

import numpy as np

SR = 44100


def _write(path: str, x: np.ndarray) -> None:
    x = np.clip(x, -1.0, 1.0)
    pcm = (x * 32767.0).astype("<i2")
    with wave.open(path, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(SR)
        w.writeframes(pcm.tobytes())
    print(f"wrote {path}  {len(x) / SR:.2f}s")


def _env(n: int, attack: float, decay: float) -> np.ndarray:
    t = np.arange(n) / SR
    a = np.clip(t / max(attack, 1e-4), 0.0, 1.0)
    d = np.exp(-t / max(decay, 1e-4))
    return a * d


def boom(dur: float = 0.9) -> np.ndarray:
    n = int(SR * dur)
    rng = np.random.default_rng(7)
    noise = rng.standard_normal(n)
    # 低频冲击 + 噪声，简单一阶低通近似
    lp = np.zeros(n)
    a = 0.12
    prev = 0.0
    for i in range(n):
        prev = prev + a * (noise[i] - prev)
        lp[i] = prev
    thump = np.sin(2 * math.pi * 55 * np.arange(n) / SR) * np.exp(-np.arange(n) / SR / 0.18)
    x = (lp * 2.2 + thump * 0.9) * _env(n, 0.004, 0.28)
    return x * 0.85


def shot(dur: float = 0.12) -> np.ndarray:
    n = int(SR * dur)
    rng = np.random.default_rng(3)
    noise = rng.standard_normal(n)
    hp = np.diff(np.concatenate([[0.0], noise]))  # 高通：脆
    click = np.sin(2 * math.pi * 1200 * np.arange(n) / SR) * np.exp(-np.arange(n) / SR / 0.01)
    x = (hp * 0.35 + click * 0.5) * _env(n, 0.001, 0.05)
    return x * 0.7


def build(dur: float = 1.6) -> np.ndarray:
    n = int(SR * dur)
    t = np.arange(n) / SR
    # 电钻/焊接：锯齿 + 抖动
    base = 2 * math.pi * (180 + 40 * np.sin(2 * math.pi * 3 * t)) * t
    saw = 2.0 * ((base / (2 * math.pi)) % 1.0) - 1.0
    am = 0.5 + 0.5 * np.sin(2 * math.pi * 9 * t)
    x = saw * am * _env(n, 0.05, 1.2)
    return x * 0.25


def click(dur: float = 0.05) -> np.ndarray:
    n = int(SR * dur)
    t = np.arange(n) / SR
    x = np.sin(2 * math.pi * 1500 * t) * np.exp(-t / 0.008)
    return x * 0.4


def harvest(dur: float = 0.35) -> np.ndarray:
    n = int(SR * dur)
    rng = np.random.default_rng(11)
    metal = np.sin(2 * math.pi * 2400 * np.arange(n) / SR) * np.exp(-np.arange(n) / SR / 0.05)
    noise = rng.standard_normal(n) * 0.2
    x = (metal * 0.3 + noise) * _env(n, 0.002, 0.12)
    return x * 0.35


def main() -> None:
    import os

    os.makedirs("assets/audio/sfx", exist_ok=True)
    _write("assets/audio/sfx/boom.wav", boom())
    _write("assets/audio/sfx/shot.wav", shot())
    _write("assets/audio/sfx/build.wav", build())
    _write("assets/audio/sfx/click.wav", click())
    _write("assets/audio/sfx/harvest.wav", harvest())


if __name__ == "__main__":
    main()
