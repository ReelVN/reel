"""Use the installed fontTools parser to inspect an explicitly selected font."""
from pathlib import Path
import hashlib
import json
import sys

import fontTools
from fontTools.ttLib import TTFont

font_path, text_path, output_path = map(Path, sys.argv[1:4])
probe_characters = sys.argv[4]
font = TTFont(font_path, lazy=True)
cmap = font.getBestCmap()
required = set(text_path.read_text(encoding="utf-8")) - {"\n", "\r"}
missing = sorted(
    f"U+{ord(character):04X}"
    for character in required
    if ord(character) not in cmap or font.getGlyphID(cmap[ord(character)]) == 0
)
probes = []
for character in probe_characters:
    name = cmap.get(ord(character))
    probes.append({"codepoint": f"U+{ord(character):04X}", "glyph_name": name,
                   "glyph_id": font.getGlyphID(name) if name else 0})
report = {
    "parser": "fontTools.ttLib.TTFont",
    "parser_version": fontTools.__version__,
    "font": str(font_path),
    "prepared_font_bytes": font_path.stat().st_size,
    "prepared_font_sha256": hashlib.sha256(font_path.read_bytes()).hexdigest(),
    "required_characters": len(required),
    "missing": missing,
    "probes": probes,
    "glyph_count": font["maxp"].numGlyphs,
}
output_path.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
assert not missing, missing
assert all(probe["glyph_id"] != 0 for probe in probes), probes
print(json.dumps(report, ensure_ascii=False))
