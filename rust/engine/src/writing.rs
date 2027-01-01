//! Writes the typeset document into the PDF, as `attempt` and `drawing` of `py_bridge/src/writer.rs` do for one translated PDF.

use crate::pipeline::{Cancelled, Engine, Hooks, Progress, Stage};
use crate::convert;
use anyhow::{Context as _, Result, ensure};
use babeldoc_ir::{ParagraphOcrState, TypesettingIrDocument, WriterIrDocument};
use babeldoc_pipeline_stages::stages::ocr_classification::OcrMode;
use babeldoc_writer_core as writer;
use std::path::Path;

/// What the last step of the run has to know about the written PDF.
#[derive(Clone, Copy, Debug)]
pub struct Written {
    /// MuPDF's `garbage` level for the last save. Text read from a picture leaves objects behind that only the highest one takes out.
    pub garbage: u8,
}

struct Attempt<'a> {
    document: WriterIrDocument,
    assets: Vec<writer::FontAsset<'a>>,
    source: &'a Path,
    out: &'a Path,
    ocr_workaround: bool,
    progress: Progress<'a>,
}

impl writer::WriteAttempt for Attempt<'_> {
    type Value = ();
    type Error = anyhow::Error;

    /// The second attempt looks up which fonts each page really has and leaves out characters without one.
    fn attempt(&mut self, checked: bool) -> Result<()> {
        let mut pdf = writer::PdfDocument::load(self.source)?;
        let used = writer::used_font_ids(&self.document);
        let installed = writer::add_fonts_with_used_ids_and_debug(&mut pdf, &mut self.document, &self.assets, &used, false, |_| Ok(()))?;
        let document = &self.document;
        let widths = writer::collect_exact_font_widths(&pdf, document, &installed);
        let mut tracker = writer::FormWriteTracker::default();
        for page in document.pages() {
            self.progress.check()?;
            let mut options = writer::BuildOptions {
                check_font_exists: checked,
                ocr_workaround: self.ocr_workaround,
                merge_text_blocks: true,
                merge_transparent_text: true,
                font_widths: widths.get(page.page_number()).cloned(),
                ..Default::default()
            };
            if checked {
                options.available = Some(writer::available_fonts_for_writer_page(&pdf, document, page)?);
            }
            let output = writer::build_page_output(document, page, &options)?;
            writer::apply_page_output_with_ir_tracked(&mut pdf, &output, document.page_objects(), &mut tracker)?;
            self.progress.add(1);
        }
        pdf.save(self.out).with_context(|| format!("cannot write {}", self.out.display()))?;
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        Ok(())
    }

    fn ordinary(&self, error: &anyhow::Error) -> bool {
        !error.is::<Cancelled>()
    }

    fn failed(&mut self, error: &anyhow::Error) {
        log::error!("the translated PDF cannot be written: {error:#}");
    }

    fn recovered(&mut self) {}
}

impl Engine {
    /// Writes the pages of `document` over those of `prepared` into `out`, with whole fonts; see [`crate::mupdf::finish`] for the rest.
    #[cfg_attr(not(feature = "mupdf"), allow(rustdoc::broken_intra_doc_links))]
    pub fn write(&self, document: TypesettingIrDocument, prepared: &Path, out: &Path, hooks: &dyn Hooks) -> Result<Written> {
        let document = convert::typesetting_into_writer(document);
        ensure!(!document.page_objects().is_empty(), "the document has no page");
        let progress = Progress::start(hooks, Stage::Write, document.pages().len())?;
        let fonts = &self.fonts;
        let faces = fonts
            .metadata
            .iter()
            .map(|(id, _)| fonts.mapper.font_by_id(id).with_context(|| format!("there is no font {id}")))
            .collect::<Result<Vec<_>>>()?;
        let assets = fonts.metadata.iter().zip(&faces).map(|((id, metadata), face)| writer::FontAsset { id, face, metadata }).collect();
        let ocr_workaround = self.settings.ocr_mode == OcrMode::On;
        let from_picture =
            document.pages().iter().flat_map(|page| page.paragraphs()).any(|p| *p.ocr_state() == ParagraphOcrState::BackgroundOcr);
        let mut attempt = Attempt { document, assets, source: prepared, out, ocr_workaround, progress };
        writer::write_with_retry(&mut attempt)?;
        attempt.progress.end();
        Ok(Written { garbage: if ocr_workaround || from_picture { 4 } else { 1 } })
    }
}
