//! Text that is neither level nor read from bottom to top is not translated, and it stays on its page.

#[path = "../../parser_core/tests/common/mod.rs"]
mod common;

use babeldoc_engine::convert::parser_into_writer;
use babeldoc_ir::{ParserIrDocument, PdfMatrix};
use babeldoc_writer_core::{BuildOptions, PageOutput, build_page_output};
use common::{parsed, pdf};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};

const LEVEL: &str = "BT /F1 12 Tf 20 20 Td (level) Tj ET ";
const DOWN: &str = "q .5 g BT /F1 10 Tf 0 -1 1 0 380 250 Tm (ab) Tj ET Q ";

fn page(content: &str, name: &str) -> ParserIrDocument {
    parsed(pdf(&[content], |_, _| {}), name)
}

fn written(document: ParserIrDocument) -> PageOutput {
    let document = parser_into_writer(document);
    build_page_output(&document, &document.pages()[0], &BuildOptions::default()).unwrap()
}

fn turned_codes(document: &ParserIrDocument) -> String {
    document.pages()[0].turned_glyphs().iter().map(|glyph| char::from(glyph.cid as u8)).collect()
}

fn values(m: PdfMatrix) -> [f64; 6] {
    [m.a, m.b, m.c, m.d, m.e, m.f]
}

#[test]
fn only_level_text_and_text_read_upwards_is_for_translation() {
    for (degrees, turned) in
        [(0.0, false), (90.0, false), (360.0, false), (0.05, false), (-90.0, true), (270.0, true), (180.0, true), (45.0, true), (2.0, true)]
    {
        let (sin, cos) = f64::to_radians(degrees).sin_cos();
        let content = format!("BT /F1 10 Tf {cos:.6} {sin:.6} {:.6} {cos:.6} 100 100 Tm (A) Tj ET", -sin);
        let document = page(&content, &format!("angle-{degrees}"));
        let found = (document.pages()[0].ungrouped_characters().len(), document.pages()[0].turned_glyphs().len());
        assert_eq!(found, if turned { (0, 1) } else { (1, 0) }, "{degrees} degrees");
    }
}

#[test]
fn turned_text_is_drawn_with_its_place_size_and_colour() {
    let document = page(&format!("{LEVEL}{DOWN}"), "down");
    assert_eq!(document.pages()[0].ungrouped_characters().len(), 5);
    let stream = String::from_utf8(written(document).stream).unwrap();
    for (code, y) in [("61", "250"), ("62", "244.44")] {
        let line = format!("0.5 g\nBT /F1 10 Tf 0 -1 1 0 380 {y} Tm <{code}> Tj ET Q\n");
        assert!(stream.contains(&line), "{line} is not in {stream}");
    }
}

#[test]
fn the_angle_and_the_place_count_every_matrix() {
    let turned = "q 0 -2 2 0 100 200 cm BT /F1 10 Tf 50 Tz 3 Ts 7 0 Td (a) Tj ET Q ";
    let back = "q 0 -1 1 0 0 300 cm BT /F1 10 Tf 0 1 -1 0 40 40 Tm (level) Tj ET Q ";
    let document = page(&format!("{turned}{back}"), "matrices");
    assert_eq!(document.pages()[0].ungrouped_characters().len(), 5);
    let [glyph] = &document.pages()[0].turned_glyphs()[..] else { panic!("one glyph is turned") };
    assert_eq!(values(glyph.matrix), [0.0, -1.0, 2.0, 0.0, 106.0, 186.0]);
}

#[test]
fn a_page_shown_turned_keeps_its_text_too() {
    let mut doc = pdf(&[DOWN], |_, _| {});
    let id = doc.page_iter().next().unwrap();
    doc.get_object_mut(id).unwrap().as_dict_mut().unwrap().set("Rotate", 270);
    assert_eq!(turned_codes(&parsed(doc, "rotated-page")), "ab");
}

#[test]
fn text_that_was_not_to_be_seen_stays_away() {
    let invisible = "BT 3 Tr /F1 10 Tf 0 -1 1 0 380 250 Tm (a) Tj ET ";
    let clipped = "q 0 0 10 10 re W n BT /F1 10 Tf 0 -1 1 0 380 250 Tm (b) Tj ET Q ";
    assert_eq!(turned_codes(&page(&format!("{invisible}{clipped}"), "unseen")), "");
}

/// A page that draws `content` with two layers, `On` and `Off`, a membership of both that needs all of them, and a form `Fm` with turned text.
fn layered(content: &str, name: &str) -> ParserIrDocument {
    let mut off = None;
    let mut doc = pdf(&[content], |doc: &mut Document, resources: &mut Dictionary| {
        let layers = ["On", "Off"].map(|name| doc.add_object(dictionary! { "Type" => "OCG", "Name" => Object::string_literal(name) }));
        off = Some(layers[1]);
        let all = |policy: &str| dictionary! {
            "Type" => "OCMD", "OCGs" => layers.map(Object::Reference).to_vec(), "P" => policy,
        };
        resources.set("Properties", dictionary! { "On" => layers[0], "Off" => layers[1], "All" => all("AllOn"), "Any" => all("AnyOn") });
        let form = dictionary! {
            "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 400.into(), 300.into()],
            "Resources" => dictionary! { "Font" => resources.get(b"Font").unwrap().clone() },
        };
        let form = doc.add_object(Stream::new(form, DOWN.as_bytes().to_vec()));
        resources.set("XObject", dictionary! { "Fm" => form });
    });
    let catalog = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let config = dictionary! { "OFF" => vec![off.unwrap().into()] };
    doc.get_object_mut(catalog).unwrap().as_dict_mut().unwrap().set("OCProperties", dictionary! { "D" => config });
    parsed(doc, name)
}

#[test]
fn a_form_draws_its_own_turned_text() {
    let output = written(layered("q 1 0 0 1 5 6 cm /Fm Do Q", "form"));
    assert!(!String::from_utf8(output.stream).unwrap().contains("Tj"));
    let form = String::from_utf8(output.forms[0].stream.clone()).unwrap();
    assert!(form.starts_with("1 0 0 1 -5 -6 cm"), "{form}");
    assert!(form.contains("0 -1 1 0 385 256 Tm <61> Tj"), "{form}");
}

#[test]
fn a_hidden_layer_stays_hidden() {
    for (layer, shown) in [("On", "ab"), ("Off", ""), ("All", ""), ("Any", "ab"), ("Unknown", "ab")] {
        for content in [DOWN, "/Fm Do "] {
            let document = layered(&format!("/OC /{layer} BDC /Span BMC {content} EMC EMC "), &format!("layer-{layer}"));
            assert_eq!(turned_codes(&document), shown, "{layer}: {content}");
        }
    }
    assert_eq!(turned_codes(&layered(&format!("/OC /Off BDC EMC {DOWN}"), "layer-closed")), "ab");
}
