//! PWG Raster (PWG 5102.4) encoder: the format every IPP Everywhere printer
//! accepts. A stream is the sync word `RaS2` followed by pages; each page is
//! a 1796-byte header and the compressed lines.

use std::borrow::Cow;

use crate::raster::PageRaster;

pub(super) const SYNC: &[u8; 4] = b"RaS2";
pub(super) const HEADER_LEN: usize = 1796;

/// `pwg-raster-document-type-supported` values this encoder produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RasterType {
    /// 8-bit gray, 0 = black.
    Sgray8,
    /// 8-bit sRGB.
    Srgb8,
    /// 1-bit, 1 = black.
    Black1,
}

impl RasterType {
    pub(super) fn keyword(self) -> &'static str {
        match self {
            RasterType::Sgray8 => "sgray_8",
            RasterType::Srgb8 => "srgb_8",
            RasterType::Black1 => "black_1",
        }
    }

    fn bits_per_pixel(self) -> u32 {
        match self {
            RasterType::Sgray8 => 8,
            RasterType::Srgb8 => 24,
            RasterType::Black1 => 1,
        }
    }

    fn color_space(self) -> u32 {
        match self {
            RasterType::Sgray8 => 18,
            RasterType::Srgb8 => 19,
            RasterType::Black1 => 3,
        }
    }

    fn num_colors(self) -> u32 {
        match self {
            RasterType::Srgb8 => 3,
            RasterType::Sgray8 | RasterType::Black1 => 1,
        }
    }

    /// Compression unit: one pixel, or one byte for 1-bit rasters.
    fn unit(self) -> usize {
        match self {
            RasterType::Srgb8 => 3,
            RasterType::Sgray8 | RasterType::Black1 => 1,
        }
    }

    pub(super) fn bytes_per_line(self, width: u32) -> usize {
        (u64::from(width) * u64::from(self.bits_per_pixel())).div_ceil(8) as usize
    }
}

/// How the printer expects back sides of duplex sheets
/// (`pwg-raster-document-sheet-back`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SheetBack {
    Normal,
    Flipped,
    Rotated,
    ManualTumble,
}

impl SheetBack {
    pub(super) fn from_keyword(keyword: Option<&str>) -> Self {
        match keyword {
            Some("flipped") => SheetBack::Flipped,
            Some("rotated") => SheetBack::Rotated,
            Some("manual-tumble") => SheetBack::ManualTumble,
            _ => SheetBack::Normal,
        }
    }
}

/// Settings shared by every page of a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct JobSetup {
    pub raster_type: RasterType,
    pub dpi_x: u32,
    pub dpi_y: u32,
    /// Two-sided printing; `tumble` for short-edge binding.
    pub duplex: bool,
    pub tumble: bool,
    pub sheet_back: SheetBack,
    /// PWG media keyword, e.g. `iso_a4_210x297mm`; empty when custom.
    pub page_size_name: String,
}

/// The 1796-byte page header (all integers big-endian).
pub(super) fn page_header(setup: &JobSetup, width: u32, height: u32) -> Vec<u8> {
    let mut header = vec![0u8; HEADER_LEN];
    let mut put_str = |offset: usize, value: &str| {
        // 64-byte NUL-terminated strings.
        let bytes = value.as_bytes();
        let len = bytes.len().min(63);
        header[offset..offset + len].copy_from_slice(&bytes[..len]);
    };
    put_str(0, "PwgRaster");
    put_str(1732, &setup.page_size_name);
    let mut put = |offset: usize, value: u32| {
        header[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    };
    let points = |pixels: u32, dpi: u32| -> u32 {
        if dpi == 0 {
            0
        } else {
            ((u64::from(pixels) * 72 + u64::from(dpi) / 2) / u64::from(dpi)) as u32
        }
    };
    let kind = setup.raster_type;
    put(272, u32::from(setup.duplex));
    put(276, setup.dpi_x);
    put(280, setup.dpi_y);
    put(340, 1); // NumCopies: copies are a job attribute
    put(352, points(width, setup.dpi_x));
    put(356, points(height, setup.dpi_y));
    put(368, u32::from(setup.duplex && setup.tumble));
    put(372, width);
    put(376, height);
    put(384, if kind == RasterType::Black1 { 1 } else { 8 });
    put(388, kind.bits_per_pixel());
    put(392, kind.bytes_per_line(width) as u32);
    put(396, 0); // chunky pixels
    put(400, kind.color_space());
    put(420, kind.num_colors());
    put(452, 0); // TotalPageCount: unknown while streaming
    put(456, 1); // CrossFeedTransform
    put(460, 1); // FeedTransform
    put(480, 0x00FF_FFFF); // AlternatePrimary
    header
}

/// Appends one page (header and compressed lines) to `out`. `index` is the
/// 0-based page number in the stream; odd pages are back sides when duplex.
/// `page` is gray or RGB and is converted to `setup.raster_type`.
pub(super) fn encode_page(setup: &JobSetup, index: u32, page: &PageRaster, out: &mut Vec<u8>) {
    let kind = setup.raster_type;
    let mut pixels = convert(page, kind);
    let bytes_per_line = kind.bytes_per_line(page.width);
    let (flip_x, flip_y) = if setup.duplex && index % 2 == 1 {
        back_side_flips(setup)
    } else {
        (false, false)
    };
    if flip_x || flip_y {
        let data = pixels.to_mut();
        if flip_y {
            flip_vertically(data, bytes_per_line);
        }
        if flip_x && bytes_per_line > 0 {
            for line in data.chunks_exact_mut(bytes_per_line) {
                mirror_line(line, kind, page.width);
            }
        }
    }
    out.extend_from_slice(&page_header(setup, page.width, page.height));
    compress(&pixels, bytes_per_line, kind.unit(), out);
}

/// Converts a rendered page to the bytes of `kind`, rows unpadded; borrows
/// the page when it already has that layout.
fn convert(page: &PageRaster, kind: RasterType) -> Cow<'_, [u8]> {
    let gray = |rgb: &[u8; 3]| -> u8 {
        // Rec. 601 luma, as the raster module uses for 1-bit conversion.
        ((u32::from(rgb[0]) * 299 + u32::from(rgb[1]) * 587 + u32::from(rgb[2]) * 114 + 500) / 1000)
            as u8
    };
    match (kind, page.channels) {
        (RasterType::Sgray8, 1) | (RasterType::Srgb8, 3) => Cow::Borrowed(&page.data),
        (RasterType::Sgray8, _) => {
            Cow::Owned(page.data.as_chunks::<3>().0.iter().map(gray).collect())
        }
        (RasterType::Srgb8, _) => Cow::Owned(page.data.iter().flat_map(|&g| [g, g, g]).collect()),
        (RasterType::Black1, _) => {
            Cow::Owned(crate::raster::to_bitmap(page, crate::model::Halftone::Threshold).bits)
        }
    }
}

/// The back-side transform the printer expects, as (mirror horizontally,
/// mirror vertically), following CUPS' `ipptransform`: `flipped` mirrors
/// vertically for long-edge and horizontally for short-edge binding;
/// `rotated` turns long-edge back sides by 180°; `manual-tumble` turns
/// short-edge back sides by 180°.
fn back_side_flips(setup: &JobSetup) -> (bool, bool) {
    match (setup.sheet_back, setup.tumble) {
        (SheetBack::Normal, _) => (false, false),
        (SheetBack::Flipped, false) => (false, true),
        (SheetBack::Flipped, true) => (true, false),
        (SheetBack::Rotated, false) | (SheetBack::ManualTumble, true) => (true, true),
        (SheetBack::Rotated, true) | (SheetBack::ManualTumble, false) => (false, false),
    }
}

fn flip_vertically(data: &mut [u8], bytes_per_line: usize) {
    if bytes_per_line == 0 {
        return;
    }
    let rows = data.len() / bytes_per_line;
    for row in 0..rows / 2 {
        let (top, bottom) = data.split_at_mut((rows - 1 - row) * bytes_per_line);
        top[row * bytes_per_line..(row + 1) * bytes_per_line]
            .swap_with_slice(&mut bottom[..bytes_per_line]);
    }
}

fn mirror_line(line: &mut [u8], kind: RasterType, width: u32) {
    match kind {
        RasterType::Sgray8 => line.reverse(),
        RasterType::Srgb8 => {
            line.reverse();
            for pixel in line.as_chunks_mut::<3>().0 {
                pixel.swap(0, 2);
            }
        }
        RasterType::Black1 => {
            let width = width as usize;
            let mut mirrored = vec![0u8; line.len()];
            for x in 0..width {
                if line[x / 8] & (0x80 >> (x % 8)) != 0 {
                    let target = width - 1 - x;
                    mirrored[target / 8] |= 0x80 >> (target % 8);
                }
            }
            line.copy_from_slice(&mirrored);
        }
    }
}

/// PWG/CUPS raster line compression: each group of identical lines is a
/// repeat byte (additional copies, 0..=255) followed by the line as runs:
/// a control byte 0..=127 repeats the next unit `control + 1` times; a
/// control byte 129..=255 is followed by `257 - control` literal units.
pub(super) fn compress(data: &[u8], bytes_per_line: usize, unit: usize, out: &mut Vec<u8>) {
    if bytes_per_line == 0 {
        return;
    }
    let mut lines = data.chunks_exact(bytes_per_line).peekable();
    while let Some(line) = lines.next() {
        let mut repeats = 0u8;
        while repeats < u8::MAX && lines.peek() == Some(&line) {
            lines.next();
            repeats += 1;
        }
        out.push(repeats);
        compress_line(line, unit, out);
    }
}

fn compress_line(line: &[u8], unit: usize, out: &mut Vec<u8>) {
    let units: Vec<&[u8]> = line.chunks(unit).collect();
    let count = units.len();
    let mut i = 0;
    while i < count {
        // Run of identical units.
        let mut run = 1;
        while i + run < count && run < 128 && units[i + run] == units[i] {
            run += 1;
        }
        if run > 1 || i + 1 == count {
            out.push((run - 1) as u8);
            out.extend_from_slice(units[i]);
            i += run;
            continue;
        }
        // Literal units until two identical neighbours start a run.
        let start = i;
        let mut literal = 1;
        while start + literal < count
            && literal < 128
            && !(start + literal + 1 < count
                && units[start + literal] == units[start + literal + 1])
        {
            literal += 1;
        }
        if literal == 1 {
            out.push(0);
        } else {
            out.push((257 - literal) as u8);
        }
        for unit_bytes in &units[start..start + literal] {
            out.extend_from_slice(unit_bytes);
        }
        i += literal;
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Reference decoder written from the specification.
    pub(in crate::ipp) fn decompress(
        mut input: &[u8],
        bytes_per_line: usize,
        unit: usize,
        height: usize,
    ) -> (Vec<u8>, usize) {
        let start_len = input.len();
        let mut out = Vec::with_capacity(bytes_per_line * height);
        while out.len() < bytes_per_line * height {
            let repeat = usize::from(input[0]) + 1;
            input = &input[1..];
            let mut line = Vec::with_capacity(bytes_per_line);
            while line.len() < bytes_per_line {
                let control = input[0];
                input = &input[1..];
                if control <= 127 {
                    let value = &input[..unit];
                    for _ in 0..=control {
                        line.extend_from_slice(value);
                    }
                    input = &input[unit..];
                } else {
                    assert_ne!(control, 128, "control byte 128 is not produced");
                    let n = (257 - usize::from(control)) * unit;
                    line.extend_from_slice(&input[..n]);
                    input = &input[n..];
                }
            }
            assert_eq!(line.len(), bytes_per_line, "a run crossed the line end");
            for _ in 0..repeat {
                out.extend_from_slice(&line);
            }
        }
        (out, start_len - input.len())
    }

    #[test]
    fn compresses_runs_literals_and_repeated_lines() {
        // Line: 4 x 0xFF, 0x01 0x02 0x03, 2 x 0x00; three identical lines.
        let line = [0xFF, 0xFF, 0xFF, 0xFF, 0x01, 0x02, 0x03, 0x00, 0x00];
        let data: Vec<u8> = line.iter().copied().cycle().take(line.len() * 3).collect();
        let mut out = Vec::new();
        compress(&data, line.len(), 1, &mut out);
        assert_eq!(
            out,
            [2, 3, 0xFF, 254, 0x01, 0x02, 0x03, 1, 0x00],
            "repeat 2, run of 4, literal of 3, run of 2"
        );
    }

    #[test]
    fn single_trailing_unit_is_a_run_of_one() {
        let mut out = Vec::new();
        compress(&[7, 7, 9], 3, 1, &mut out);
        assert_eq!(out, [0, 1, 7, 0, 9]);
    }

    #[test]
    fn rgb_units_are_three_bytes() {
        let line = [1, 2, 3, 1, 2, 3, 1, 2, 3, 9, 9, 9];
        let mut out = Vec::new();
        compress(&line, line.len(), 3, &mut out);
        assert_eq!(out, [0, 2, 1, 2, 3, 0, 9, 9, 9]);
    }

    #[test]
    fn long_runs_and_many_lines_split_at_the_limits() {
        // 300 white pixels per line, 600 identical lines.
        let data = vec![0xFFu8; 300 * 600];
        let mut out = Vec::new();
        compress(&data, 300, 1, &mut out);
        let line = [127, 0xFF, 127, 0xFF, 43, 0xFF];
        let mut expected = Vec::new();
        for repeat in [255u8, 255, 87] {
            expected.push(repeat);
            expected.extend_from_slice(&line);
        }
        assert_eq!(out, expected);
        assert_eq!(decompress(&out, 300, 1, 600).0, data);
    }

    #[test]
    fn round_trips_pseudo_random_lines() {
        let mut state = 0x1234_5678u32;
        let mut data = Vec::new();
        for row in 0..97 {
            for _ in 0..(301 * 3) {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                // Mix noise with long runs and repeated rows.
                let value = if row % 3 == 0 {
                    0x80
                } else {
                    ((state >> 16) % 4) as u8 * 85
                };
                data.push(value);
            }
        }
        for unit in [1, 3] {
            let mut out = Vec::new();
            compress(&data, 301 * 3, unit, &mut out);
            let (decoded, used) = decompress(&out, 301 * 3, unit, 97);
            assert_eq!(decoded, data);
            assert_eq!(used, out.len());
        }
    }

    fn setup(kind: RasterType) -> JobSetup {
        JobSetup {
            raster_type: kind,
            dpi_x: 300,
            dpi_y: 600,
            duplex: true,
            tumble: true,
            sheet_back: SheetBack::Normal,
            page_size_name: "iso_a4_210x297mm".to_owned(),
        }
    }

    fn be(header: &[u8], offset: usize) -> u32 {
        u32::from_be_bytes(header[offset..offset + 4].try_into().unwrap())
    }

    #[test]
    fn header_fields_follow_pwg_5102_4() {
        let header = page_header(&setup(RasterType::Srgb8), 2480, 7016);
        assert_eq!(header.len(), 1796);
        assert_eq!(&header[..10], b"PwgRaster\0");
        assert_eq!(be(&header, 272), 1, "Duplex");
        assert_eq!(
            (be(&header, 276), be(&header, 280)),
            (300, 600),
            "HWResolution"
        );
        assert_eq!(be(&header, 340), 1, "NumCopies");
        assert_eq!((be(&header, 352), be(&header, 356)), (595, 842), "PageSize");
        assert_eq!(be(&header, 368), 1, "Tumble");
        assert_eq!((be(&header, 372), be(&header, 376)), (2480, 7016));
        assert_eq!(be(&header, 384), 8, "BitsPerColor");
        assert_eq!(be(&header, 388), 24, "BitsPerPixel");
        assert_eq!(be(&header, 392), 2480 * 3, "BytesPerLine");
        assert_eq!(be(&header, 396), 0, "ColorOrder chunky");
        assert_eq!(be(&header, 400), 19, "ColorSpace sRGB");
        assert_eq!(be(&header, 420), 3, "NumColors");
        assert_eq!((be(&header, 456), be(&header, 460)), (1, 1), "transforms");
        assert_eq!(be(&header, 480), 0x00FF_FFFF, "AlternatePrimary");
        assert_eq!(&header[1732..1749], b"iso_a4_210x297mm\0");

        let gray = page_header(&setup(RasterType::Sgray8), 10, 10);
        assert_eq!((be(&gray, 384), be(&gray, 388), be(&gray, 392)), (8, 8, 10));
        assert_eq!((be(&gray, 400), be(&gray, 420)), (18, 1));
        let black = page_header(&setup(RasterType::Black1), 10, 10);
        assert_eq!(
            (be(&black, 384), be(&black, 388), be(&black, 392)),
            (1, 1, 2)
        );
        assert_eq!(be(&black, 400), 3);
    }

    #[test]
    fn converts_gray_to_rgb_and_back() {
        let gray = PageRaster {
            width: 2,
            height: 1,
            channels: 1,
            data: vec![0, 200],
        };
        assert_eq!(*convert(&gray, RasterType::Srgb8), [0, 0, 0, 200, 200, 200]);
        let rgb = PageRaster {
            width: 2,
            height: 1,
            channels: 3,
            data: vec![255, 0, 0, 255, 255, 255],
        };
        assert_eq!(*convert(&rgb, RasterType::Sgray8), [76, 255]);
        assert!(matches!(convert(&rgb, RasterType::Srgb8), Cow::Borrowed(_)));
    }

    #[test]
    fn back_sides_follow_the_sheet_back_rule() {
        let page = PageRaster {
            width: 2,
            height: 2,
            channels: 1,
            data: vec![1, 2, 3, 4],
        };
        let decode = |setup: &JobSetup, index: u32| {
            let mut out = Vec::new();
            encode_page(setup, index, &page, &mut out);
            decompress(&out[HEADER_LEN..], 2, 1, 2).0
        };
        let mut s = setup(RasterType::Sgray8);
        s.sheet_back = SheetBack::Rotated;
        s.tumble = false;
        assert_eq!(
            decode(&s, 0),
            [1, 2, 3, 4],
            "front sides are never transformed"
        );
        assert_eq!(decode(&s, 1), [4, 3, 2, 1]);
        s.sheet_back = SheetBack::Flipped;
        assert_eq!(
            decode(&s, 1),
            [3, 4, 1, 2],
            "flipped, long edge: vertical mirror"
        );
        s.tumble = true;
        assert_eq!(
            decode(&s, 1),
            [2, 1, 4, 3],
            "flipped, short edge: horizontal mirror"
        );
        s.sheet_back = SheetBack::ManualTumble;
        assert_eq!(decode(&s, 1), [4, 3, 2, 1]);
        s.duplex = false;
        assert_eq!(decode(&s, 1), [1, 2, 3, 4], "simplex: no back sides");
    }

    #[test]
    fn mirrors_one_bit_lines() {
        let mut line = [0b1100_0000, 0b1000_0000];
        mirror_line(&mut line, RasterType::Black1, 9);
        assert_eq!(line, [0b1000_0001, 0b1000_0000]);
        let mut rgb = [1, 2, 3, 4, 5, 6];
        mirror_line(&mut rgb, RasterType::Srgb8, 2);
        assert_eq!(rgb, [4, 5, 6, 1, 2, 3]);
    }
}
