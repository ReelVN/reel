"""Build the original Reel shaping fixture with FontTools 4.60.1."""

from pathlib import Path

from fontTools.feaLib.builder import addOpenTypeFeaturesFromString
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen


def box(pen, x0, y0, x1, y1):
    pen.moveTo((x0, y0))
    pen.lineTo((x0, y1))
    pen.lineTo((x1, y1))
    pen.lineTo((x1, y0))
    pen.closePath()


def outline(advance, variant):
    pen = TTGlyphPen(None)
    edge = advance - 80
    middle = advance // 2
    box(pen, 80, 0, 145, 700)
    box(pen, edge - 65, 0, edge, 700)
    box(pen, 80, 0, edge, 65)
    box(pen, 80, 635, edge, 700)
    if variant & 1:
        box(pen, 80, 315, edge, 385)
    if variant & 2:
        box(pen, middle - 35, 0, middle + 35, 700)
    if variant & 4:
        box(pen, 80, 150, edge, 215)
    return pen.glyph()


def mark():
    pen = TTGlyphPen(None)
    box(pen, 0, 0, 95, 35)
    return pen.glyph()


def main():
    cjk = (
        "星空「ー」ほし次の列字田国中文"
        "通过令人目眩的街道，突然产生了这样的想法。"
        "街边的展览板到处安置着全息投影自称强韩"
        "画面，由你定义增强倍率同一幅新的语气"
    )
    characters = (
        "".join(chr(codepoint) for codepoint in range(0x20, 0x7F))
        + "é\u0301"
        + "אבגשלום"
        + "العربية\u064e"
        + cjk
    )
    cmap = {codepoint: f"u{codepoint:04X}" for codepoint in sorted(set(map(ord, characters)))}
    alternates = {"f_i": 860, "f_f_i": 1260, "lam_alef": 850, "dash.vert": 1000}
    glyphs = {".notdef": outline(550, 0)}
    horizontal = {".notdef": (550, 80)}
    for codepoint, name in cmap.items():
        width = 1000 if chr(codepoint) in cjk else 550
        if codepoint == 0x20:
            glyphs[name], horizontal[name] = TTGlyphPen(None).glyph(), (250, 0)
        elif codepoint in (0x0301, 0x064E):
            glyphs[name], horizontal[name] = mark(), (0, 0)
        else:
            variant = {ord("田"): 3, ord("国"): 7}.get(codepoint, codepoint % 8)
            glyphs[name], horizontal[name] = outline(width, variant), (width, 80)
    for index, (name, width) in enumerate(alternates.items(), 1):
        glyphs[name], horizontal[name] = outline(width, index), (width, 80)

    font = FontBuilder(1000, isTTF=True)
    font.setupGlyphOrder(list(glyphs))
    font.setupCharacterMap(cmap)
    font.setupGlyf(glyphs)
    font.setupHorizontalMetrics(horizontal)
    font.setupHorizontalHeader(ascent=800, descent=-200)
    font.setupVerticalMetrics({glyph: (1000, 100) for glyph in glyphs})
    font.setupVerticalHeader(ascent=500, descent=-500)
    font.setupNameTable({
        "familyName": "Reel Shaping Fixture",
        "styleName": "Regular",
        "uniqueFontIdentifier": "Reel Shaping Fixture Regular 1.0",
        "fullName": "Reel Shaping Fixture Regular",
        "psName": "ReelShapingFixture-Regular",
        "version": "Version 1.0",
    })
    font.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800, usWinDescent=200)
    font.setupPost()
    addOpenTypeFeaturesFromString(font.font, """
        languagesystem DFLT dflt;
        languagesystem latn dflt;
        languagesystem arab dflt;
        languagesystem hani dflt;
        languagesystem kana dflt;
        markClass u0301 <anchor 0 0> @ACUTE;
        markClass u064E <anchor 0 0> @FATHA;
        feature liga {
            sub u0066 u0066 u0069 by f_f_i;
            sub u0066 u0069 by f_i;
        } liga;
        feature rlig {
            script arab;
            lookupflag IgnoreMarks;
            sub u0644 u0627 by lam_alef;
        } rlig;
        feature mark {
            pos base u0065 <anchor 230 710> mark @ACUTE;
            pos ligature lam_alef <anchor 500 720> mark @FATHA
                ligComponent <anchor 190 720> mark @FATHA;
        } mark;
        feature vert { sub u30FC by dash.vert; } vert;
    """)
    font.font.recalcTimestamp = False
    font.font["head"].created = font.font["head"].modified = 3786912000
    font.save(Path(__file__).with_name("ReelShaping-Regular.ttf"))


if __name__ == "__main__":
    main()
