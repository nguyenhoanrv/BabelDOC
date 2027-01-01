mod common;

use babeldoc_ir::ParserCharacterPayload;
use babeldoc_parser_core::Config;
use common::{parsed_with, pdf, text_of};
use lopdf::{Stream, dictionary};

const TEXT: &str = "BT /F1 8 Tf 20 100 Td (.) Tj ET";
const DESCENT: f64 = 0.207 * 8.0;

/// The lower edge of the full stop on three pages and in a form on a fourth. It is too small to take the edge from its outline, so the
/// descent of the font places it.
fn lower_edges(first_page_descent_only: bool) -> Vec<f64> {
    let doc = pdf(&[TEXT, TEXT, TEXT, "/Fm Do"], |doc, resources| {
        let form = dictionary! {
            "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 400.into(), 300.into()],
            "Resources" => dictionary! { "Font" => resources.get(b"Font").unwrap().clone() },
        };
        let form = doc.add_object(Stream::new(form, TEXT.as_bytes().to_vec()));
        resources.set("XObject", dictionary! { "Fm" => form });
    });
    let config = Config { first_page_descent_only, ..Default::default() };
    let document = parsed_with(doc, &format!("descent-{first_page_descent_only}"), config);
    let edge = |character: &babeldoc_ir::ParserCharacter| {
        assert_eq!(text_of(character), ".");
        let ParserCharacterPayload::SourceGlyph { visual_bbox, .. } = character.payload();
        visual_bbox.y
    };
    document.pages().iter().flat_map(|page| page.ungrouped_characters()).map(edge).collect()
}

fn assert_close(found: &[f64], expected: &[f64]) {
    assert!(found.len() == expected.len() && found.iter().zip(expected).all(|(a, b)| (a - b).abs() < 1e-6), "{found:?} is not {expected:?}");
}

#[test]
fn a_full_stop_lies_as_low_on_every_page_and_in_every_form() {
    assert_close(&lower_edges(false), &[100.0 - DESCENT; 4]);
}

#[test]
fn a_document_translated_before_keeps_its_places() {
    assert_close(&lower_edges(true), &[100.0 - DESCENT, 100.0, 100.0, 100.0]);
}
