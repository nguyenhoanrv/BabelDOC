//! What BabelDOC does to a PDF with PyMuPDF before its first and after its last stage (`high_level.py`, `rust_writer_service.py`,
//! `pdf_assembler.py`), and [`MuPdf`], which draws pages.

use crate::render::{Pages, Raster, Renderer, Source};
use crate::{Engine, Written, to_unicode};
// links MuPDF for the shim
use mupdf_sys as _;
use anyhow::{Context as _, Result, bail};
use mupdf::pdf::{PdfDocument, PdfObject, PdfWriteOptions};
use mupdf::{Buffer, Colorspace, Matrix, Outline};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, c_char, c_int};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// The boxes of `/Page` and `/Pages` objects as they were: object number → key → value.
pub type Boxes = BTreeMap<i32, Vec<(&'static str, String)>>;

unsafe extern "C" {
    /// The function of `shim/subset.c`.
    fn babeldoc_engine_subset(from: *const c_char, to: *const c_char, message: *mut c_char, size: usize) -> c_int;
}

fn text(path: &Path) -> Result<&str> {
    path.to_str().with_context(|| format!("the path is not UTF-8: {}", path.display()))
}

fn replace_stream(object: &mut PdfObject, data: &[u8]) -> Result<()> {
    let mut buffer = Buffer::with_capacity(data.len());
    buffer.write_all(data)?;
    Ok(object.write_stream_buffer(&buffer)?)
}

/// Writes a copy the stages can read (`fix_null_page_content`, `fix_filter`, `fix_null_xref` and `fix_media_box`): one content stream for
/// each page, no annotations, and pages that begin at 0, 0 without other boxes. [`finish`] puts the returned boxes back.
pub fn prepare(source: &Path, out: &Path) -> Result<Boxes> {
    let mut doc = PdfDocument::open(text(source)?)?;
    for number in 0..doc.page_count()? {
        if doc.find_page(number)?.is_null()? {
            doc.delete_page(number)?;
            doc.new_page_at(number, mupdf::Size::A4)?;
        }
    }
    for number in 0..doc.page_count()? {
        join_contents(&mut doc, number)?;
    }
    for xref in 1..doc.xref_len()? as i32 {
        let Ok(Some(mut object)) = doc.xref_object(xref) else { continue };
        let shown = object.to_string();
        if shown == "null" {
            object.write_object(&doc.new_array()?)?;
        } else if shown.contains("/ASCII85Decode") || shown.contains("/LZWDecode") {
            if let Ok(data) = doc.xref_stream(xref) {
                replace_stream(&mut object, &data)?;
            }
        } else if shown.contains("/Annots") && object.is_dict()? {
            object.dict_delete("Annots")?;
        }
    }
    let boxes = plain_boxes(&mut doc)?;
    doc.save_with_options(text(out)?, PdfWriteOptions::default())?;
    Ok(boxes)
}

/// The contents of a page become one stream, and its filter is never an indirect object.
fn join_contents(doc: &mut PdfDocument, number: i32) -> Result<()> {
    let mut page = doc.find_page(number)?;
    let Some(contents) = page.get_dict("Contents")? else { return Ok(()) };
    let mut parts = Vec::new();
    if contents.is_array()? {
        for index in 0..contents.len()? as i32 {
            parts.extend(contents.get_array(index)?);
        }
    } else {
        parts.push(contents);
    }
    for part in &mut parts {
        if part.get_dict("Filter")?.is_some_and(|filter| filter.is_indirect().unwrap_or(false)) {
            let data = part.read_stream()?;
            replace_stream(part, &data)?;
        }
    }
    if parts.len() > 1 {
        let joined = parts.iter().map(|part| Ok(part.read_stream()?)).collect::<Result<Vec<_>>>()?.join(&b' ');
        let mut buffer = Buffer::with_capacity(joined.len());
        buffer.write_all(&joined)?;
        let stream = doc.add_stream(&buffer, None, false)?;
        page.dict_put("Contents", stream)?;
    }
    Ok(())
}

fn plain_boxes(doc: &mut PdfDocument) -> Result<Boxes> {
    let mut all = Boxes::new();
    for xref in 1..doc.xref_len()? as i32 {
        let Ok(Some(mut object)) = doc.xref_object(xref) else { continue };
        if !object.is_dict()? {
            continue;
        }
        let kind = object.get_dict("Type")?.and_then(|kind| kind.as_name().ok());
        if !matches!(kind.as_deref(), Some(b"Page" | b"Pages")) {
            continue;
        }
        let mut boxes = Vec::new();
        if let Some(media) = object.get_dict("MediaBox")?.filter(|media| media.len().is_ok_and(|n| n == 4)) {
            boxes.push(("MediaBox", media.to_string()));
            let mut plain = doc.new_array()?;
            plain.array_push(doc.new_int(0)?)?;
            plain.array_push(doc.new_int(0)?)?;
            for index in 2..4 {
                plain.array_push(doc.new_object_from_str(&media.get_array(index)?.context("a side of the page")?.to_string())?)?;
            }
            object.dict_put("MediaBox", plain)?;
        }
        for key in ["CropBox", "BleedBox", "TrimBox", "ArtBox"] {
            if let Some(value) = object.get_dict(key)? {
                boxes.push((key, value.to_string()));
                object.dict_delete(key)?;
            }
        }
        if !boxes.is_empty() {
            all.insert(xref, boxes);
        }
    }
    Ok(all)
}

/// The choices of the last step.
#[derive(Default)]
pub struct Finish {
    /// MuPDF's `garbage` level, from [`Written`].
    pub garbage: u8,
    /// Zero-based pages to keep; `None` keeps them all. The outline follows.
    pub keep_pages: Option<BTreeSet<u32>>,
    /// Names of the fonts BabelDOC wrote with, whose text tables are repaired.
    pub own_fonts: BTreeSet<String>,
}

impl Finish {
    /// All pages of what `engine` has written.
    pub fn after(engine: &Engine, written: &Written) -> Self {
        Self { garbage: written.garbage, keep_pages: None, own_fonts: engine.fonts.names().map(str::to_owned).collect() }
    }
}

/// Takes the unused glyphs out of the fonts, puts the page boxes back, repairs the text tables, and saves compressed.
pub fn finish(written: &Path, out: &Path, boxes: &Boxes, options: &Finish) -> Result<()> {
    let mut small = out.as_os_str().to_owned();
    small.push(".subset");
    let small = PathBuf::from(small);
    let done = subset_fonts(written, &small).and_then(|()| save_small(&small, out, boxes, options));
    // it is not there when the step before it failed
    let _ = std::fs::remove_file(&small);
    done
}

fn save_small(small: &Path, out: &Path, boxes: &Boxes, options: &Finish) -> Result<()> {
    let mut doc = PdfDocument::open(text(small)?)?;
    for (xref, values) in boxes {
        let Some(mut object) = doc.xref_object(*xref)? else { continue };
        for (key, value) in values {
            object.dict_put(*key, doc.new_object_from_str(value)?)?;
        }
    }
    repair_text_tables(&doc, &options.own_fonts)?;
    if let Some(keep) = &options.keep_pages {
        keep_pages(&mut doc, keep)?;
    }
    let mut save = PdfWriteOptions::default();
    save.set_garbage_level(options.garbage.into()).set_compress(true).set_compress_fonts(true);
    doc.save_with_options(text(out)?, save)?;
    Ok(())
}

/// Writes a copy whose fonts have only the glyphs its pages use. The copy is not compressed.
pub fn subset_fonts(from: &Path, to: &Path) -> Result<()> {
    let (from, to) = (CString::new(text(from)?)?, CString::new(text(to)?)?);
    let mut message = [0u8; 256];
    // SAFETY: the strings and the buffer live until the call returns, and the function keeps MuPDF's errors inside
    let failed = unsafe { babeldoc_engine_subset(from.as_ptr(), to.as_ptr(), message.as_mut_ptr().cast(), message.len()) };
    if failed != 0 {
        bail!("the fonts cannot be made smaller: {}", CStr::from_bytes_until_nul(&message).unwrap_or_default().to_string_lossy());
    }
    Ok(())
}

/// `reproduce_cmap`, for BabelDOC's own fonts only.
fn repair_text_tables(doc: &PdfDocument, own_fonts: &BTreeSet<String>) -> Result<()> {
    for xref in 1..doc.xref_len()? as i32 {
        let Ok(Some(font)) = doc.xref_object(xref) else { continue };
        if !font.is_dict()? || font.get_dict("DescendantFonts")?.is_none() {
            continue;
        }
        let name = font.get_dict("BaseFont")?.and_then(|name| name.as_name().ok()).map(|name| name.to_vec()).unwrap_or_default();
        let name = String::from_utf8_lossy(&name).into_owned();
        // a font with fewer glyphs is called ABCDEF+Name
        if !own_fonts.contains(name.split_once('+').map_or(name.as_str(), |(_, name)| name)) {
            continue;
        }
        let Some(mut table) = font.get_dict("ToUnicode")? else { continue };
        if let Some(repaired) = table.read_stream().ok().and_then(|data| to_unicode::repaired(&data)) {
            replace_stream(&mut table, repaired.as_bytes())?;
        }
    }
    Ok(())
}

/// Deletes the other pages. An outline entry of a deleted page goes too, and those below it move up (`_remap_toc_entries`).
fn keep_pages(doc: &mut PdfDocument, keep: &BTreeSet<u32>) -> Result<()> {
    let outline = kept_outline(doc.outlines()?, &keep.iter().zip(0..).map(|(old, new)| (*old, new)).collect());
    for number in (0..doc.page_count()?).rev() {
        if !keep.contains(&(number as u32)) {
            doc.delete_page(number)?;
        }
    }
    doc.set_outlines(&outline)?;
    Ok(())
}

fn kept_outline(outline: Vec<Outline>, pages: &BTreeMap<u32, u32>) -> Vec<Outline> {
    let mut kept: Vec<Outline> = Vec::new();
    for mut entry in outline {
        let below = kept_outline(std::mem::take(&mut entry.down), pages);
        let page = entry.dest.as_ref().and_then(|dest| pages.get(&dest.loc.page_number));
        if let (Some(page), Some(dest)) = (page, entry.dest.as_mut()) {
            dest.loc.page_number = *page;
            dest.loc.page_in_chapter = *page;
            kept.push(Outline { down: below, ..entry });
        } else if let Some(above) = kept.last_mut() {
            above.down.extend(below);
        } else {
            kept.extend(below);
        }
    }
    kept
}

/// Draws pages with MuPDF.
pub struct MuPdf;

struct Open(PdfDocument);

impl Renderer for MuPdf {
    fn open(&self, pdf: Source<'_>) -> Result<Box<dyn Pages>> {
        Ok(Box::new(Open(match pdf {
            Source::File(path) => PdfDocument::open(text(path)?)?,
            Source::Bytes(bytes) => PdfDocument::from_bytes(&bytes)?,
        })))
    }
}

impl Pages for Open {
    fn size(&self, page: u32) -> Result<([f64; 2], i32)> {
        let page = self.0.load_pdf_page(page as i32)?;
        let bounds = page.bounds()?;
        Ok(([bounds.x1 - bounds.x0, bounds.y1 - bounds.y0].map(f64::from), page.rotation()?.rem_euclid(360)))
    }

    fn render(&self, page: u32, dpi: u32) -> Result<Raster> {
        let scale = dpi as f32 / 72.0;
        let page = self.0.load_pdf_page(page as i32)?;
        let image = page.to_pixmap(&Matrix::new_scale(scale, scale), &Colorspace::device_rgb(), false, true)?;
        let (width, height, stride) = (image.width() as usize, image.height() as usize, image.stride() as usize);
        let rgb = image.samples().chunks(stride).take(height).flat_map(|row| &row[..width * 3]).copied().collect();
        Ok(Raster { width, height, rgb })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mupdf::link::LinkDestination;

    /// A PDF with `pages` empty pages and a file of its own for it.
    fn blank(name: &str, pages: i32) -> (PathBuf, PdfDocument) {
        let mut doc = PdfDocument::new();
        for number in 0..pages {
            doc.new_page_at(number, mupdf::Size::A4).unwrap();
        }
        (std::env::temp_dir().join(format!("babeldoc-engine-{}-{name}.pdf", std::process::id())), doc)
    }

    fn entry(title: &str, page: u32, down: Vec<Outline>) -> Outline {
        let loc = mupdf::document::Location { chapter: 0, page_in_chapter: page, page_number: page };
        Outline { title: title.into(), uri: None, dest: Some(LinkDestination { loc, kind: mupdf::DestinationKind::Fit }), down }
    }

    fn shown(outline: &[Outline]) -> Vec<String> {
        let line = |o: &Outline| format!("{} {} {:?}", o.title, o.dest.map_or(99, |dest| dest.loc.page_number), shown(&o.down));
        outline.iter().map(line).collect()
    }

    #[test]
    fn the_outline_follows_the_kept_pages() {
        let (path, mut doc) = blank("outline", 5);
        let one = entry("one", 0, vec![entry("one.a", 1, vec![]), entry("one.b", 2, vec![])]);
        doc.set_outlines(&[one, entry("two", 3, vec![entry("two.a", 4, vec![])])]).unwrap();
        doc.save(text(&path).unwrap()).unwrap();
        let out = path.with_extension("out.pdf");
        finish(&path, &out, &Boxes::new(), &Finish::default()).unwrap();
        let all = PdfDocument::open(text(&out).unwrap()).unwrap().outlines().unwrap();
        assert_eq!(shown(&all), [r#"one 0 ["one.a 1 []", "one.b 2 []"]"#, r#"two 3 ["two.a 4 []"]"#]);

        finish(&path, &out, &Boxes::new(), &Finish { keep_pages: Some([0, 2, 4].into()), ..Default::default() }).unwrap();
        let doc = PdfDocument::open(text(&out).unwrap()).unwrap();
        assert_eq!(doc.page_count().unwrap(), 3);
        assert_eq!(shown(&doc.outlines().unwrap()), [r#"one 0 ["one.b 1 []", "two.a 2 []"]"#]);
        for path in [path, out] {
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn the_boxes_of_a_page_come_back() {
        let (path, doc) = blank("boxes", 1);
        let mut page = doc.find_page(0).unwrap();
        for (key, value) in [("MediaBox", "[10 20 310 420]"), ("CropBox", "[20 30 300 400]")] {
            page.dict_put(key, doc.new_object_from_str(value).unwrap()).unwrap();
        }
        doc.save(text(&path).unwrap()).unwrap();
        let (plain, out) = (path.with_extension("plain.pdf"), path.with_extension("out.pdf"));
        let boxes = prepare(&path, &plain).unwrap();
        let box_of = |path: &Path, key: &str| {
            let doc = PdfDocument::open(text(path).unwrap()).unwrap();
            doc.find_page(0).unwrap().get_dict(key).unwrap().map(|value| value.to_string().replace(' ', ","))
        };
        assert_eq!((box_of(&plain, "MediaBox").unwrap(), box_of(&plain, "CropBox")), ("[0,0,310,420]".into(), None));
        finish(&plain, &out, &boxes, &Finish::default()).unwrap();
        assert_eq!(box_of(&out, "MediaBox").unwrap(), "[10,20,310,420]");
        assert_eq!(box_of(&out, "CropBox").unwrap(), "[20,30,300,400]");
        for path in [path, plain, out] {
            std::fs::remove_file(path).unwrap();
        }
    }

    /// The error comes out of C through MuPDF's own jump.
    #[test]
    fn a_file_that_cannot_be_read_is_an_error() {
        let error = finish(Path::new("/nowhere/a.pdf"), Path::new("/nowhere/b.pdf"), &Boxes::new(), &Finish::default()).unwrap_err();
        assert!(error.to_string().contains("a.pdf"), "{error}");
    }
}
