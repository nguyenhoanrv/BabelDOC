//! Which text nobody can see: BabelDOC draws a page with and without it and compares the pictures.
//!
//! The comparisons are those of `babeldoc/rust_scan_service.py`. The pages of one request are changed in one copy of the PDF, which is
//! then drawn; Python changes and restores them one by one.

use crate::render::{Geometry, Pages, Raster, Renderer, Source, render};
use anyhow::{Result, ensure};
use babeldoc_ir::{LayoutParserIrDocument, LayoutParserIrPage, PageObjectId, ParagraphFinderIrDocument};
use babeldoc_pipeline_stages::StageError;
use babeldoc_pipeline_stages::stages::occluded_text_filter::{
    char_pixel_bbox, collect_candidate_bboxes, collect_page_text_bboxes, compute_pass2_overlap_peel_indices,
};
use babeldoc_pipeline_stages::stages::page_render_backend::{
    BgSampleRequest, Case3PageOutcome, Case3VerifyBackend, PageBgSample, PageDiffMetrics, PageRenderBackend, PageRoiMetric,
    ParagraphPageMeasureRequest,
};
use babeldoc_writer_core as writer;
use std::path::Path;

const MEASURE_DPI: u32 = 72;
const COVERED_DPI: u32 = 144;
/// A pixel is another one when a channel moved by more than this.
const CHANGED: u8 = 10;
/// A character shows when it moves a channel by more than this.
const SHOWS: u8 = 2;
/// When more of the page outside its text changed, BabelDOC cannot rebuild the page and its pictures say nothing.
const MOST_CHANGED: f64 = 0.01;

pub(crate) struct Backend<'a> {
    pub prepared: &'a Path,
    pub renderer: &'a dyn Renderer,
}

type Box4 = [f64; 4];

/// The gray of Python, which hands OpenCV the channels in the other order: red and blue trade weights.
fn gray(image: &Raster) -> Vec<u8> {
    let gray = |[r, g, b]: [u8; 3]| ((u32::from(b) * 4899 + u32::from(g) * 9617 + u32::from(r) * 1868 + 8192) >> 14) as u8;
    (0..image.width * image.height).map(|i| gray(image.pixel(i))).collect()
}

fn share(values: impl Iterator<Item = bool>) -> f64 {
    let (hits, count) = values.fold((0usize, 0usize), |(hits, count), v| (hits + usize::from(v), count + 1));
    if count == 0 { 0.0 } else { hits as f64 / count as f64 }
}

/// `_sample_bg_rgb`: the median of the pixels near the most common colour.
fn background(pixels: Vec<[u8; 3]>) -> Option<[u8; 3]> {
    let mut counts = std::collections::BTreeMap::new();
    for p in &pixels {
        *counts.entry(p.map(|v| v / 16)).or_insert(0usize) += 1;
    }
    // of equally common colours the first one wins, as with `np.argmax`
    let (mode, _) = counts.iter().rev().max_by_key(|(_, count)| **count)?;
    let center = mode.map(|v| f32::from(v) * 16.0 + 8.0);
    let close = |p: &&[u8; 3]| (0..3).map(|i| (f32::from(p[i]) - center[i]).powi(2)).sum::<f32>().sqrt() <= 28.0;
    let mut near: Vec<[u8; 3]> = pixels.iter().filter(close).copied().collect();
    if near.is_empty() {
        near = pixels;
    }
    let colour: [u8; 3] = std::array::from_fn(|i| {
        let mut values: Vec<u8> = near.iter().map(|p| p[i]).collect();
        values.sort_unstable();
        let n = values.len();
        ((f64::from(values[(n - 1) / 2]) + f64::from(values[n / 2])) / 2.0).round_ties_even() as u8
    });
    Some(if colour.iter().all(|v| *v >= 251) { [255; 3] } else { colour })
}

fn backgrounds(geometry: &Geometry, image: &Raster, areas: &[Box4]) -> Vec<Option<[u8; 3]>> {
    areas
        .iter()
        .map(|area| geometry.pixels(*area).and_then(|area| background(geometry.places(area).map(|i| image.pixel(i)).collect())))
        .collect()
}

/// `_max_rgb_diffs`: how much the most changed pixel of each box changed; a box without pixels counts as changed.
fn largest_changes(geometry: &Geometry, a: &Raster, b: &Raster, boxes: &[Box4]) -> Vec<u8> {
    let of = |area| geometry.places(area).flat_map(|i| difference(a, b, i)).max();
    boxes.iter().map(|area| geometry.pixels(*area).and_then(of).unwrap_or(255)).collect()
}

fn difference(a: &Raster, b: &Raster, index: usize) -> [u8; 3] {
    let (a, b) = (a.pixel(index), b.pixel(index));
    std::array::from_fn(|i| a[i].abs_diff(b[i]))
}

fn same_size(a: &Raster, b: &Raster) -> bool {
    (a.width, a.height) == (b.width, b.height)
}

/// Which pixels lie in one of the boxes.
fn mask(geometry: &Geometry, boxes: &[Box4]) -> Vec<bool> {
    let mut all = vec![false; geometry.size[0] * geometry.size[1]];
    for area in boxes.iter().filter_map(|area| geometry.pixels(*area)) {
        geometry.places(area).for_each(|i| all[i] = true);
    }
    all
}

impl Backend<'_> {
    /// The PDF with other contents on some pages. A page whose contents cannot be put in comes back as `false`.
    fn changed<'o>(
        &self,
        outputs: impl IntoIterator<Item = Option<&'o writer::PageOutput>>,
        page_objects: &[PageObjectId],
    ) -> Result<(Box<dyn Pages>, Vec<bool>)> {
        let mut pdf = writer::PdfDocument::load(self.prepared)?;
        let mut tracker = writer::FormWriteTracker::default();
        let good = outputs
            .into_iter()
            .map(|output| {
                let applied = output.map(|output| writer::apply_page_output_with_ir_tracked(&mut pdf, output, page_objects, &mut tracker));
                if let Some(Err(error)) = &applied {
                    log::warn!("a page cannot be written again: {error}");
                }
                matches!(applied, Some(Ok(_)))
            })
            .collect();
        let mut bytes = Vec::new();
        pdf.save_to(&mut bytes)?;
        Ok((self.renderer.open(Source::Bytes(bytes))?, good))
    }

    fn measure(
        &self,
        requests: &[ParagraphPageMeasureRequest<'_>],
        document: &ParagraphFinderIrDocument,
    ) -> Result<Vec<PageDiffMetrics>> {
        let options = writer::BuildOptions { skip_char: true, ..Default::default() };
        let outputs = requests
            .iter()
            .map(|r| writer::build_paragraph_finder_page_output(document, r.page, &options))
            .collect::<Result<Vec<_>, _>>()?;
        let original = self.renderer.open(Source::File(self.prepared))?;
        let (changed, good) = self.changed(outputs.iter().map(Some), document.page_objects())?;
        ensure!(good.iter().all(|v| *v), "a page without its text cannot be written");

        let mut all = Vec::with_capacity(requests.len());
        for request in requests {
            let page_number = request.page.page_number().0;
            let (geometry, before) = render(&*original, page_number, MEASURE_DPI)?;
            let after = changed.render(page_number, geometry.dpi)?;
            ensure!(same_size(&before, &after), "page {page_number} changed its size");
            let (left, right) = (gray(&before), gray(&after));
            let differs: Vec<bool> = left.iter().zip(&right).map(|(a, b)| a.abs_diff(*b) > CHANGED).collect();
            let rois = request.para_rois.iter().map(|area| match geometry.pixels(*area) {
                Some(area) => {
                    let values: Vec<f64> = geometry.places(area).map(|i| f64::from(right[i])).collect();
                    let mean = values.iter().sum::<f64>() / values.len() as f64;
                    let variance = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / values.len() as f64;
                    PageRoiMetric { diff_ratio: share(geometry.places(area).map(|i| differs[i])), after_bg_std: variance.sqrt() / 255.0 }
                }
                None => PageRoiMetric::default(),
            });
            let text = mask(&geometry, &request.para_rois);
            let part = |inside: bool| share(differs.iter().zip(&text).filter(|(_, text)| **text == inside).map(|(differs, _)| *differs));
            all.push(PageDiffMetrics {
                page_number,
                non_text_diff_ratio: part(false),
                text_union_diff_ratio: part(true),
                roi_bg_rgbs: if request.sample_bg {
                    backgrounds(&geometry, &after, &request.para_rois)
                } else {
                    vec![None; request.para_rois.len()]
                },
                rois: rois.collect(),
            });
        }
        Ok(all)
    }

    /// `verify_case3_pages` of `py_bridge` with `verify_case3_pass1` and `verify_case3_pass2` of Python: which candidates do not show when
    /// they are left out, all at once and then, for those under another candidate that does show, without it.
    fn covered(&self, pages: &[&LayoutParserIrPage], document: &LayoutParserIrDocument) -> Result<Vec<Case3PageOutcome>> {
        let build = |page: &LayoutParserIrPage, without: Option<&[u32]>| {
            let mut mask = vec![false; page.ungrouped_characters().len()];
            for index in without.unwrap_or_default() {
                if let Some(slot) = mask.get_mut(*index as usize) {
                    *slot = true;
                }
            }
            writer::build_layout_parser_page_output(document, page, &Default::default(), without.map(|_| mask.as_slice()))
                .inspect_err(|error| log::warn!("page {} cannot be written again: {error}", page.page_number().0))
                .ok()
        };
        let all = |outputs: &[Option<writer::PageOutput>]| self.changed(outputs.iter().map(Option::as_ref), document.page_objects());

        let original = self.renderer.open(Source::File(self.prepared))?;
        let (kept, kept_good) = all(&pages.iter().map(|page| build(page, None)).collect::<Vec<_>>())?;
        let (left_out, left_out_good) = all(&pages.iter().map(|page| build(page, Some(page.case3_candidates()))).collect::<Vec<_>>())?;

        let mut outcomes = Vec::with_capacity(pages.len());
        let mut again = Vec::with_capacity(pages.len());
        for (at, page) in pages.iter().enumerate() {
            let page_number = page.page_number().0;
            let first = (kept_good[at] && left_out_good[at])
                .then(|| self.first_look(page, &*original, &*kept, &*left_out))
                .transpose()?
                .flatten();
            let confirmed = first.as_ref().map(|changes| {
                let hidden = page.case3_candidates().iter().zip(changes).filter(|(_, change)| **change <= SHOWS);
                hidden.map(|(index, _)| *index).collect()
            });
            again.push(first.map(|changes| compute_pass2_overlap_peel_indices(page, &changes)).unwrap_or_default());
            outcomes.push(Case3PageOutcome {
                page_number,
                alignment_ok: confirmed.is_some(),
                confirmed_indices: confirmed.unwrap_or_default(),
            });
        }

        if again.iter().any(|indices| !indices.is_empty()) {
            let outputs: Vec<_> = pages.iter().zip(&again).map(|(page, i)| if i.is_empty() { None } else { build(page, Some(i)) }).collect();
            let (peeled, good) = all(&outputs)?;
            for (at, page) in pages.iter().enumerate().filter(|(at, _)| good[*at]) {
                let (geometry, keep) = render(&*kept, page.page_number().0, COVERED_DPI)?;
                let without = peeled.render(page.page_number().0, geometry.dpi)?;
                if !same_size(&keep, &without) {
                    continue;
                }
                let boxes: Vec<Box4> = again[at].iter().map(|i| char_pixel_bbox(&page.ungrouped_characters()[*i as usize])).collect();
                let hidden = again[at].iter().zip(largest_changes(&geometry, &keep, &without, &boxes)).filter(|(_, change)| *change <= SHOWS);
                outcomes[at].confirmed_indices.extend(hidden.map(|(index, _)| *index));
            }
        }
        Ok(outcomes)
    }

    /// How much each candidate shows, or `None` when BabelDOC's page does not look like the original.
    fn first_look(
        &self,
        page: &LayoutParserIrPage,
        original: &dyn Pages,
        kept: &dyn Pages,
        left_out: &dyn Pages,
    ) -> Result<Option<Vec<u8>>> {
        let number = page.page_number().0;
        let (geometry, before) = render(original, number, COVERED_DPI)?;
        let keep = kept.render(number, geometry.dpi)?;
        if !same_size(&before, &keep) {
            return Ok(None);
        }
        let text = mask(&geometry, &collect_page_text_bboxes(page));
        let differs = |i: usize| difference(&before, &keep, i).iter().any(|v| *v > CHANGED);
        // a page that is all text is compared as a whole
        let all_text = text.iter().all(|v| *v);
        if share((0..text.len()).filter(|i| all_text || !text[*i]).map(differs)) >= MOST_CHANGED {
            return Ok(None);
        }
        let without = left_out.render(number, geometry.dpi)?;
        Ok(same_size(&keep, &without).then(|| largest_changes(&geometry, &keep, &without, &collect_candidate_bboxes(page))))
    }
}

fn failed(error: anyhow::Error) -> StageError {
    StageError::Failed(format!("{error:#}"))
}

impl PageRenderBackend for Backend<'_> {
    type Error = StageError;

    fn measure_paragraph_pages(
        &mut self,
        pages: &[ParagraphPageMeasureRequest<'_>],
        document: &ParagraphFinderIrDocument,
    ) -> Result<Vec<PageDiffMetrics>, StageError> {
        if pages.is_empty() { Ok(Vec::new()) } else { self.measure(pages, document).map_err(failed) }
    }

    fn sample_bg_pages(&mut self, pages: &[BgSampleRequest]) -> Result<Vec<PageBgSample>, StageError> {
        let sample = || -> Result<Vec<_>> {
            let original = self.renderer.open(Source::File(self.prepared))?;
            let sample = |request: &BgSampleRequest| {
                let (geometry, image) = render(&*original, request.page_number, MEASURE_DPI)?;
                Ok(PageBgSample { page_number: request.page_number, rois: backgrounds(&geometry, &image, &request.rois) })
            };
            pages.iter().map(sample).collect()
        };
        if pages.is_empty() { Ok(Vec::new()) } else { sample().map_err(failed) }
    }
}

impl Case3VerifyBackend for Backend<'_> {
    type Error = StageError;

    fn verify_case3_pages(
        &mut self,
        pages: &[&LayoutParserIrPage],
        document: &LayoutParserIrDocument,
    ) -> Result<Vec<Case3PageOutcome>, StageError> {
        if pages.is_empty() { Ok(Vec::new()) } else { self.covered(pages, document).map_err(failed) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raster(pixels: &[[u8; 3]]) -> Raster {
        Raster { width: pixels.len(), height: 1, rgb: pixels.concat() }
    }

    #[test]
    fn the_background_is_the_common_colour_and_near_white_is_white() {
        assert_eq!(background(vec![[200, 10, 10], [202, 10, 10], [0, 0, 0], [201, 10, 10]]), Some([201, 10, 10]));
        assert_eq!(background(vec![[252, 253, 254]; 3]), Some([255; 3]));
        assert_eq!(background(Vec::new()), None);
    }

    #[test]
    fn only_the_pixels_of_a_box_count() {
        let (a, b) = (raster(&[[0; 3], [0; 3], [0; 3]]), raster(&[[0; 3], [0, 7, 0], [90; 3]]));
        let geometry = Geometry::flat([3, 1]);
        let boxes = [[0.0, 0.0, 1.0, 1.0], [0.0, 0.0, 2.0, 1.0], [5.0, 0.0, 6.0, 1.0]];
        assert_eq!(largest_changes(&geometry, &a, &b, &boxes), [0, 7, 255]);
    }
}
