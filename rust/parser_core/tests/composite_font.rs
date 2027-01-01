//! The boxes of the characters of a composite font that numbers its glyphs in another way than its characters.
mod common;

use babeldoc_ir::ParserCharacterPayload;
use babeldoc_parser_core::Config;
use common::{parsed_with, pdf};
use lopdf::{Object, Stream, dictionary};

const TALL: [f64; 4] = [30.0, 100.0, 60.0, 170.0];
const LOW: [f64; 4] = [30.0, 80.0, 60.0, 90.0];

/// The box of character 1 at 100 points, `table` being the glyphs of the characters.
fn box_of_character_1(name: &str, table: Option<&[u8]>, boxes_as_before: bool) -> [f64; 4] {
    let doc = pdf(&["BT /F2 100 Tf 20 100 Td <0001> Tj ET"], |doc, resources| {
        let program = doc.add_object(Stream::new(dictionary! {}, include_bytes!("fonts/boxes.ttf").to_vec()));
        let descriptor = doc.add_object(dictionary! {
            "Type" => "FontDescriptor", "FontName" => "Boxes", "Flags" => 4, "Ascent" => 800, "Descent" => -200, "ItalicAngle" => 0,
            "CapHeight" => 700, "StemV" => 80, "FontBBox" => vec![0.into(), (-200).into(), 500.into(), 800.into()], "FontFile2" => program,
        });
        let system = dictionary! {
            "Registry" => Object::string_literal("Adobe"), "Ordering" => Object::string_literal("Identity"), "Supplement" => 0,
        };
        let mut characters = dictionary! {
            "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "Boxes", "CIDSystemInfo" => system,
            "FontDescriptor" => descriptor, "DW" => 500,
        };
        let table = table.map(|table| doc.add_object(Stream::new(dictionary! {}, table.to_vec())));
        characters.set("CIDToGIDMap", table.map_or(Object::Name(b"Identity".to_vec()), Object::Reference));
        let characters = doc.add_object(characters);
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "Boxes", "Encoding" => "Identity-H",
            "DescendantFonts" => vec![characters.into()],
        });
        resources.set("Font", dictionary! { "F2" => font });
    });
    let document = parsed_with(doc, name, Config { boxes_as_before, ..Default::default() });
    let [character] = &document.pages()[0].ungrouped_characters()[..] else { panic!("there is one character") };
    let ParserCharacterPayload::SourceGlyph { visual_bbox: b, .. } = character.payload();
    [b.x, b.y, b.x2, b.y2].map(|v| (v * 1000.0).round() / 1000.0)
}

#[test]
fn a_character_has_the_box_of_its_own_glyph() {
    assert_eq!(box_of_character_1("glyph-identity", None, false), TALL);
    let table: &[u8] = &[0, 0, 0, 2, 0, 1, 0, 0, 0, 0];
    assert_eq!(box_of_character_1("glyph-table", Some(table), false), LOW);
}

#[test]
fn a_document_translated_before_keeps_the_box_it_had() {
    assert_eq!(box_of_character_1("glyph-before", Some(&[0, 0, 0, 2, 0, 1]), true), TALL);
}
