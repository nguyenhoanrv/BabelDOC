"""Writes fonts.json, BabelDOC's font metadata for Rust: python rust/engine/tools/font_table.py"""

import json
from pathlib import Path

from babeldoc.assets.embedding_assets_metadata import ALL_FONT_FAMILY
from babeldoc.assets.embedding_assets_metadata import EMBEDDING_FONT_METADATA

KEYS = ("font_name", "ascent", "descent", "encoding_length", "sha3_256")
fonts = {
    name: {key: metadata[key] for key in KEYS}
    for name, metadata in EMBEDDING_FONT_METADATA.items()
}
out = Path(__file__).resolve().parents[1] / "fonts.json"
out.write_text(
    json.dumps({"families": ALL_FONT_FAMILY, "fonts": fonts}, indent=1) + "\n"
)
