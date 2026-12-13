"""等轴几何（2:1 菱形）与像素图元（规格见 docs/art/style-bible.md §1）。

只依赖 Pillow。所有坐标走整数，避免半像素抖动（90 年代硬边观感）。

核心约定：
- 1 格 = 64×32 菱形；`iso(gx, gy) = ((gx-gy)*32, (gx+gy)*16)`。
- 屏幕 y 随 `gx+gy` 增长 → **前角 = (gx+fw, gy+fh)**，可见的两个墙面是
  `x = gx+fw`（右墙）与 `y = gy+fh`（左墙）。
- 光源固定左上：顶面最亮、左墙中、右墙暗（三阶）。
- 锚点 = 占地矩形底顶点（绘制时用 `origin` 对齐）。
"""

from __future__ import annotations

from dataclasses import dataclass

from PIL import Image, ImageDraw

TILE_W = 64
TILE_H = 32
HW = TILE_W // 2  # 32
HH = TILE_H // 2  # 16

Outline = tuple[int, int, int]


@dataclass(frozen=True)
class Colors:
    """一个材质的三阶明暗 + 描边色。"""

    top: tuple[int, int, int]
    left: tuple[int, int, int]
    right: tuple[int, int, int]
    outline: Outline = (20, 23, 26)


def iso(gx: float, gy: float, origin: tuple[int, int] = (0, 0), lift: int = 0) -> tuple[int, int]:
    """格坐标 → 屏幕像素（origin 为世界原点在画布上的位置；lift 为向上抬升像素）。"""
    sx = origin[0] + (gx - gy) * HW
    sy = origin[1] + (gx + gy) * HH - lift
    return (int(round(sx)), int(round(sy)))


def _poly(draw: ImageDraw.ImageDraw, pts: list[tuple[int, int]], fill, outline=None, width: int = 1) -> None:
    draw.polygon(pts, fill=fill, outline=outline, width=width)


def ground_tile(draw: ImageDraw.ImageDraw, origin: tuple[int, int], gx: int, gy: int, color) -> None:
    """单个菱形地面格。"""
    p = [iso(gx, gy, origin), iso(gx + 1, gy, origin), iso(gx + 1, gy + 1, origin), iso(gx, gy + 1, origin)]
    _poly(draw, p, color)


def box(
    draw: ImageDraw.ImageDraw,
    origin: tuple[int, int],
    gx: float,
    gy: float,
    fw: float,
    fh: float,
    height: int,
    colors: Colors,
) -> None:
    """等轴立方体：顶面菱形 + 两个可见墙面（含 1px 描边）。

    `height` 是**屏幕像素**高度（不是格数）——建筑层高按下表：
    1 层 ≈ 16px，参考风格圣经 §1。
    """
    a = iso(gx, gy, origin)              # 后角
    b = iso(gx + fw, gy, origin)         # 右角
    c = iso(gx + fw, gy + fh, origin)    # 前角
    d = iso(gx, gy + fh, origin)         # 左角

    # 顶面
    _poly(draw, [a, b, c, d], colors.top, colors.outline)
    # 右墙（x = gx+fw）
    _poly(draw, [b, c, (c[0], c[1] + height), (b[0], b[1] + height)], colors.right, colors.outline)
    # 左墙（y = gy+fh）
    _poly(draw, [d, c, (c[0], c[1] + height), (d[0], d[1] + height)], colors.left, colors.outline)


def roof_patch(
    draw: ImageDraw.ImageDraw,
    origin: tuple[int, int],
    gx: float,
    gy: float,
    fw: float,
    fh: float,
    lift: int,
    color,
    outline: Outline | None = None,
) -> None:
    """顶面上的小菱形色块（通风口/天窗/涂装）。`lift` = 距地面像素高。"""
    pts = [
        iso(gx, gy, origin, lift),
        iso(gx + fw, gy, origin, lift),
        iso(gx + fw, gy + fh, origin, lift),
        iso(gx, gy + fh, origin, lift),
    ]
    _poly(draw, pts, color, outline)


def antenna(
    draw: ImageDraw.ImageDraw,
    origin: tuple[int, int],
    gx: float,
    gy: float,
    height: int,
    color,
    flag: bool = False,
) -> None:
    """天线 / 旗杆（竖线 + 可选小旗）。"""
    x, y = iso(gx, gy, origin, height)
    draw.line([(x, y), (x, y - 18)], fill=color, width=1)
    if flag:
        draw.rectangle([x, y - 18, x + 9, y - 13], fill=color, outline=(20, 23, 26))


def wall_windows(
    draw: ImageDraw.ImageDraw,
    origin: tuple[int, int],
    gx: float,
    gy: float,
    fw: float,
    fh: float,
    height: int,
    color,
    count: int = 3,
) -> None:
    """右墙上的窗（小平行四边形），让建筑"有细节"。"""
    x0, y0 = iso(gx + fw, gy, origin)
    x1, y1 = iso(gx + fw, gy + fh, origin)
    for i in range(count):
        t = (i + 1) / (count + 1)
        px = int(x0 + (x1 - x0) * t)
        py = int(y0 + (y1 - y0) * t) + height // 2
        draw.polygon(
            [(px, py), (px + 5, py - 2), (px + 5, py + 3), (px, py + 5)],
            fill=color,
        )


def new_canvas(w: int, h: int, bg=(0, 0, 0, 0)) -> tuple[Image.Image, ImageDraw.ImageDraw]:
    img = Image.new("RGBA", (w, h), bg)
    return img, ImageDraw.Draw(img)
