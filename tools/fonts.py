"""Cuts the embedded fonts down to the characters the interface uses.

    python tools/fonts.py <NotoSerifSC variable font> <Cinzel variable font>

Run again after changing any text in src/. Both sources are under the SIL Open
Font License; the results are renamed, as the license asks of modified fonts.
"""
import sys
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

ROOT = Path(__file__).parent.parent
ASCII = {chr(c) for c in range(0x20, 0x7F)}


def used():
    text = "".join(path.read_text("utf-8") for path in (ROOT / "src").rglob("*.rs"))
    text += (ROOT / "assets" / "baseline.txt").read_text("utf-8")[:200]
    return {c for c in text if ord(c) >= 0x20} | ASCII | set("，。、：；！？“”‘’（）《》…—·")


def cut(source, weight, family, bold, characters, target):
    # Without this, every run would change the files.
    font = instantiateVariableFont(TTFont(source, recalcTimestamp=False), {"wght": weight})
    options = subset.Options()
    options.layout_features = ["kern"]
    options.hinting = False
    options.name_IDs = [0, 13, 14]
    options.notdef_outline = True
    cutter = subset.Subsetter(options)
    cutter.populate(unicodes=[ord(c) for c in characters])
    cutter.subset(font)
    style = "Bold" if bold else "Regular"
    names = {1: family, 2: style, 3: f"{family} {style}", 4: f"{family} {style}", 6: f"{family.replace(' ', '')}-{style}"}
    for name_id, text in names.items():
        font["name"].setName(text, name_id, 3, 1, 0x409)
    font["OS/2"].usWeightClass = weight
    font.save(ROOT / "assets" / target)
    print(target, (ROOT / "assets" / target).stat().st_size, "bytes")


def main():
    song, capitals = sys.argv[1:3]
    characters = used()
    print(len(characters), "characters")
    cut(song, 400, "Gate Song", False, characters, "song-400.ttf")
    cut(song, 600, "Gate Song", True, characters, "song-600.ttf")
    cut(capitals, 500, "Gate Capitals", False, ASCII, "capitals.ttf")


if __name__ == "__main__":
    main()
