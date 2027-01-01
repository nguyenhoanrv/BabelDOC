//! A page with `/Rotate` is written in the coordinates of its source, which know nothing of the rotation.

#[path = "../../parser_core/tests/common/mod.rs"]
mod common;

use babeldoc_engine::convert::parser_into_writer;
use babeldoc_writer_core::{BuildOptions, build_page_output};
use common::{parsed, pdf};

#[test]
fn the_rotation_of_a_page_moves_nothing() {
    let written = |rotation: i64| {
        let mut doc = pdf(&["BT /F1 12 Tf 0 1 -1 0 380 20 Tm (up) Tj ET 10 20 30 40 re f"], |_, _| {});
        let id = doc.page_iter().next().unwrap();
        doc.get_object_mut(id).unwrap().as_dict_mut().unwrap().set("Rotate", rotation);
        let document = parser_into_writer(parsed(doc, &format!("rotated-{rotation}")));
        let page = &document.pages()[0];
        let crop = page.cropbox();
        assert_eq!([crop.x, crop.y, crop.x2, crop.y2], [0.0, 0.0, 400.0, 300.0], "{rotation} degrees");
        String::from_utf8(build_page_output(&document, page, &BuildOptions::default()).unwrap().stream).unwrap()
    };
    let level = written(0);
    assert!(level.contains("Tj"));
    for rotation in [90, 180, 270, -90] {
        assert_eq!(written(rotation), level, "{rotation} degrees");
    }
}
