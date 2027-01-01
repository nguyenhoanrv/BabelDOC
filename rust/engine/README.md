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

`py_bridge` uses this crate without the feature `mupdf`, so the Python package does not build MuPDF.
