//! Pictures of pages, which BabelDOC compares to find text nobody can see.

use anyhow::Result;
use std::path::Path;

/// More pixels than this and the page is drawn smaller (`raster_geometry.py`).
const MOST_PIXELS: usize = 12_000_000;

pub enum Source<'a> {
    File(&'a Path),
    Bytes(Vec<u8>),
}

pub trait Renderer {
    fn open(&self, pdf: Source<'_>) -> Result<Box<dyn Pages>>;
}

pub trait Pages {
    /// Width and height in points and the rotation in degrees (0, 90, 180 or 270), as the page is shown.
    fn size(&self, page: u32) -> Result<([f64; 2], i32)>;
    /// The page as it is shown, on white.
    fn render(&self, page: u32, dpi: u32) -> Result<Raster>;
}

pub struct Raster {
    pub width: usize,
    pub height: usize,
    /// Red, green and blue of each pixel, from the top left corner.
    pub rgb: Vec<u8>,
}

impl Raster {
    pub(crate) fn pixel(&self, index: usize) -> [u8; 3] {
        [self.rgb[index * 3], self.rgb[index * 3 + 1], self.rgb[index * 3 + 2]]
    }
}

/// How places on a page map to pixels of its picture.
pub(crate) struct Geometry {
    pub dpi: u32,
    pub size: [usize; 2],
    page: [f64; 2],
    rotation: i32,
}

/// Draws a page at `dpi`, or lower when it has too many pixels.
pub(crate) fn render(pages: &dyn Pages, page: u32, dpi: u32) -> Result<(Geometry, Raster)> {
    let (size, rotation) = pages.size(page)?;
    let most = (MOST_PIXELS as f64 * 72.0 * 72.0 / (size[0] * size[1])).sqrt().floor();
    let mut dpi = dpi.min(most as u32).max(1);
    loop {
        let raster = pages.render(page, dpi)?;
        if raster.width * raster.height <= MOST_PIXELS || dpi == 1 {
            return Ok((Geometry { dpi, size: [raster.width, raster.height], page: size, rotation }, raster));
        }
        dpi -= 1;
    }
}

impl Geometry {
    #[cfg(test)]
    pub fn flat(size: [usize; 2]) -> Self {
        Self { dpi: 72, size, page: size.map(|v| v as f64), rotation: 0 }
    }

    /// The pixels `[x0, y0, x1, y1]` a box `[x0, y0, x1, y1]` of the page touches; PDF boxes count from the bottom left corner of the page
    /// before its rotation. `None` when there are none.
    pub fn pixels(&self, [x0, y0, x1, y1]: [f64; 4]) -> Option<[usize; 4]> {
        let [width, height] = self.page;
        let corners = [(x0, y0), (x0, y1), (x1, y0), (x1, y1)].map(|(x, y)| match self.rotation {
            90 => (y, x),
            180 => (width - x, y),
            270 => (width - y, height - x),
            _ => (x, height - y),
        });
        let [w, h] = self.size;
        let edge = |values: [f64; 4], scale: f64, most: usize| {
            let low = values.iter().fold(f64::INFINITY, |a, v| a.min(v * scale)).floor().clamp(0.0, most as f64);
            let high = values.iter().fold(f64::NEG_INFINITY, |a, v| a.max(v * scale)).ceil().clamp(0.0, most as f64);
            (low as usize, high as usize)
        };
        let (px0, px1) = edge(corners.map(|c| c.0), w as f64 / width, w);
        let (py0, py1) = edge(corners.map(|c| c.1), h as f64 / height, h);
        (px1 > px0 && py1 > py0).then_some([px0, py0, px1, py1])
    }

    /// The places in a picture of this size that lie in `area`.
    pub fn places(&self, [x0, y0, x1, y1]: [usize; 4]) -> impl Iterator<Item = usize> + use<> {
        let width = self.size[0];
        (y0..y1).flat_map(move |y| (x0..x1).map(move |x| y * width + x))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A box near the lower left corner of a page 100 by 200 points, before its rotation.
    #[test]
    fn a_box_follows_the_rotation_of_its_page() {
        let at = |rotation, page: [f64; 2]| {
            let size = page.map(|v| v as usize);
            Geometry { dpi: 72, size, page, rotation }.pixels([10.0, 20.0, 30.0, 25.0])
        };
        assert_eq!(at(0, [100.0, 200.0]), Some([10, 175, 30, 180]));
        assert_eq!(at(90, [200.0, 100.0]), Some([20, 10, 25, 30]));
        assert_eq!(at(180, [100.0, 200.0]), Some([70, 20, 90, 25]));
        assert_eq!(at(270, [200.0, 100.0]), Some([175, 70, 180, 90]));
    }

    #[test]
    fn a_box_outside_the_page_has_no_pixels() {
        let geometry = Geometry { dpi: 72, size: [100, 100], page: [100.0, 100.0], rotation: 0 };
        assert_eq!(geometry.pixels([120.0, 10.0, 130.0, 20.0]), None);
        assert_eq!(geometry.pixels([90.5, 10.0, 130.0, 20.0]), Some([90, 80, 100, 90]));
    }

    #[test]
    fn a_huge_page_is_drawn_smaller() {
        struct Huge;
        impl Pages for Huge {
            fn size(&self, _: u32) -> Result<([f64; 2], i32)> {
                Ok(([7200.0, 7200.0], 0))
            }
            fn render(&self, _: u32, dpi: u32) -> Result<Raster> {
                let side = 100 * dpi as usize;
                Ok(Raster { width: side, height: side, rgb: Vec::new() })
            }
        }
        assert_eq!(render(&Huge, 0, 72).unwrap().0.dpi, 34);
    }
}
