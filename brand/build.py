#!/usr/bin/env python3
"""Builds every Usta brand file from the numbers below.

    python3 brand/build.py        (needs rsvg-convert and iconutil)
"""
import os, shutil, subprocess

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)

INK, SIGNAL, COAL, STEEL, EDGE, DIM = "#EDEBE4", "#FFC400", "#111110", "#1F1F1D", "#30302C", "#A3A198"

def rects(rs, fill, dx=0.0, dy=0.0, k=1.0):
    return "".join(
        f'<rect x="{dx + x * k:g}" y="{dy + y * k:g}" width="{w * k:g}" height="{h * k:g}" fill="{fill}"/>'
        for x, y, w, h in rs)

# The mark: the original isometric U (two folded panes on a diamond base),
# redrawn clean and symmetric. Gemini made the cleaned-up picture; these are
# its corners, traced, mirrored about the middle and fitted to a 64 grid.
def _fit(shapes):
    xs = [x for _, pts in shapes for x, _ in pts]; ys = [y for _, pts in shapes for _, y in pts]
    k = 58 / max(max(xs) - min(xs), max(ys) - min(ys))
    ox = 32 - (min(xs) + max(xs)) / 2 * k; oy = 32 - (min(ys) + max(ys)) / 2 * k
    return [(n, [(round(x * k + ox, 3), round(y * k + oy, 3)) for x, y in pts]) for n, pts in shapes]

def _mirror(pts):
    return [(1457 - x, y) for x, y in pts]

_SLIVER = [(461, 239), (516, 268), (516, 553), (461, 521)]
_PANE = [(515, 174), (661, 260), (661, 500), (580, 545), (580, 300), (515, 265)]
MARK = _fit([
    ("left", _SLIVER), ("left", _PANE),
    ("right", _mirror(_SLIVER)), ("right", _mirror(_PANE)),
    ("baseL", [(542, 573), (661, 506), (728.5, 546), (728.5, 684)]),
    ("baseR", [(728.5, 546), (796, 506), (915, 573), (728.5, 684)]),
])

# Colour per part: (top, bottom).
ORIGINAL = {"left": ("#2FF3DD", "#3FA6FF"), "right": ("#FF5F9E", "#C44DFF"),
            "baseL": ("#5560F0", "#7C4AE2"), "baseR": ("#B650FF", "#9A45F0")}
WORKSHOP = {"left": ("#F4F2EC", "#CFCCC2"), "right": ("#F4F2EC", "#CFCCC2"),
            "baseL": ("#FFC400", "#F0B400"), "baseR": ("#E0A600", "#D09A00")}

_uid = [0]
def mark(colors=ORIGINAL, block=None, dx=0.0, dy=0.0, k=1.0):
    """`colors` is a palette, or one colour string for a flat mark."""
    out, defs = "", ""
    _uid[0] += 1
    for name, pts in MARK:
        d = " ".join(f"{dx + x * k:.2f},{dy + y * k:.2f}" for x, y in pts)
        if isinstance(colors, str):
            fill = colors
        else:
            gid = f"g{_uid[0]}{name}"
            if gid not in defs:
                top, bottom = colors[name]
                defs += (f'<linearGradient id="{gid}" x1="0" y1="0" x2="0" y2="1">'
                         f'<stop offset="0" stop-color="{top}"/><stop offset="1" stop-color="{bottom}"/></linearGradient>')
            fill = f"url(#{gid})"
        out += f'<polygon points="{d}" fill="{fill}"/>'
    return (f"<defs>{defs}</defs>" if defs else "") + out

# The wordmark: letters cut from the same bar as the mark. 34 wide, 40 tall.
LETTERS = {
    "U": [(0, 0, 10, 40), (24, 0, 10, 40), (0, 30, 34, 10)],
    "S": [(0, 0, 34, 10), (0, 0, 10, 25), (0, 15, 34, 10), (24, 15, 10, 25), (0, 30, 34, 10)],
    "T": [(0, 0, 34, 10), (12, 0, 10, 40)],
    "A": [(0, 0, 34, 10), (0, 0, 10, 40), (24, 0, 10, 40), (0, 18, 34, 8)],
}

def word(fill=INK, dx=0.0, dy=0.0, k=1.0, gap=12):
    out, x = "", 0
    for ch in "USTA":
        out += rects(LETTERS[ch], fill, dx + x * k, dy, k)
        x += 34 + gap
    return out

WORD_W = 4 * 34 + 3 * 12

def svg(w, h, body):
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}" height="{h}">{body}</svg>\n'

def write(name, text):
    with open(os.path.join(HERE, name), "w") as f:
        f.write(text)

def png(src, dst, size=None, width=None):
    args = ["rsvg-convert", os.path.join(HERE, src), "-o", dst]
    if size: args += ["-w", str(size), "-h", str(size)]
    if width: args += ["-w", str(width)]
    subprocess.run(args, check=True)

def text(x, y, s, size, fill=INK, weight=700, mono=False, anchor="start", spacing=0):
    fam = "Menlo, monospace" if mono else "Helvetica Neue, Helvetica, Arial, sans-serif"
    return (f'<text x="{x}" y="{y}" font-family="{fam}" font-size="{size}" font-weight="{weight}" '
            f'fill="{fill}" text-anchor="{anchor}" letter-spacing="{spacing}">{s}</text>')

def app_icon():
    # macOS icon grid: an 824 body in a 1024 square, corner radius 185.
    k = 824 * 0.74 / 64
    off = 100 + (824 - 64 * k) / 2
    return svg(1024, 1024,
        f'<rect x="100" y="100" width="824" height="824" rx="185" fill="{COAL}"/>'
        f'<rect x="103" y="103" width="818" height="818" rx="182" fill="none" stroke="{EDGE}" stroke-width="6"/>'
        + mark(dx=off, dy=off, k=k))

def card(w, h, title, sub):
    k = h / 630
    grid = "".join(f'<rect x="{x}" y="0" width="1" height="{h}" fill="{STEEL}"/>' for x in range(0, w, int(80 * k)))
    grid += "".join(f'<rect x="0" y="{y}" width="{w}" height="1" fill="{STEEL}"/>' for y in range(0, h, int(80 * k)))
    m = 2.6 * k
    return svg(w, h,
        f'<rect width="{w}" height="{h}" fill="{COAL}"/>' + grid
        + mark(dx=80 * k, dy=80 * k, k=m)
        + word(dx=80 * k + 64 * m + 36 * k, dy=80 * k + 10 * m, k=m * 44 / 40 * 0.9)
        + f'<rect x="{80 * k}" y="{300 * k}" width="{w - 160 * k}" height="{4 * k}" fill="{SIGNAL}"/>'
        + text(80 * k, 392 * k, title, 54 * k, weight=800)
        + text(80 * k, 452 * k, sub, 26 * k, fill=DIM, weight=400)
        + text(80 * k, h - 70 * k, "OPEN SOURCE · MACOS · GITHUB.COM/DANIALZA/USTA", 18 * k, fill=DIM, mono=True, spacing=2 * k))

def main():
    write("logo-mark.svg", svg(64, 64, mark()))
    write("logo-mono.svg", svg(64, 64, mark("currentColor")))
    write("logo.svg", app_icon())
    write("logo-mark-workshop.svg", svg(64, 64, mark(WORKSHOP)))
    write("logo-lockup.svg", svg(64 + 22 + WORD_W * 1.1 + 10, 64,
          mark() + word(dx=64 + 22, dy=10, k=1.1)))
    write("og-card.svg", card(1200, 630, "Your AI engineering team. Not an assistant.",
          "Most AI dev tools give you one helper. Usta gives you a team that talks to itself."))
    write("repo-cover.svg", card(1280, 640, "Your AI engineering team. Not an assistant.",
          "Most AI dev tools give you one helper. Usta gives you a team that talks to itself."))

    os.makedirs(os.path.join(HERE, "png"), exist_ok=True)
    for s in (16, 32, 64, 128, 256, 512, 1024):
        png("logo.svg", os.path.join(HERE, "png", f"icon-{s}.png"), size=s)
    png("logo-lockup.svg", os.path.join(HERE, "png", "logo-lockup-720.png"), width=720)
    png("logo.svg", os.path.join(HERE, "usta-icon.png"), size=1024)
    png("logo-mark.svg", os.path.join(HERE, "usta-logo.png"), size=512)
    png("og-card.svg", os.path.join(HERE, "og-card.png"), width=1200)
    png("repo-cover.svg", os.path.join(HERE, "repo-cover.png"), width=1280)

    iconset = os.path.join(HERE, "Usta.iconset")
    shutil.rmtree(iconset, ignore_errors=True)
    os.makedirs(iconset)
    for s in (16, 32, 128, 256, 512):
        png("logo.svg", os.path.join(iconset, f"icon_{s}x{s}.png"), size=s)
        png("logo.svg", os.path.join(iconset, f"icon_{s}x{s}@2x.png"), size=s * 2)
    subprocess.run(["iconutil", "-c", "icns", iconset, "-o", os.path.join(HERE, "Usta.icns")], check=True)

    # The app carries the mark for places that want a picture file.
    res = os.path.join(ROOT, "apps", "mac", "Sources", "UstaMac", "Resources")
    shutil.copy(os.path.join(HERE, "usta-logo.png"), os.path.join(res, "usta-logo.png"))
    print("brand files built")

if __name__ == "__main__":
    main()
