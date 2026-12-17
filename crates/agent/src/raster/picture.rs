//! PNG and JPEG images: decoded, EXIF orientation applied, sized from the
//! embedded density and resampled once onto the target page.

use std::io::Cursor;
use std::ops::Range;

use image::metadata::Orientation as ExifOrientation;
use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader};

use super::{Adjust, PageRaster, Placement, RasterRequest, guarded, invalid_document, luma, place};
use crate::error::AgentError;

/// Density assumed when the image does not declare one.
const DEFAULT_DPI: f64 = 96.0;
/// Densities outside this range are treated as missing.
const DPI_RANGE: std::ops::RangeInclusive<f64> = 1.0..=100_000.0;

pub(super) fn render(
    data: &[u8],
    request: &RasterRequest,
    adjust: &Adjust,
    on_page: &mut dyn FnMut(PageRaster) -> Result<(), AgentError>,
) -> Result<u32, AgentError> {
    super::select_pages(1, request.pages.as_deref())?;
    let picture = guarded("decoding the image", || {
        Picture::decode(data, request.color)
    })??;
    let placement = place(
        f64::from(picture.width) * 25.4 / picture.dpi_x,
        f64::from(picture.height) * 25.4 / picture.dpi_y,
        request,
        adjust,
    )?;
    on_page(picture.resample(&placement))?;
    Ok(1)
}

/// The image's natural size in millimetres after EXIF orientation, from
/// its embedded density (96 dpi when it declares none): the size its
/// pixels occupy at `dpi` in [`render`].
pub fn picture_size_mm(data: &[u8]) -> Result<(f64, f64), AgentError> {
    let picture = Picture::decode(data, false)?;
    Ok((
        f64::from(picture.width) * 25.4 / picture.dpi_x,
        f64::from(picture.height) * 25.4 / picture.dpi_y,
    ))
}

/// A decoded image composited onto white, 1 (gray) or 3 (RGB) channels.
struct Picture {
    width: u32,
    height: u32,
    channels: usize,
    pixels: Vec<u8>,
    dpi_x: f64,
    dpi_y: f64,
}

impl Picture {
    fn decode(data: &[u8], color: bool) -> Result<Self, AgentError> {
        let reader = ImageReader::new(Cursor::new(data))
            .with_guessed_format()
            .map_err(|err| invalid_document(format!("cannot read the image: {err}")))?;
        let format = reader.format();
        if !matches!(format, Some(ImageFormat::Png | ImageFormat::Jpeg)) {
            return Err(invalid_document(
                "unsupported image format; only PNG and JPEG are accepted",
            ));
        }
        // The default limits cap decoder allocations at 512 MiB.
        let mut decoder = reader
            .into_decoder()
            .map_err(|err| invalid_document(format!("cannot decode the image: {err}")))?;
        let orientation = decoder
            .orientation()
            .map_err(|err| invalid_document(format!("cannot read the image orientation: {err}")))?;
        let mut image = DynamicImage::from_decoder(decoder)
            .map_err(|err| invalid_document(format!("cannot decode the image: {err}")))?;
        image.apply_orientation(orientation);

        let density = match format {
            Some(ImageFormat::Png) => png_density(data),
            _ => jpeg_density(data),
        };
        let (mut dpi_x, mut dpi_y) = density
            .filter(|(x, y)| DPI_RANGE.contains(x) && DPI_RANGE.contains(y))
            .unwrap_or((DEFAULT_DPI, DEFAULT_DPI));
        if matches!(
            orientation,
            ExifOrientation::Rotate90
                | ExifOrientation::Rotate270
                | ExifOrientation::Rotate90FlipH
                | ExifOrientation::Rotate270FlipH
        ) {
            std::mem::swap(&mut dpi_x, &mut dpi_y);
        }

        let (width, height) = (image.width(), image.height());
        if width == 0 || height == 0 {
            return Err(invalid_document("the image is empty"));
        }
        let channels = if color { 3 } else { 1 };
        let pixels = match (image, color) {
            (DynamicImage::ImageLuma8(buffer), false) => buffer.into_raw(),
            (DynamicImage::ImageRgb8(buffer), true) => buffer.into_raw(),
            (DynamicImage::ImageRgb8(buffer), false) => compact(buffer.as_raw(), 3, color),
            (DynamicImage::ImageLuma8(buffer), true) => compact(buffer.as_raw(), 1, color),
            (DynamicImage::ImageLumaA8(buffer), _) => compact(buffer.as_raw(), 2, color),
            (DynamicImage::ImageRgba8(buffer), _) => compact(buffer.as_raw(), 4, color),
            (image, _) => compact(image.into_rgba8().as_raw(), 4, color),
        };
        Ok(Self {
            width,
            height,
            channels,
            pixels,
            dpi_x,
            dpi_y,
        })
    }

    /// Resamples onto the target page (white elsewhere) with a triangle
    /// filter widened for downscaling; 1:1 placements copy pixels exactly.
    fn resample(&self, placement: &Placement) -> PageRaster {
        let channels = self.channels;
        let (page_width, page_height) = (placement.width, placement.height);
        let mut data = vec![255u8; placement.pixels() * channels];

        // The rotated view: `rotate` turns the image 90° clockwise.
        let (view_width, view_height, view_dpi_x, view_dpi_y) = if placement.rotate {
            (self.height, self.width, self.dpi_y, self.dpi_x)
        } else {
            (self.width, self.height, self.dpi_x, self.dpi_y)
        };
        // Page pixels per view pixel.
        let scale_x = placement.scale_x * 25.4 / view_dpi_x;
        let scale_y = placement.scale_y * 25.4 / view_dpi_y;
        let columns = visible(placement.left, f64::from(view_width) * scale_x, page_width);
        let rows = visible(placement.top, f64::from(view_height) * scale_y, page_height);
        if columns.is_empty() || rows.is_empty() {
            return self.raster(placement, data);
        }
        let x_taps = Taps::new(columns.clone(), placement.left, scale_x, view_width);
        let y_taps = Taps::new(rows.clone(), placement.top, scale_y, view_height);
        let (first, last) = x_taps.span();

        let source_index = |x: usize, y: usize| -> usize {
            let index = if placement.rotate {
                (self.height as usize - 1 - x) * self.width as usize + y
            } else {
                y * self.width as usize + x
            };
            index * channels
        };
        let mut accumulated = vec![0f32; (last - first) * channels];
        for (row_index, y) in rows.enumerate() {
            accumulated.fill(0.0);
            for &(source_y, weight) in y_taps.of(row_index) {
                for x in first..last {
                    let source = source_index(x, source_y as usize);
                    let target = (x - first) * channels;
                    for channel in 0..channels {
                        accumulated[target + channel] +=
                            weight * f32::from(self.pixels[source + channel]);
                    }
                }
            }
            let row_start = y as usize * page_width as usize * channels;
            for (column_index, x) in columns.clone().enumerate() {
                let target = row_start + x as usize * channels;
                for channel in 0..channels {
                    let value: f32 = x_taps
                        .of(column_index)
                        .iter()
                        .map(|&(source_x, weight)| {
                            weight * accumulated[(source_x as usize - first) * channels + channel]
                        })
                        .sum();
                    data[target + channel] = value.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        self.raster(placement, data)
    }

    fn raster(&self, placement: &Placement, data: Vec<u8>) -> PageRaster {
        PageRaster {
            width: placement.width,
            height: placement.height,
            channels: self.channels as u8,
            data,
        }
    }
}

/// Page pixels covered by content starting at `offset` and `length` long.
fn visible(offset: f64, length: f64, page: u32) -> Range<u32> {
    let clamp = |value: f64| value.round().clamp(0.0, f64::from(page)) as u32;
    clamp(offset)..clamp(offset + length)
}

/// Source pixels and normalized weights for each target pixel of one axis.
struct Taps {
    /// Per target pixel, its range in `entries`.
    ranges: Vec<Range<usize>>,
    entries: Vec<(u32, f32)>,
}

impl Taps {
    /// `scale` is target pixels per source pixel; the source pixel `i`
    /// covers target pixels `offset + i * scale ..= offset + (i + 1) * scale`.
    fn new(targets: Range<u32>, offset: f64, scale: f64, source_len: u32) -> Self {
        let support = if scale < 1.0 { 1.0 / scale } else { 1.0 };
        let last = i64::from(source_len) - 1;
        let mut ranges = Vec::with_capacity(targets.len());
        let mut entries = Vec::new();
        for target in targets {
            let center = (f64::from(target) + 0.5 - offset) / scale - 0.5;
            let start = entries.len();
            let low = (center - support).floor() as i64 + 1;
            let high = (center + support).ceil() as i64 - 1;
            let mut total = 0.0;
            for i in low..=high {
                let weight = 1.0 - (i as f64 - center).abs() / support;
                if weight > 0.0 {
                    entries.push((i.clamp(0, last) as u32, weight as f32));
                    total += weight;
                }
            }
            if total > 0.0 {
                for entry in &mut entries[start..] {
                    entry.1 = (f64::from(entry.1) / total) as f32;
                }
            } else {
                entries.push(((center.round() as i64).clamp(0, last) as u32, 1.0));
            }
            ranges.push(start..entries.len());
        }
        Self { ranges, entries }
    }

    fn of(&self, target_index: usize) -> &[(u32, f32)] {
        &self.entries[self.ranges[target_index].clone()]
    }

    /// The smallest source range every target reads from.
    fn span(&self) -> (usize, usize) {
        let first = self.entries.iter().map(|e| e.0).min().unwrap_or(0) as usize;
        let last = self
            .entries
            .iter()
            .map(|e| e.0)
            .max()
            .map_or(0, |i| i as usize + 1);
        (first, last)
    }
}

/// Converts 8-bit pixels with `source_channels` (gray, gray + alpha, RGB,
/// RGBA) to gray or RGB composited onto white.
fn compact(source: &[u8], source_channels: usize, color: bool) -> Vec<u8> {
    let pixels = source.len() / source_channels;
    let mut out = Vec::with_capacity(pixels * if color { 3 } else { 1 });
    for pixel in source.chunks_exact(source_channels) {
        let (r, g, b, a) = match *pixel {
            [v] => (v, v, v, 255),
            [v, a] => (v, v, v, a),
            [r, g, b] => (r, g, b, 255),
            [r, g, b, a, ..] => (r, g, b, a),
            [] => (255, 255, 255, 255),
        };
        let over_white = |c: u8| -> u8 {
            ((u32::from(c) * u32::from(a) + 255 * u32::from(255 - a) + 127) / 255) as u8
        };
        let (r, g, b) = (over_white(r), over_white(g), over_white(b));
        if color {
            out.extend_from_slice(&[r, g, b]);
        } else {
            out.push(luma(r, g, b));
        }
    }
    out
}

/// Horizontal and vertical density from a PNG `pHYs` chunk in pixels per
/// metre.
fn png_density(data: &[u8]) -> Option<(f64, f64)> {
    let mut rest = data.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    while rest.len() >= 12 {
        let length = u32::from_be_bytes(rest[..4].try_into().ok()?) as usize;
        let kind = &rest[4..8];
        let body = rest.get(8..8 + length)?;
        match kind {
            b"pHYs" if length == 9 && body[8] == 1 => {
                let x = u32::from_be_bytes(body[..4].try_into().ok()?);
                let y = u32::from_be_bytes(body[4..8].try_into().ok()?);
                return Some((snap(f64::from(x) * 0.0254), snap(f64::from(y) * 0.0254)));
            }
            // pHYs must precede the image data.
            b"IDAT" | b"IEND" => return None,
            _ => {}
        }
        rest = rest.get(12 + length..)?;
    }
    None
}

/// Density from the JFIF APP0 segment (dots per inch or per centimetre).
fn jpeg_density(data: &[u8]) -> Option<(f64, f64)> {
    let mut rest = data.strip_prefix(&[0xFF, 0xD8])?;
    while rest.len() >= 4 && rest[0] == 0xFF {
        let marker = rest[1];
        // Start of scan: no more header segments.
        if marker == 0xDA {
            return None;
        }
        let length = usize::from(u16::from_be_bytes([rest[2], rest[3]]));
        let body = rest.get(4..2 + length)?;
        if marker == 0xE0 && body.len() >= 12 && body.starts_with(b"JFIF\0") {
            let x = f64::from(u16::from_be_bytes([body[8], body[9]]));
            let y = f64::from(u16::from_be_bytes([body[10], body[11]]));
            return match body[7] {
                1 => Some((x, y)),
                2 => Some((snap(x * 2.54), snap(y * 2.54))),
                _ => None,
            };
        }
        rest = rest.get(2 + length..)?;
    }
    None
}

/// Removes the rounding of densities stored in metric units, so 300 dpi
/// stored as 11811 pixels per metre is 300 again.
fn snap(dpi: f64) -> f64 {
    let rounded = dpi.round();
    if (dpi - rounded).abs() < 0.01 {
        rounded
    } else {
        dpi
    }
}

#[cfg(test)]
mod tests {
    use super::{Taps, jpeg_density, png_density};

    #[test]
    fn identity_taps_copy_pixels() {
        let taps = Taps::new(0..4, 0.0, 1.0, 4);
        for i in 0..4 {
            assert_eq!(taps.of(i), [(i as u32, 1.0)]);
        }
    }

    #[test]
    fn downscaling_averages_neighbours() {
        // Halving: each target reads a triangle over four source pixels.
        let taps = Taps::new(0..2, 0.0, 0.5, 4);
        let first: Vec<u32> = taps.of(0).iter().map(|e| e.0).collect();
        assert_eq!(first, [0, 0, 1, 2]);
        let sum: f32 = taps.of(1).iter().map(|e| e.1).sum();
        assert!((sum - 1.0).abs() < 1e-6);
    }

    #[test]
    fn densities_are_parsed() {
        // A minimal PNG chunk sequence: IHDR (13 bytes), pHYs.
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&[0; 13 + 4]);
        png.extend_from_slice(&9u32.to_be_bytes());
        png.extend_from_slice(b"pHYs");
        png.extend_from_slice(&11811u32.to_be_bytes());
        png.extend_from_slice(&7874u32.to_be_bytes());
        png.extend_from_slice(&[1, 0, 0, 0, 0]);
        assert_eq!(png_density(&png), Some((300.0, 200.0)));

        let jfif = |units: u8, x: u16, y: u16| {
            let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 16];
            jpeg.extend_from_slice(b"JFIF\0\x01\x01");
            jpeg.push(units);
            jpeg.extend_from_slice(&x.to_be_bytes());
            jpeg.extend_from_slice(&y.to_be_bytes());
            jpeg.extend_from_slice(&[0, 0, 0xFF, 0xDA]);
            jpeg
        };
        assert_eq!(jpeg_density(&jfif(1, 203, 203)), Some((203.0, 203.0)));
        assert_eq!(jpeg_density(&jfif(2, 100, 50)), Some((254.0, 127.0)));
        assert_eq!(jpeg_density(&jfif(0, 1, 1)), None);
        assert_eq!(jpeg_density(b"\xFF\xD8\xFF"), None);
        assert_eq!(png_density(b"\x89PNG\r\n\x1a\n\0\0\0\x09pHY"), None);
    }
}
