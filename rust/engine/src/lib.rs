//! The stages of BabelDOC as one Rust library, without Python.
//!
//! [`Engine`] has one method for each stage. A stage takes the document of the stage before and returns its own, so a caller can look at it,
//! keep it, or stop. What BabelDOC leaves to Python is left to the caller here:
//!
//! - **layout**: the caller runs the layout model and gives its boxes ([`Engine::layout`]);
//! - **translation**: the caller gets prompts and paragraphs and returns answers ([`Engine::translate`]);
//! - **rendering**, needed to find hidden text: the caller gives a [`Renderer`]. The feature `mupdf` has one, with the work BabelDOC does in
//!   PyMuPDF before the first and after the last stage.
//!
//! ```no_run
//! # #[cfg(feature = "mupdf")]
//! # fn run(
//! #     [source, prepared, drawn, out, fonts]: [&std::path::Path; 5],
//! #     answer: &babeldoc_engine::translation::Ask,
//! #     boxes: fn(u32) -> anyhow::Result<babeldoc_engine::PageBoxes>,
//! # ) -> anyhow::Result<()> {
//! use babeldoc_engine::{Engine, Fonts, NoHooks, Settings, mupdf};
//!
//! let engine = Engine::new(Fonts::for_language("vi", fonts)?, Settings { lang_out: "vi".into(), ..Default::default() });
//! let hooks = NoHooks;
//! let page_boxes = mupdf::prepare(source, prepared)?;
//! let parsed = engine.parse(prepared, &hooks)?;
//! let (mut document, _is_scan) = engine.detect_scan(parsed, &hooks)?;
//! engine.layout(&mut document, boxes, &hooks)?;
//! let document = engine.paragraphs(document, prepared, &mupdf::MuPdf, &hooks)?;
//! let document = engine.styles(document, &hooks)?;
//! let translated = engine.translate(document, answer, &hooks)?;
//! let document = engine.typeset(translated.document, &hooks)?;
//! let written = engine.write(document, prepared, drawn, &hooks)?;
//! mupdf::finish(drawn, out, &page_boxes, &mupdf::Finish::after(&engine, &written))?;
//! # Ok(())
//! # }
//! ```
//!
//! Every error is an [`anyhow::Error`]. A run stopped by [`Hooks::is_cancelled`] ends with [`Cancelled`].
//!
//! Code that the Python side of BabelDOC needs too ([`convert`], [`translation::paragraphs`], [`translation::llm_only`]) lives here, and
//! `py_bridge` calls it. The rest repeats what is tied to Python there; `tests/upstream_sources.rs` fails when one of those places changes.

pub mod convert;
mod fonts;
mod hidden_text;
#[cfg(feature = "mupdf")]
pub mod mupdf;
mod pipeline;
mod render;
#[cfg(feature = "mupdf")]
mod to_unicode;
pub mod translation;
mod writing;

pub use fonts::Fonts;
pub use pipeline::{Cancelled, Engine, Hooks, NoHooks, PageBoxes, Settings, Stage};
pub use render::{Pages, Raster, Renderer, Source};
pub use writing::Written;

pub use babeldoc_ir as ir;
pub use babeldoc_parser_core as parser_core;
pub use babeldoc_pipeline_stages as stages;
pub use babeldoc_writer_core as writer_core;
