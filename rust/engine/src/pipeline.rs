//! The stages in the order of `PipelineSession::run_part` in `py_bridge`.

use crate::{convert, fonts::Fonts, hidden_text, render::Renderer};
use anyhow::{Result, anyhow};
use babeldoc_ir::{
    LayoutParserIrDocument, ParagraphFinderIrDocument, ParserIrDocument, StylesAndFormulasIrDocument, TranslationIrDocument,
    TypesettingIrDocument,
};
use babeldoc_parser_core as parser;
use babeldoc_pipeline_stages::shared::formula_helper::{FormulaPatternMatcher, is_formulas_font};
use babeldoc_pipeline_stages::stages::ocr_classification::{self, OcrMode};
use babeldoc_pipeline_stages::stages::paragraph_finder_inputs::{ParagraphFinderConfig, ParagraphFinderInputs, RandomDebugIdSource};
use babeldoc_pipeline_stages::stages::styles_and_formulas_config::StylesAndFormulasConfig;
use babeldoc_pipeline_stages::stages::{
    cid_char, layout_parser, occluded_text_filter, paragraph_finder, scan_detection, styles_and_formulas, typesetting,
};
use babeldoc_pipeline_stages::translation::glossary::Glossary;
use babeldoc_pipeline_stages::{Cancellation, ProgressReporter, StageContext, StageError};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The boxes of one page from the layout model: pixels of the picture the model saw.
pub use babeldoc_pipeline_stages::stages::layout_parser::PageResult as PageBoxes;

/// What BabelDOC's `TranslationConfig` decides about the document. The defaults are those of BabelDOC.
#[derive(Clone)]
pub struct Settings {
    pub lang_out: String,
    /// Zero-based pages to translate; `None` takes them all.
    pub pages: Option<Vec<usize>>,
    /// Shorter paragraphs stay as they are.
    pub min_text_length: usize,
    /// Keeps bold, italic and the like inside a paragraph, through placeholders in the text.
    pub rich_text: bool,
    /// Tells the model what stands behind a formula placeholder.
    pub formula_hints: bool,
    /// Takes the place of BabelDOC's first lines of every prompt.
    pub custom_prompt: Option<String>,
    pub glossaries: Vec<Glossary>,
    /// How many requests run at the same time.
    pub workers: usize,
    pub ocr_mode: OcrMode,
    pub adaptive_ocr_mask: bool,
    /// Finds paragraphs as 0.8.2 did, for a document translated before: see [`parser::Config::first_page_descent_only`].
    pub first_page_descent_only: bool,
    /// Leaves out characters that lie under something else.
    pub remove_occluded_text: bool,
    pub remove_non_formula_lines: bool,
    pub split_short_lines: bool,
    pub short_line_split_factor: f64,
    pub merge_alternating_line_numbers: bool,
    pub skip_formula_offset_calculation: bool,
    pub non_formula_line_iou_threshold: f64,
    pub figure_table_protection_threshold: f64,
    /// Which fonts and characters are formulas; `None` takes BabelDOC's own rule.
    pub formula_rule: Option<Arc<dyn FormulaPatternMatcher>>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            lang_out: "zh".into(),
            pages: None,
            min_text_length: 5,
            rich_text: true,
            formula_hints: false,
            custom_prompt: None,
            glossaries: Vec::new(),
            workers: 4,
            ocr_mode: OcrMode::Auto,
            adaptive_ocr_mask: true,
            first_page_descent_only: false,
            remove_occluded_text: true,
            remove_non_formula_lines: false,
            split_short_lines: false,
            short_line_split_factor: 0.8,
            merge_alternating_line_numbers: true,
            skip_formula_offset_calculation: false,
            non_formula_line_iou_threshold: 0.9,
            figure_table_protection_threshold: 0.9,
            formula_rule: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Stage {
    Parse,
    DetectScan,
    Layout,
    Paragraphs,
    Styles,
    Translate,
    Typeset,
    Write,
}

/// Called while a stage works, from several threads at once.
pub trait Hooks: Send + Sync {
    /// `done` of `total` pages, or paragraphs when translating.
    fn progress(&self, _stage: Stage, _done: u64, _total: u64) {}
    fn is_cancelled(&self) -> bool {
        false
    }
}

pub struct NoHooks;
impl Hooks for NoHooks {}

/// The run was stopped by [`Hooks::is_cancelled`].
#[derive(Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}
impl std::error::Error for Cancelled {}

pub(crate) fn stage_error(error: StageError) -> anyhow::Error {
    match error {
        StageError::Cancelled => Cancelled.into(),
        other => other.into(),
    }
}

/// A stage of the crates below, reporting to [`Hooks`].
pub(crate) struct Progress<'a> {
    hooks: &'a dyn Hooks,
    stage: Stage,
    total: u64,
    done: AtomicU64,
}

impl<'a> Progress<'a> {
    pub(crate) fn start(hooks: &'a dyn Hooks, stage: Stage, total: usize) -> Result<Self> {
        let this = Self { hooks, stage, total: total as u64, done: AtomicU64::new(0) };
        this.check()?;
        hooks.progress(stage, 0, this.total);
        Ok(this)
    }

    pub(crate) fn add(&self, amount: u64) {
        let done = self.done.fetch_add(amount, Ordering::Relaxed) + amount;
        self.hooks.progress(self.stage, done.min(self.total), self.total);
    }

    pub(crate) fn check(&self) -> Result<()> {
        if self.hooks.is_cancelled() { Err(Cancelled.into()) } else { Ok(()) }
    }

    pub(crate) fn end(&self) {
        self.hooks.progress(self.stage, self.total, self.total);
    }
}

impl ProgressReporter for Progress<'_> {
    type Error = StageError;
    fn report(&self, amount: u64, _total: Option<u64>) -> Result<(), StageError> {
        self.add(amount);
        Ok(())
    }
}

impl Cancellation for Progress<'_> {
    fn is_cancelled(&self) -> bool {
        self.hooks.is_cancelled()
    }
}

impl parser::ParseObserver for Progress<'_> {
    fn start(&mut self, selected_pages: usize) -> parser::Result<()> {
        self.total = selected_pages as u64;
        Ok(())
    }
    fn page_start(&mut self) -> parser::Result<()> {
        if self.hooks.is_cancelled() {
            return Err(parser::Error::new(CANCELLED, ""));
        }
        Ok(())
    }
    fn page_end(&mut self, _text: &[String]) -> parser::Result<()> {
        self.add(1);
        Ok(())
    }
    fn retain_page_text(&self) -> bool {
        false
    }
}
const CANCELLED: &str = "Cancelled";

/// BabelDOC's own rule for formula fonts, with no pattern added by the settings.
#[derive(Debug)]
struct OwnRule;
impl FormulaPatternMatcher for OwnRule {
    fn font(&self, name: &str) -> Result<bool, StageError> {
        is_formulas_font(name, None).map_err(Into::into)
    }
    fn character(&self, _: &str) -> Result<bool, StageError> {
        Ok(false)
    }
    fn has_character_pattern(&self) -> bool {
        false
    }
}

struct ScanRule(OcrMode);
impl scan_detection::ScanConfig for ScanRule {
    fn ocr_mode(&self) -> OcrMode {
        self.0
    }
    fn skip_scanned_detection(&self) -> bool {
        false
    }
}

/// One language and one set of settings; can translate many documents.
pub struct Engine {
    pub(crate) fonts: Fonts,
    pub(crate) settings: Settings,
}

impl Engine {
    pub fn new(fonts: Fonts, settings: Settings) -> Self {
        Self { fonts, settings }
    }

    fn formula_rule(&self) -> Arc<dyn FormulaPatternMatcher> {
        self.settings.formula_rule.clone().unwrap_or_else(|| Arc::new(OwnRule))
    }

    fn is_ocr_on(&self) -> bool {
        self.settings.ocr_mode == OcrMode::On
    }

    /// Reads a PDF whose objects were put in order first, see [`crate::mupdf::prepare`].
    #[cfg_attr(not(feature = "mupdf"), allow(rustdoc::broken_intra_doc_links))]
    pub fn parse(&self, prepared: &Path, hooks: &dyn Hooks) -> Result<ParserIrDocument> {
        let mut observer = Progress::start(hooks, Stage::Parse, 0)?;
        let config = parser::Config {
            pages: self.settings.pages.clone(),
            ocr_workaround: self.is_ocr_on(),
            first_page_descent_only: self.settings.first_page_descent_only,
            ..Default::default()
        };
        let parsed = parser::catch_parser_unwind(|| parser::parse_observed(prepared, config, &mut observer))
            .map_err(|e| if e.kind == CANCELLED { Cancelled.into() } else { anyhow!("{}: {}", e.kind, e.message) })?;
        cid_char::check_cid_char(&parsed.document).map_err(stage_error)?;
        observer.end();
        Ok(parsed.document)
    }

    /// Returns also whether the document is a pure scan, which has no text to translate.
    pub fn detect_scan(&self, document: ParserIrDocument, hooks: &dyn Hooks) -> Result<(LayoutParserIrDocument, bool)> {
        if self.settings.ocr_mode != OcrMode::Auto {
            return Ok((convert::parser_into_layout_parser(document), false));
        }
        let progress = Progress::start(hooks, Stage::DetectScan, document.pages().len())?;
        let (document, decision) = scan_detection::process(
            convert::parser_into_scan_detection(document),
            |_| true,
            &ScanRule(self.settings.ocr_mode),
            &StageContext::new(&progress, &progress),
        )
        .map_err(stage_error)?;
        progress.end();
        Ok((document, decision.hit))
    }

    /// Puts the boxes of the layout model into the document. `boxes` gets the zero-based number of a page; its answer needs no `index`.
    pub fn layout(
        &self,
        document: &mut LayoutParserIrDocument,
        mut boxes: impl FnMut(u32) -> Result<PageBoxes>,
        hooks: &dyn Hooks,
    ) -> Result<()> {
        let progress = Progress::start(hooks, Stage::Layout, document.pages().len())?;
        for index in 0..document.pages().len() {
            progress.check()?;
            let found = PageBoxes { index: Some(index), ..boxes(document.pages()[index].page_number().0)? };
            layout_parser::apply_model(document, &found).map_err(stage_error)?;
            progress.add(1);
        }
        layout_parser::fallback_in_place(document, false, &Progress::start(&NoHooks, Stage::Layout, 0)?).map_err(stage_error)?;
        progress.end();
        Ok(())
    }

    /// Leaves out covered characters, joins characters into paragraphs, and finds the paragraphs nobody can see.
    pub fn paragraphs(
        &self,
        document: LayoutParserIrDocument,
        prepared: &Path,
        renderer: &dyn Renderer,
        hooks: &dyn Hooks,
    ) -> Result<ParagraphFinderIrDocument> {
        let progress = Progress::start(hooks, Stage::Paragraphs, document.pages().len())?;
        let settings = &self.settings;
        let silent = Progress::start(&NoHooks, Stage::Paragraphs, 0)?;
        let quiet = StageContext::new(&progress, &silent);
        let mut backend = hidden_text::Backend { prepared, renderer };
        let document =
            occluded_text_filter::process(document, settings.remove_occluded_text, &mut backend, &quiet).map_err(stage_error)?;

        let config = ParagraphFinderConfig {
            formula_matcher: Some(self.formula_rule()),
            merge_alternating_line_numbers: Some(settings.merge_alternating_line_numbers),
            split_short_lines: settings.split_short_lines,
            short_line_split_factor: settings.short_line_split_factor,
            is_ocr_on: self.is_ocr_on(),
            ..Default::default()
        };
        let mut ids = RandomDebugIdSource;
        let mut inputs = ParagraphFinderInputs { config: &config, font_mapper: &self.fonts.mapper, debug_ids: &mut ids };
        let document =
            paragraph_finder::process_with(&mut inputs, document, &mut StageContext::new(&progress, &progress)).map_err(stage_error)?;

        let (mode, adaptive) = (settings.ocr_mode, settings.adaptive_ocr_mask);
        let document = if mode.needs_render_backend(adaptive) {
            ocr_classification::process(mode, adaptive, document, &mut backend, &quiet).map_err(stage_error)?
        } else {
            ocr_classification::apply_non_auto_mode(mode, document)
        };
        progress.end();
        Ok(document)
    }

    /// Tells formulas from text and finds the styles inside each paragraph.
    pub fn styles(&self, document: ParagraphFinderIrDocument, hooks: &dyn Hooks) -> Result<StylesAndFormulasIrDocument> {
        let progress = Progress::start(hooks, Stage::Styles, document.pages().len())?;
        let config = StylesAndFormulasConfig {
            formula_matcher: Some(self.formula_rule()),
            font_mapper: self.fonts.mapper.clone(),
            character_pattern_hits: None,
            font_pattern_hits: None,
            skip_formula_offset_calculation: self.settings.skip_formula_offset_calculation,
            remove_non_formula_lines: self.settings.remove_non_formula_lines,
            figure_table_protection_threshold: Some(self.settings.figure_table_protection_threshold),
            non_formula_line_iou_threshold: Some(self.settings.non_formula_line_iou_threshold),
        };
        let document =
            styles_and_formulas::process(&config, document, &mut StageContext::new(&progress, &progress)).map_err(stage_error)?;
        progress.end();
        Ok(document)
    }

    /// Gives every translated character its font, size and place.
    pub fn typeset(&self, document: TranslationIrDocument, hooks: &dyn Hooks) -> Result<TypesettingIrDocument> {
        let progress = Progress::start(hooks, Stage::Typeset, document.pages().len())?;
        let stage = typesetting::Typesetting::new(&self.settings.lang_out, self.fonts.mapper.clone(), true, self.fonts.styles.clone());
        let document =
            stage.process_from_translation(document, &mut StageContext::new(&progress, &progress)).map_err(stage_error)?;
        progress.end();
        Ok(document)
    }
}
