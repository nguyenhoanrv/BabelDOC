# /// script
# dependencies = ["fonttools==4.60.1"]
# ///
"""Makes boxes.ttf, the font of the tests: glyph 1 is a tall box, glyph 2 a low one below the line.

uv run make.py
"""

from pathlib import Path

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

BOXES = {"tall": (100, 0, 400, 700), "low": (100, -200, 400, -100)}
NAMES = [".notdef", *BOXES]


def glyph(name: str):
    pen = TTGlyphPen(None)
    if name in BOXES:
        x0, y0, x1, y1 = BOXES[name]
        pen.moveTo((x0, y0))
        for point in ((x0, y1), (x1, y1), (x1, y0)):
            pen.lineTo(point)
        pen.closePath()
    return pen.glyph()


font = FontBuilder(1000)
font.setupGlyphOrder(NAMES)
font.setupGlyf({name: glyph(name) for name in NAMES})
font.setupHorizontalMetrics(dict.fromkeys(NAMES, (500, 100)))
font.setupHorizontalHeader(ascent=800, descent=-200)
font.setupMaxp()
font.font.recalcTimestamp = False
font.save(Path(__file__).with_name("boxes.ttf"))
