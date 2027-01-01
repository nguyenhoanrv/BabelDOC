# babeldoc-engine

The stages of BabelDOC as one Rust library, without Python. `cargo doc -p babeldoc-engine --features mupdf --open` shows the API; the front
page has a complete run.

## Taking a new version of BabelDOC

1. Merge the new tag. Code that this crate shares with `py_bridge` was moved here whole, so a change of it upstream shows up as a merge
   conflict in `py_bridge`: make the same change in `src/convert.rs`, `src/translation/paragraphs.rs` or `src/translation/llm_only.rs`.
2. Run `cargo test -p babeldoc-engine --features mupdf`. What is tied to Python in BabelDOC is repeated here, and `tests/upstream_sources.rs`
   lists every place that changed with the code that repeats it. Look at each, then take the new sum from the message.
3. When it lists the fonts, run `PYTHONPATH=. python rust/engine/tools/font_table.py`.
4. Compare a run with Python: the documents after each stage can be written as JSON and compared with BabelDOC's `capture_stages`.

## Where this branch differs from BabelDOC

Each difference is one commit with its tests. When BabelDOC repairs the same thing, take its version and keep the test.

| What | Where | Test |
| --- | --- | --- |
| Words are not cut at the end of a line | `pipeline_stages/src/stages/typesetting.rs`, `goes_to_next_line` | there, `line_break_tests` |
| Text at other angles than 0 and 90 degrees stays | `turned_glyphs` in `ir/schema.dsl.rs`, `parser_core/src/{projection,layers}.rs`, `writer_core/src/content.rs` | `tests/turned_text.rs` |
| The descent of a font counts on every page | `parser_core/src/projection.rs` | `parser_core/tests/font_descent.rs` |
| Characters of a composite font have the box of their glyph | `parser_core/src/fonts.rs`, `boxes_by_cid` | `parser_core/tests/composite_font.rs` |
| A page with `/Rotate` 90 or 270 keeps its content | `parser_core/src/lib.rs` | `tests/rotated_pages.rs` |
| Text under a transparency is written in lines, not one text object a character: a page is drawn faster | `merge_transparent_text` in `writer_core/src/content.rs` | `tests/transparent_text.rs` |

The third and the fourth can change which characters make a paragraph. `Settings::boxes_as_before` turns both off, for a document that
was translated with BabelDOC 0.8.2 and has to find its paragraphs again.

`ir/src/generated.rs` is made from the schema: after a merge, `cargo run -p babeldoc-ir-codegen ir/schema.dsl.rs ir/src/generated.rs`.

`py_bridge` uses this crate without the feature `mupdf`, so the Python package does not build MuPDF.
