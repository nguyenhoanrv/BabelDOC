//! The document on its way from one stage to the next, shared with `py_bridge`.

use babeldoc_ir::{
    FormulaPool, LayoutParserIrDocument, LayoutParserIrPage, ParserIrDocument, ScanDetectionIrDocument, TypesettingIrDocument,
    TypesettingParagraphContent, WriterCharacterPayload, WriterIrDocument, WriterIrPage, WriterParagraphContent,
};

pub fn parser_into_scan_detection(mut doc: ParserIrDocument) -> ScanDetectionIrDocument {
    let pages = std::mem::take(doc.pages_mut())
        .into_iter()
        .map(|mut page| {
            let xobjects = std::mem::take(page.xobjects_mut())
                .into_iter()
                .map(|x| x.into_scan_detection())
                .collect();
            let chars = std::mem::take(page.ungrouped_characters_mut())
                .into_iter()
                .map(|c| {
                    let payload = c.payload().clone().into_scan_detection();
                    c.into_scan_detection(payload)
                })
                .collect();
            let curves = std::mem::take(page.curves_mut())
                .into_iter()
                .map(|c| c.into_scan_detection())
                .collect();
            let forms = std::mem::take(page.forms_mut())
                .into_iter()
                .map(|f| f.into_scan_detection())
                .collect();
            page.into_scan_detection(xobjects, chars, curves, forms)
        })
        .collect();
    doc.into_scan_detection(pages)
}

pub fn parser_into_layout_parser(mut doc: ParserIrDocument) -> LayoutParserIrDocument {
    let pages: Vec<LayoutParserIrPage> = std::mem::take(doc.pages_mut())
        .into_iter()
        .map(|mut page| {
            let xobjects = std::mem::take(page.xobjects_mut())
                .into_iter()
                .map(|x| x.into_layout_parser())
                .collect();
            let chars = std::mem::take(page.ungrouped_characters_mut())
                .into_iter()
                .map(|c| {
                    let payload = c.payload().clone().into_layout_parser();
                    c.into_layout_parser(payload)
                })
                .collect();
            let curves = std::mem::take(page.curves_mut())
                .into_iter()
                .map(|c| c.into_layout_parser())
                .collect();
            let forms = std::mem::take(page.forms_mut())
                .into_iter()
                .map(|f| f.into_layout_parser())
                .collect();
            page.into_layout_parser(
                xobjects,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                chars,
                curves,
                forms,
            )
        })
        .collect();
    doc.into_layout_parser(pages)
}

pub fn parser_into_writer(mut doc: ParserIrDocument) -> WriterIrDocument {
    let pages: Vec<WriterIrPage> = std::mem::take(doc.pages_mut())
        .into_iter()
        .map(|mut page| {
            let xobjects = std::mem::take(page.xobjects_mut())
                .into_iter()
                .map(|x| x.into_writer())
                .collect();
            let chars = std::mem::take(page.ungrouped_characters_mut())
                .into_iter()
                .map(|c| {
                    let payload = c.payload().clone().into_writer();
                    c.into_writer(payload)
                })
                .collect();
            let curves = std::mem::take(page.curves_mut())
                .into_iter()
                .map(|c| c.into_writer(None))
                .collect();
            let forms = std::mem::take(page.forms_mut())
                .into_iter()
                .map(|f| f.into_writer(None))
                .collect();
            page.into_writer(
                xobjects,
                FormulaPool::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                chars,
                curves,
                forms,
            )
        })
        .collect();
    doc.into_writer(pages)
}

pub fn typesetting_into_writer(mut doc: TypesettingIrDocument) -> WriterIrDocument {
    let pages: Vec<WriterIrPage> = std::mem::take(doc.pages_mut())
        .into_iter()
        .map(|mut page| {
            let xobjects = page
                .xobjects()
                .iter()
                .cloned()
                .map(|x| x.into_writer())
                .collect();
            let layouts = page
                .layouts()
                .iter()
                .cloned()
                .map(|l| l.into_writer())
                .collect();
            let rects = std::mem::take(page.debug_rectangles_mut())
                .into_iter()
                .map(|r| r.into_writer())
                .collect();
            let labels = std::mem::take(page.debug_labels_mut())
                .into_iter()
                .map(|mut label| {
                    let rendered = std::mem::take(label.rendered_characters_mut())
                        .into_iter()
                        .map(|c| {
                            let payload: WriterCharacterPayload = c.payload().clone().into_writer();
                            c.into_writer(payload)
                        })
                        .collect();
                    label.into_writer(rendered)
                })
                .collect();
            let paragraphs = std::mem::take(page.paragraphs_mut())
                .into_iter()
                .map(|mut para| {
                    let content = std::mem::take(para.content_mut())
                        .into_iter()
                        .map(|item| match item {
                            TypesettingParagraphContent::Formula { id } => {
                                WriterParagraphContent::Formula { id }
                            }
                            TypesettingParagraphContent::RenderedCharacter { value } => {
                                let payload = value.payload().clone().into_writer();
                                WriterParagraphContent::RenderedCharacter {
                                    value: value.into_writer(payload),
                                }
                            }
                        })
                        .collect();
                    para.into_writer(content)
                })
                .collect();
            let chars = page
                .ungrouped_characters()
                .iter()
                .cloned()
                .map(|c| {
                    let payload = c.payload().clone().into_writer();
                    c.into_writer(payload)
                })
                .collect();
            let curves = std::mem::take(page.curves_mut())
                .into_iter()
                .map(|c| c.into_writer())
                .collect();
            let forms = std::mem::take(page.forms_mut())
                .into_iter()
                .map(|f| f.into_writer())
                .collect();
            page.into_writer(
                xobjects,
                layouts,
                rects,
                labels,
                paragraphs,
                chars,
                curves,
                forms,
            )
        })
        .collect();
    doc.into_writer(pages)
}
