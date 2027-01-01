//! Small PDFs for the tests.
#![allow(dead_code)]

use babeldoc_ir::{ParserCharacter, ParserIrDocument};
use babeldoc_parser_core::{Config, parse};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};

/// One PDF with a page for each of the contents. Each page knows the font `F1`, Helvetica, and what `more` adds to its resources.
pub fn pdf(contents: &[&str], mut more: impl FnMut(&mut Document, &mut Dictionary)) -> Document {
    let mut doc = Document::with_version("1.7");
    let descriptor = doc.add_object(dictionary! {
        "Type" => "FontDescriptor", "FontName" => "Helvetica", "Flags" => 32, "Ascent" => 718, "Descent" => -207, "ItalicAngle" => 0,
        "CapHeight" => 718, "StemV" => 88, "FontBBox" => vec![(-166).into(), (-225).into(), 1000.into(), 931.into()],
    });
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "FontDescriptor" => descriptor,
        "FirstChar" => 32, "LastChar" => 126, "Widths" => vec![Object::Integer(500); 95],
    });
    let pages = doc.new_object_id();
    let mut kids = Vec::new();
    for content in contents {
        let mut resources = dictionary! { "Font" => dictionary! { "F1" => font } };
        more(&mut doc, &mut resources);
        let content = doc.add_object(Stream::new(Dictionary::new(), content.as_bytes().to_vec()));
        kids.push(Object::Reference(doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content, "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.into(), 400.into(), 300.into()],
        })));
    }
    let count = kids.len() as i64;
    doc.objects.insert(pages, dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }.into());
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    doc
}

pub fn parsed(doc: Document, name: &str) -> ParserIrDocument {
    parsed_with(doc, name, Config::default())
}

pub fn parsed_with(mut doc: Document, name: &str, config: Config) -> ParserIrDocument {
    let path = std::env::temp_dir().join(format!("babeldoc-parser-{}-{name}.pdf", std::process::id()));
    doc.save(&path).unwrap();
    let parsed = parse(&path, config).unwrap();
    std::fs::remove_file(&path).unwrap();
    parsed.document
}

pub fn text_of(character: &ParserCharacter) -> &str {
    let babeldoc_ir::ParserCharacterPayload::SourceGlyph { decode, .. } = character.payload();
    match decode {
        babeldoc_ir::UnicodeDecodeStatus::Decoded { text } => text,
        babeldoc_ir::UnicodeDecodeStatus::FallbackCid { .. } => "?",
    }
}
