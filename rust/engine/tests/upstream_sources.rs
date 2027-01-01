//! The engine repeats what BabelDOC does in Python, and in `py_bridge` around its calls into Python. When one of those places changes, the
//! change may have to be made in the engine too. This test names the place; once it is looked at, take the new value from the message.

use sha2::{Digest as _, Sha256};
use std::path::Path;

/// File below the repository, the line a place begins with, its sum, and where the engine repeats it.
const PLACES: &[(&str, &str, &str, &str)] = &[
    ("rust/py_bridge/src/pipeline_runner.rs", "    fn run_part(", "92e624d2b1d9", "pipeline.rs"),
    ("rust/py_bridge/src/parser.rs", "pub fn parse_prepared_pdf_product(", "83fba1101a52", "pipeline.rs, parse"),
    ("rust/py_bridge/src/scan_detection.rs", "pub fn process(", "7c0c258ad5b5", "pipeline.rs, detect_scan"),
    ("rust/py_bridge/src/layout_parser.rs", "pub fn process(", "badb1ef4a986", "pipeline.rs, layout"),
    ("rust/py_bridge/src/ocr_classification.rs", "pub fn process(", "36483e337b1b", "pipeline.rs, paragraphs"),
    ("rust/py_bridge/src/production_stages.rs", "pub fn paragraph_finder(", "ca4bc4fc3855", "pipeline.rs, paragraphs"),
    ("rust/py_bridge/src/production_stages.rs", "pub fn styles_and_formulas(", "9601a2af461c", "pipeline.rs, styles"),
    ("rust/py_bridge/src/production_stages.rs", "fn build_typesetting_stage(", "8643ed2e369b", "pipeline.rs, typeset"),
    ("rust/py_bridge/src/translation/llm_only.rs", "pub fn process(", "00a37b4375bf", "translation/mod.rs, translate"),
    ("rust/py_bridge/src/writer.rs", "fn drawing(", "0bce9d71ad4b", "writing.rs, attempt"),
    ("rust/py_bridge/src/writer.rs", "fn attempt<", "143bfff7f3a3", "writing.rs, attempt, and mupdf.rs, finish"),
    ("rust/py_bridge/src/occluded_text_filter.rs", "    fn verify_case3_pages(", "4a67cb29ffe3", "hidden_text.rs, covered"),
    ("babeldoc/rust_scan_service.py", "    def verify_case3_pass1(", "61a7720097f6", "hidden_text.rs, first_look"),
    ("babeldoc/rust_scan_service.py", "    def verify_case3_pass2(", "b3872bafe81c", "hidden_text.rs, covered"),
    ("babeldoc/rust_scan_service.py", "    def _max_rgb_diffs(", "54939eb1d79d", "hidden_text.rs, largest_changes"),
    ("babeldoc/rust_scan_service.py", "    def _bbox_pixel_rect(", "33d34a528e2d", "render.rs, Geometry::pixels"),
    ("babeldoc/rust_scan_service.py", "    def _sample_bg_rgb(", "230f5b8e998c", "hidden_text.rs, background"),
    ("babeldoc/rust_scan_service.py", "    def _measure_chunk(", "4ad715edf5f8", "hidden_text.rs, measure"),
    ("babeldoc/format/pdf/document_il/utils/raster_geometry.py", "def with_pixel_budget(", "bcdeb2a2a66b", "render.rs, render"),
    ("babeldoc/format/pdf/high_level.py", "def fix_null_page_content(", "233fbe953fdd", "mupdf.rs, prepare"),
    ("babeldoc/format/pdf/high_level.py", "def fix_filter(", "835489f0e5da", "mupdf.rs, join_contents"),
    ("babeldoc/format/pdf/high_level.py", "def fix_null_xref(", "cd155741d37e", "mupdf.rs, prepare"),
    ("babeldoc/format/pdf/high_level.py", "def fix_media_box(", "4df6c52acaea", "mupdf.rs, plain_boxes"),
    ("babeldoc/format/pdf/high_level.py", "def _remap_toc_entries(", "ab234848ba1d", "mupdf.rs, kept_outline"),
    ("babeldoc/format/pdf/document_il/backend/pdf_assembler.py", "def parse_tounicode_cmap(", "8661064ca6a2", "to_unicode.rs, read"),
    ("babeldoc/format/pdf/document_il/backend/pdf_assembler.py", "def make_tounicode(", "84fbfa7c8232", "to_unicode.rs, repaired"),
    ("babeldoc/format/pdf/document_il/backend/pdf_assembler.py", "def reproduce_cmap(", "400e0f6e00ed", "mupdf.rs, repair_text_tables"),
    ("babeldoc/rust_writer_service.py", "    def save_mono(", "15938ceefd7d", "mupdf.rs, save_small"),
    ("babeldoc/assets/embedding_assets_metadata.py", "EMBEDDING_FONT_METADATA = ", "f8125738b204", "fonts.json, by tools/font_table.py"),
    ("babeldoc/assets/embedding_assets_metadata.py", "CN_FONT_FAMILY = ", "46eee8354d87", "fonts.json, by tools/font_table.py"),
    ("babeldoc/assets/embedding_assets_metadata.py", "HK_FONT_FAMILY = ", "40565bb8660f", "fonts.json, by tools/font_table.py"),
    ("babeldoc/assets/embedding_assets_metadata.py", "TW_FONT_FAMILY = ", "dca40385f76b", "fonts.json, by tools/font_table.py"),
    ("babeldoc/assets/embedding_assets_metadata.py", "KR_FONT_FAMILY = ", "b068d0f991a5", "fonts.json, by tools/font_table.py"),
    ("babeldoc/assets/embedding_assets_metadata.py", "JP_FONT_FAMILY = ", "60a59ca4fb67", "fonts.json, by tools/font_table.py"),
    ("babeldoc/assets/embedding_assets_metadata.py", "EN_FONT_FAMILY = ", "36aa621ab741", "fonts.json, by tools/font_table.py"),
    ("babeldoc/assets/embedding_assets_metadata.py", "def get_font_family(", "94dfc6249a76", "fonts.rs, family_name"),
];

/// From the line that begins with `start` to the next line that is not indented more, closing brackets included.
fn place<'a>(text: &'a str, start: &str) -> Option<&'a str> {
    let at = if text.starts_with(start) { 0 } else { text.find(&format!("\n{start}"))? + 1 };
    let indent = start.len() - start.trim_start().len();
    let mut end = at;
    for (number, line) in text[at..].split_inclusive('\n').enumerate() {
        let inside = line.trim().is_empty() || line.len() - line.trim_start().len() > indent;
        let closes = line.trim_start().starts_with([')', '}', ']']);
        if number > 0 && !inside && !closes {
            break;
        }
        end += line.len();
    }
    Some(text[at..end].trim_end())
}

#[test]
fn what_the_engine_repeats_has_not_changed() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut changed = Vec::new();
    for (file, start, known, here) in PLACES {
        let text = std::fs::read_to_string(root.join(file)).unwrap_or_default().replace("\r\n", "\n");
        let Some(found) = place(&text, start) else {
            changed.push(format!("{file}: `{}` is gone; see {here}", start.trim()));
            continue;
        };
        let sum: String = Sha256::digest(found).iter().take(6).map(|byte| format!("{byte:02x}")).collect();
        if sum != *known {
            changed.push(format!("{file}: `{}` is now {sum}; see {here}", start.trim()));
        }
    }
    assert!(changed.is_empty(), "compare with the engine:\n{}", changed.join("\n"));
}

#[test]
fn a_place_ends_with_its_last_line() {
    let python = "class A:\n    def one(\n        self,\n    ):\n        pass\n\n    def two(self):\n        pass\n";
    assert_eq!(place(python, "    def one("), Some("    def one(\n        self,\n    ):\n        pass"));
    let rust = "fn one(\n    a: u8,\n) -> u8 {\n    a\n}\n\nfn two() {}\n";
    assert_eq!(place(rust, "fn one("), Some("fn one(\n    a: u8,\n) -> u8 {\n    a\n}"));
}
