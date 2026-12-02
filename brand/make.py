"""Write the Geese logo files from the drawing below.

python brand/make.py            report which files are out of date
python brand/make.py --write    write them

The drawing is two geese in flight, reaching for each other with a wing the
way the two hands reach in the Sistine Chapel. Each goose is one body outline
and two wings, and a wing is built feather by feather: the inner feathers
overlap into a scalloped edge and the long outer ones splay like fingers.

The colors are FastATP's Gander palette. The name is Space Grotesk Bold, kept
as outlines in wordmark.json so no page needs the font. Standard library only.
"""

import json
import math
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent

ORANGE = "#ff9a3d"  # FastATP's --color-mark, the same on a dark page and a light one
THEMES = {
    # the page a file sits on: text, a raised surface and its border
    "dark": {"text": "#eceef0", "raised": "#20242a", "border": "#333a42"},
    "light": {"text": "#15181b", "raised": "#eceef0", "border": "#cdd2d8"},
}

Point = tuple  # (x, y) or (x, y, "c") for a corner


def outline(points: list[Point], tension: float = 0.5) -> str:
    """A closed, smooth path through the points; a point marked "c" is a corner."""
    n = len(points)
    xy = [(p[0], p[1]) for p in points]
    corner = [len(p) > 2 for p in points]
    t = tension / 3
    d = f"M{xy[0][0]:.1f} {xy[0][1]:.1f}"
    for i in range(n):
        p0, p1, p2, p3 = xy[i - 1], xy[i], xy[(i + 1) % n], xy[(i + 2) % n]
        c1 = (p1[0] + (p2[0] - p0[0]) * t, p1[1] + (p2[1] - p0[1]) * t)
        c2 = (p2[0] - (p3[0] - p1[0]) * t, p2[1] - (p3[1] - p1[1]) * t)
        if corner[i]:
            c1 = (p1[0] + (p2[0] - p1[0]) / 3, p1[1] + (p2[1] - p1[1]) / 3)
        if corner[(i + 1) % n]:
            c2 = (p2[0] - (p2[0] - p1[0]) / 3, p2[1] - (p2[1] - p1[1]) / 3)
        d += f"C{c1[0]:.1f} {c1[1]:.1f} {c2[0]:.1f} {c2[1]:.1f} {p2[0]:.1f} {p2[1]:.1f}"
    return d + "Z"


def turn(p: tuple[float, float], degrees: float) -> tuple[float, float]:
    r = math.radians(degrees)
    return (p[0] * math.cos(r) - p[1] * math.sin(r), p[0] * math.sin(r) + p[1] * math.cos(r))


# The body, facing right, in a box about 330 wide: bill, head, the neck
# stretched out, the body, the tail, and the feet trailing under the tail.
C = "c"
BODY = [
    (329, 90), (331, 94), (327, 98), (319, 98), (308, 98.5), (296, 102), (282, 105),
    (266, 108), (248, 111), (228, 116), (208, 124), (186, 132), (160, 138), (130, 139),
    (102, 134), (78, 126), (58, 120), (36, 124), (14, 128, C), (8, 124, C), (20, 116),
    (4, 114, C), (22, 108, C), (-2, 100, C), (6, 96), (34, 97), (62, 96), (88, 94),
    (112, 90), (140, 86), (170, 83), (198, 84), (222, 87), (248, 87), (264, 84),
    (270, 77), (280, 72), (292, 72), (301, 76), (308, 82), (319, 87),
]  # fmt: skip
CENTER = (165, 110)  # the point a goose is placed, tilted and scaled about
SHOULDER_UP, SHOULDER_DOWN = (172, 94), (168, 112)  # where a raised and a lowered wing join


def feather(base, angle, length, width):
    """One feather as a blade from its base, and the point its tip reaches."""
    r = math.radians(angle)
    d, n = (math.cos(r), math.sin(r)), (-math.sin(r), math.cos(r))

    def at(t, s):
        return (base[0] + d[0] * length * t + n[0] * width * s,
                base[1] + d[1] * length * t + n[1] * width * s)  # fmt: skip

    blade = [(-0.05, -0.36), (0.35, -0.5), (0.7, -0.46), (0.9, -0.3), (0.985, -0.1),
             (0.985, 0.1), (0.9, 0.3), (0.7, 0.46), (0.35, 0.5), (-0.05, 0.36)]  # fmt: skip
    return outline([at(t, s) for t, s in blade]), at(1, 0)


def wing(scale=1.0, droop=0.0, point=0.0):
    """A wing with its shoulder at the origin, the arm along +x, feathers trailing to +y.

    droop turns the outer feathers back, like a limp hand; point lengthens the
    leading ones, like a pointing finger. Returns the paths and the leading tip.
    """
    k = scale
    arm_len, hand_len = 92 * k, 120 * k
    arm = [
        (-26 * k, -4 * k, C), (-6 * k, -14 * k), (0.45 * arm_len, -20 * k),
        (0.85 * arm_len, -17 * k), (arm_len + 0.3 * hand_len, -8 * k),
        (arm_len + 0.58 * hand_len, 3 * k), (arm_len + 0.3 * hand_len, 18 * k),
        (arm_len, 30 * k), (0.5 * arm_len, 40 * k), (0, 46 * k), (-30 * k, 44 * k, C),
    ]  # fmt: skip
    paths = [outline(arm)]
    for i in range(15):  # the inner feathers: tight, a scalloped trailing edge
        t = i / 14
        base = (-22 * k + t * (arm_len + 22 * k), 22 * k - 6 * k * t)
        paths.append(feather(base, 106 - 26 * t, (84 - 4 * t) * k, 30 * k)[0])
    lengths = [96, 108, 119, 128, 134, 137, 136, 131, 122, 110]
    tip = (0.0, 0.0)
    for i, length in enumerate(lengths):  # the outer feathers: long and splayed, the fingers
        t = i / (len(lengths) - 1)
        base = (arm_len + t * 0.56 * hand_len, 16 * k - 13 * k * t)
        angle = 74 - (74 - 8) * t**0.9 + droop
        path, tip = feather(base, angle, length * k * (1 + point * t**6), (18 - 5 * t) * k)
        paths.append(path)
    return paths, tip


class Goose:
    """A goose in flight. near and far are its two wings' angles in degrees:
    0 is straight ahead, negative is raised. face is 1 for right, -1 for left."""

    def __init__(self, near, far, tilt=0.0, face=1, droop=0.0, point=0.0):
        self.near, self.far, self.tilt, self.face = near, far, tilt, face
        self.near_paths, self.near_tip = wing(droop=droop, point=point)
        self.far_paths, _ = wing(scale=0.94)

    @staticmethod
    def _joint(angle):
        # a raised wing is mirrored so its feathers still trail toward the tail
        return (SHOULDER_UP, -1) if angle < 0 else (SHOULDER_DOWN, 1)

    def tip(self):
        """Where the near wing's leading feather ends, measured from the goose's center."""
        shoulder, flip = self._joint(self.near)
        x, y = turn((self.near_tip[0], self.near_tip[1] * flip), self.near)
        x, y = (x + shoulder[0] - CENTER[0]) * self.face, y + shoulder[1] - CENTER[1]
        return turn((x, y), self.tilt * self.face)

    def svg(self, fill, cx, cy):
        def one(paths, angle, dx=0):
            shoulder, flip = self._joint(angle)
            body = "".join(f'<path d="{p}"/>' for p in paths)
            return (f'<g transform="translate({shoulder[0] + dx} {shoulder[1]}) '
                    f'rotate({angle}) scale(1 {flip})">{body}</g>')  # fmt: skip

        return (
            f'<g fill="{fill}" transform="translate({cx:.1f} {cy:.1f}) '
            f"rotate({self.tilt * self.face}) scale({self.face} 1) "
            f'translate({-CENTER[0]} {-CENTER[1]})">'
            f'{one(self.far_paths, self.far, 14)}<path d="{outline(BODY)}"/>'
            f"{one(self.near_paths, self.near)}</g>"
        )


# The mark: the lower goose reaches up, like Adam; the upper goose, in orange,
# arrives from the right and reaches down with a pointing feather.
MARK_BOX = (0, -50, 800, 540)
LOWER = Goose(-34, -62, tilt=-8, droop=8)
UPPER = Goose(34, 62, tilt=4, face=-1, point=0.22)
LOWER_AT = (190, 430)
GAP = (10, -8)  # from the lower goose's wingtip to the upper goose's


def mark(text_color: str) -> str:
    lower_tip, upper_tip = LOWER.tip(), UPPER.tip()
    x = LOWER_AT[0] + lower_tip[0] + GAP[0] - upper_tip[0]
    y = LOWER_AT[1] + lower_tip[1] + GAP[1] - upper_tip[1]
    return LOWER.svg(text_color, *LOWER_AT) + UPPER.svg(ORANGE, x, y)


def document(note: str, box, body: str, label: str = "Geese") -> str:
    view = " ".join(f"{v:g}" for v in box)
    return (
        f"<!-- {note}. Written by brand/make.py -->\n"
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{view}" role="img" '
        f'aria-label="{label}">\n  {body}\n</svg>\n'
    )


def lockup(text_color: str) -> tuple:
    """The mark beside the name, the name as outlines so no font is needed."""
    word = json.loads((HERE / "wordmark.json").read_text())
    x0, y0, w, h = MARK_BOX
    height, cap = 100, 46
    k = height / h
    letters = cap / word["capHeight"]
    left = w * k + 22
    body = (
        f'<g transform="scale({k:.4f}) translate({-x0} {-y0})">{mark(text_color)}</g>\n  '
        f'<path fill="{text_color}" transform="translate({left:.1f} {(height - cap) / 2:.1f}) '
        f'scale({letters:.5f})" d="{word["path"]}"/>'
    )
    return (0, 0, round(left + word["width"] * letters), height), body


def roundel(theme: dict) -> str:
    """The mark in a circle, for an avatar."""
    x0, y0, w, h = MARK_BOX
    k = 156 / w
    return (
        f'<circle cx="100" cy="100" r="99" fill="{theme["raised"]}" '
        f'stroke="{theme["border"]}" stroke-width="2"/>\n  '
        f'<g transform="translate({100 - (x0 + w / 2) * k:.1f} {100 - (y0 + h / 2) * k:.1f}) '
        f'scale({k:.4f})">{mark(theme["text"])}</g>'
    )


# A head for the browser tab, facing right, the neck rising from the lower left.
HEAD = [
    (169, 57), (171, 61), (167, 65), (159, 65.5), (148, 66), (139, 69), (132, 75),
    (124, 86), (114, 100), (100, 117), (82, 135), (60, 153), (36, 171), (10, 188),
    (-16, 205), (-44, 222, C), (-62, 202, C), (-30, 186), (0, 168), (26, 151),
    (52, 130), (74, 108), (90, 86), (100, 66), (105, 50), (110, 42), (120, 37),
    (132, 38), (142, 43), (149, 50), (160, 54),
]  # fmt: skip
FAVICON_BOX = (58, 22, 120, 120)


def favicon() -> str:
    """One goose's head, in the orange."""
    return f'<path fill="{ORANGE}" d="{outline(HEAD)}"/>'


def files() -> dict:
    out = {
        "favicon.svg": document("one Geese goose's head, for a browser tab", FAVICON_BOX, favicon())
    }
    for name, theme in THEMES.items():
        text = theme["text"]
        out[f"mark-{name}.svg"] = document(
            f"the Geese mark for a {name} page: two geese reaching, the upper one in orange",
            MARK_BOX, mark(text))  # fmt: skip
        box, body = lockup(text)
        out[f"lockup-{name}.svg"] = document(
            f"the Geese mark and name for a {name} page", box, body
        )
        out[f"roundel-{name}.svg"] = document(
            f"the Geese mark in a circle for a {name} page, for an avatar",
            (0, 0, 200, 200), roundel(theme))  # fmt: skip
    return out


def main(write: bool) -> int:
    stale = 0
    for name, text in files().items():
        path = HERE / name
        if path.exists() and path.read_text() == text:
            continue
        stale += 1
        if write:
            path.write_text(text)
            print(f"wrote {name}")
        else:
            print(f"out of date: {name}")
    return 0 if write or not stale else 1


if __name__ == "__main__":
    sys.exit(main("--write" in sys.argv[1:]))
