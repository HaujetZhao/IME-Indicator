# 给 GUI 截图加圆角与悬浮阴影，输出透明背景 PNG。
#
# 用法（在仓库根目录）：
#   uv run --with pillow python tools/gui_screenshot_shadow.py assets/GUI.png
#   uv run --with pillow python tools/gui_screenshot_shadow.py 输入.png -o 输出.png --style c
#
# A 用于 README 的 GUI 界面截图，C 用于较小的 demo 图；参数在 STYLES 里调整。

import argparse
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

# 样式名 -> 圆角、留白、阴影层 (不透明度, 模糊半径, 下移像素)、描边不透明度
STYLES = {
    "a": dict(radius=10, pad=72, shadows=[(90, 26, 12), (22, 44, 2)], border_alpha=0),
    "c": dict(radius=10, pad=44, shadows=[(50, 18, 8)], border_alpha=22),
}


def build(src: Image.Image, *, radius: int, pad: int, shadows: list, border_alpha: int) -> Image.Image:
    w, h = src.size
    W, H = w + pad * 2, h + pad * 2

    mask = Image.new("L", (w, h), 0)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, w - 1, h - 1), radius=radius, fill=255)

    canvas = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    for alpha, blur, dy in shadows:
        shadow = Image.new("RGBA", (W, H), (0, 0, 0, 0))
        shadow.paste((0, 0, 0, alpha), (pad, pad + dy), mask)
        canvas = Image.alpha_composite(canvas, shadow.filter(ImageFilter.GaussianBlur(blur)))

    layer = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    layer.paste(src, (pad, pad), mask)
    canvas = Image.alpha_composite(canvas, layer)

    if border_alpha:
        border = Image.new("RGBA", (w, h), (0, 0, 0, 0))
        ImageDraw.Draw(border).rounded_rectangle(
            (0, 0, w - 1, h - 1), radius=radius, outline=(0, 0, 0, border_alpha), width=1
        )
        bl = Image.new("RGBA", (W, H), (0, 0, 0, 0))
        bl.paste(border, (pad, pad), border)
        canvas = Image.alpha_composite(canvas, bl)

    return canvas


def main() -> None:
    parser = argparse.ArgumentParser(description="给 GUI 截图加圆角与悬浮阴影")
    parser.add_argument("src", type=Path)
    parser.add_argument("-o", "--output", type=Path, help="默认原地覆盖")
    parser.add_argument("--style", choices=sorted(STYLES), default="a", help="阴影样式（默认 a）")
    args = parser.parse_args()

    output = args.output or args.src
    build(Image.open(args.src).convert("RGBA"), **STYLES[args.style]).save(output)
    print(f"已保存 {output}")


if __name__ == "__main__":
    main()
