//! Text under a transparency is written as one text object.

#[path = "../../parser_core/tests/common/mod.rs"]
mod common;

use babeldoc_engine::convert::parser_into_writer;
use babeldoc_writer_core::{BuildOptions, build_page_output};
use common::{parsed, pdf};
use lopdf::dictionary;

#[test]
fn characters_under_a_transparency_share_a_text_object() {
    let source = pdf(&["/Half gs BT /F1 12 Tf 20 20 Td (level) Tj ET"], |_, resources| {
        resources.set("ExtGState", dictionary! { "Half" => dictionary! { "ca" => 0.5 } });
    });
    let document = parser_into_writer(parsed(source, "transparent"));
    let text_objects = |merge_transparent_text| {
        let options = BuildOptions { merge_text_blocks: true, merge_transparent_text, ..Default::default() };
        let stream = build_page_output(&document, &document.pages()[0], &options).unwrap().stream;
        String::from_utf8(stream).unwrap().matches("BT ").count()
    };
    assert_eq!((text_objects(false), text_objects(true)), (5, 1));
}
