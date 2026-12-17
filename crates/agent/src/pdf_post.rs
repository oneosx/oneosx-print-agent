//! Post-processing of PDF documents with `lopdf`:
//!
//! - [`calibrate_pdf`] applies a printer's calibration to every page as one
//!   content transform (`q a b c d e f cm … Q`): the page is scaled about
//!   its top-left corner, moved by the offsets (positive x right, positive y
//!   down the page) and, for `rotate180`, turned upside down about its
//!   centre — the same placement the raster path applies;
//! - [`image_to_pdf`] turns an image into a one-page PDF of its physical
//!   size and applies the calibration, for PDF printers whose calibration
//!   moves content;
//! - [`crop_continuous`] crops the page boxes to the bottom of the content
//!   (found by rendering the page at 36 dpi) plus 2 mm, for HTML and
//!   templates laid out on a continuous roll;
//! - [`chrome_html`] and [`compose_chrome`] draw a job's header and footer
//!   in the page margins: a second HTML document with one overlay page per
//!   body page, composed over the body page as Form XObjects.

use std::collections::HashMap;
use std::io::Cursor;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::error::{AgentError, ErrorCode};
use crate::model::{Calibration, Margins};
use crate::raster::{self, RasterRequest, TargetPage};
use crate::render::HtmlPage;
use crate::system::Document as PrintDocument;

/// Blank paper kept below the content when cropping, in millimetres.
const CROP_TRAILER_MM: f64 = 2.0;
/// Resolution the page is rendered at to find its content bottom.
const CROP_DPI: u16 = 36;
/// PDF points per millimetre.
const POINTS_PER_MM: f64 = 72.0 / 25.4;
/// Upper bound for one page's decompressed content streams.
const MAX_CONTENT_BYTES: usize = 64 * 1024 * 1024;
/// JPEG quality of the image in a one-page PDF.
const IMAGE_JPEG_QUALITY: u8 = 92;

fn invalid_document(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::InvalidDocument, message)
}

fn internal(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::Internal, message)
}

fn load(pdf: &[u8]) -> Result<Document, AgentError> {
    Document::load_mem(pdf)
        .map_err(|err| invalid_document(format!("the PDF cannot be read: {err}")))
}

fn save(document: &mut Document) -> Result<Vec<u8>, AgentError> {
    let mut out = Vec::new();
    document
        .save_to(&mut out)
        .map_err(|err| internal(format!("cannot write the PDF: {err}")))?;
    Ok(out)
}

/// Number of pages of a PDF, as the raster path counts them.
pub(crate) fn page_count(pdf: &[u8]) -> Result<u32, AgentError> {
    let document = std::panic::catch_unwind(|| hayro::hayro_syntax::Pdf::new(pdf.to_vec()))
        .map_err(|_| AgentError::new(ErrorCode::RenderFailed, "reading the PDF failed"))?;
    let document = document.map_err(|err| match err {
        hayro::hayro_syntax::LoadPdfError::Decryption(_) => {
            invalid_document("the PDF is encrypted; remove the password and try again")
        }
        hayro::hayro_syntax::LoadPdfError::Invalid => {
            invalid_document("the PDF data cannot be read")
        }
    })?;
    let pages = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| document.pages()))
        .map_err(|_| AgentError::new(ErrorCode::RenderFailed, "reading the PDF failed"))?;
    let count = u32::try_from(pages.len()).unwrap_or(u32::MAX);
    if count == 0 {
        return Err(invalid_document("the PDF has no pages"));
    }
    Ok(count)
}

/// A page box (`MediaBox` or `CropBox`) as `[llx, lly, urx, ury]` in points,
/// inherited from the page tree when the page does not set it.
fn page_box(document: &Document, page_id: ObjectId, key: &[u8]) -> Option<[f64; 4]> {
    let mut id = page_id;
    for _ in 0..32 {
        let page = document.get_dictionary(id).ok()?;
        if let Ok(value) = page.get(key) {
            let value = match value {
                Object::Reference(reference) => document.get_object(*reference).ok()?,
                other => other,
            };
            if let Ok(items) = value.as_array()
                && items.len() == 4
            {
                let mut box_ = [0.0f64; 4];
                for (slot, item) in box_.iter_mut().zip(items) {
                    *slot = item.as_float_f64().ok()?;
                }
                return Some(box_);
            }
        }
        id = page.get(b"Parent").and_then(Object::as_reference).ok()?;
    }
    None
}

/// Sets `key` on a page to `[llx, lly, urx, ury]`.
fn set_page_box(page: &mut Dictionary, key: &str, values: [f64; 4]) {
    page.set(
        key,
        values.into_iter().map(Object::Real).collect::<Vec<_>>(),
    );
}

/// The calibration matrix `[a b c d e f]` for a page with its lower-left
/// corner at (`llx`, `lly`) and size `width` x `height` points.
///
/// The page is scaled about its top-left corner, moved right by `offsetX`
/// and down by `offsetY`, then turned 180° about its centre for
/// `rotate180`.
fn calibration_matrix(
    calibration: &Calibration,
    llx: f64,
    lly: f64,
    width: f64,
    height: f64,
) -> [f64; 6] {
    let sx = f64::from(calibration.scale_x_percent) / 100.0;
    let sy = f64::from(calibration.scale_y_percent) / 100.0;
    // Positive offsetY moves content down the page: away from its top.
    let dx = f64::from(calibration.offset_x_mm) * POINTS_PER_MM;
    let dy = f64::from(calibration.offset_y_mm) * POINTS_PER_MM;
    let e = llx * (1.0 - sx) + dx;
    let f = lly * (1.0 - sy) + height * (1.0 - sy) - dy;
    if calibration.rotate180 {
        // x' = 2·llx + width − x, y' = 2·lly + height − y.
        [
            -sx,
            0.0,
            0.0,
            -sy,
            2.0 * llx + width - e,
            2.0 * lly + height - f,
        ]
    } else {
        [sx, 0.0, 0.0, sy, e, f]
    }
}

fn format_matrix(matrix: [f64; 6]) -> String {
    format!(
        "{} {} {} {} {} {}",
        matrix[0], matrix[1], matrix[2], matrix[3], matrix[4], matrix[5]
    )
}

/// Applies `calibration` to every page of `pdf` as a content transform.
/// Pages are unchanged when the calibration does not move content.
pub(crate) fn calibrate_pdf(pdf: &[u8], calibration: &Calibration) -> Result<Vec<u8>, AgentError> {
    if !calibration.moves_content() {
        return Ok(pdf.to_vec());
    }
    let mut document = load(pdf)?;
    let pages: Vec<ObjectId> = document.get_pages().values().copied().collect();
    for page_id in pages {
        let Some([llx, lly, urx, ury]) = page_box(&document, page_id, b"MediaBox") else {
            return Err(invalid_document("a PDF page has no MediaBox"));
        };
        let matrix = calibration_matrix(calibration, llx, lly, urx - llx, ury - lly);
        let content = document
            .get_page_content_with_limit(page_id, MAX_CONTENT_BYTES)
            .map_err(|err| invalid_document(format!("a PDF page cannot be read: {err}")))?;
        let mut wrapped = Vec::with_capacity(content.len() + 96);
        wrapped.extend_from_slice(format!("q {} cm\n", format_matrix(matrix)).as_bytes());
        wrapped.extend_from_slice(&content);
        wrapped.extend_from_slice(b"\nQ\n");
        let mut stream = Stream::new(Dictionary::new(), wrapped);
        // Compression only shrinks the file; a failure keeps it plain.
        let _ = stream.compress();
        let content_id = document.add_object(stream);
        let page = document
            .get_dictionary_mut(page_id)
            .map_err(|err| invalid_document(format!("a PDF page cannot be read: {err}")))?;
        page.set("Contents", content_id);
    }
    save(&mut document)
}

/// Turns `image` (PNG or JPEG) into a one-page PDF of its physical size with
/// `calibration` applied.
pub(crate) fn image_to_pdf(image: &[u8], calibration: &Calibration) -> Result<Vec<u8>, AgentError> {
    let (width_mm, height_mm) = raster::picture_size_mm(image)?;
    let pixels = decode_image(image)?;
    let (width, height) = (pixels.width(), pixels.height());
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, IMAGE_JPEG_QUALITY)
        .encode_image(&pixels)
        .map_err(|err| invalid_document(format!("cannot encode the image: {err}")))?;

    let width_pt = width_mm * POINTS_PER_MM;
    let height_pt = height_mm * POINTS_PER_MM;
    let mut document = Document::with_version("1.4");
    let pages_id = document.new_object_id();
    let image_id = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(width),
            "Height" => i64::from(height),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
        },
        jpeg,
    ));
    let matrix = calibration_matrix(calibration, 0.0, 0.0, width_pt, height_pt);
    let content = format!(
        "q {} cm\n{} 0 0 {} 0 0 cm\n/Im0 Do\nQ\n",
        format_matrix(matrix),
        width_pt,
        height_pt
    );
    let content_id = document.add_object(Stream::new(Dictionary::new(), content.into_bytes()));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![
            0.into(),
            0.into(),
            Object::Real(width_pt),
            Object::Real(height_pt),
        ],
        "Resources" => dictionary! {
            "XObject" => dictionary! { "Im0" => image_id },
        },
        "Contents" => content_id,
    });
    document.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        },
    );
    let catalog_id = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog_id);
    save(&mut document)
}

/// Decodes a PNG or JPEG, applies its EXIF orientation and composites it on
/// white as RGB.
fn decode_image(data: &[u8]) -> Result<image::RgbImage, AgentError> {
    use image::ImageDecoder as _;
    let reader = image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|err| invalid_document(format!("cannot read the image: {err}")))?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|err| invalid_document(format!("cannot decode the image: {err}")))?;
    let orientation = decoder
        .orientation()
        .map_err(|err| invalid_document(format!("cannot read the image orientation: {err}")))?;
    let mut image = image::DynamicImage::from_decoder(decoder)
        .map_err(|err| invalid_document(format!("cannot decode the image: {err}")))?;
    image.apply_orientation(orientation);
    let rgba = image.to_rgba8();
    let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
    for (target, source) in rgb.pixels_mut().zip(rgba.pixels()) {
        let alpha = u32::from(source[3]);
        for channel in 0..3 {
            let blended = (u32::from(source[channel]) * alpha + 255 * (255 - alpha) + 127) / 255;
            target[channel] = blended as u8;
        }
    }
    Ok(rgb)
}

/// The bottom of every page's content in millimetres from the page top
/// (0 for a blank page), found by rendering the pages at 36 dpi. Each page
/// keeps its own height on a roll of the widest page.
fn content_bottoms(document: &Document, pdf: &[u8]) -> Result<Vec<f64>, AgentError> {
    let pages: Vec<ObjectId> = document.get_pages().values().copied().collect();
    if pages.is_empty() {
        return Err(invalid_document("the PDF has no pages"));
    }
    let mut widest = 0.0f64;
    for &page_id in &pages {
        let Some(box_) = page_box(document, page_id, b"MediaBox") else {
            return Err(invalid_document("a PDF page has no MediaBox"));
        };
        widest = widest.max((box_[2] - box_[0]) * 25.4 / 72.0);
    }
    if widest <= 0.0 {
        return Err(invalid_document("a PDF page has no usable size"));
    }
    let request = RasterRequest {
        dpi_x: CROP_DPI,
        dpi_y: CROP_DPI,
        page: TargetPage {
            width_mm: widest as f32,
            height_mm: None,
        },
        orientation: None,
        scale: crate::model::Scale::Actual,
        pages: None,
        color: false,
    };
    let mut bottoms: Vec<f64> = Vec::with_capacity(pages.len());
    let source = PrintDocument::Pdf(pdf.to_vec());
    raster::render_pages(&source, &request, &mut |page| {
        bottoms.push(content_bottom_mm(&page, CROP_DPI));
        Ok(())
    })?;
    if bottoms.len() != pages.len() {
        return Err(internal("the PDF pages could not be rendered"));
    }
    Ok(bottoms)
}

/// Crops every page's boxes to the top `height_mm`. Pages are rendered a
/// little taller for templates so that WebKit engines, whose page box is
/// slightly smaller than the requested size, do not add a blank page after
/// a block that fills a page exactly; the extra bottom is cut off here.
pub(crate) fn crop_top(pdf: &[u8], height_mm: f64) -> Result<Vec<u8>, AgentError> {
    let mut document = load(pdf)?;
    let pages: Vec<ObjectId> = document.get_pages().values().copied().collect();
    let keep = height_mm * POINTS_PER_MM;
    let mut changed = false;
    for page_id in pages {
        let Some(box_) = page_box(&document, page_id, b"MediaBox") else {
            return Err(invalid_document("a PDF page has no MediaBox"));
        };
        let height = box_[3] - box_[1];
        if keep >= height - 0.01 {
            continue;
        }
        changed = true;
        let new_box = [box_[0], box_[3] - keep.max(1.0), box_[2], box_[3]];
        let page = document
            .get_dictionary_mut(page_id)
            .map_err(|err| invalid_document(format!("a PDF page cannot be read: {err}")))?;
        set_page_box(page, "MediaBox", new_box);
        if page.get(b"CropBox").is_ok() {
            set_page_box(page, "CropBox", new_box);
        }
    }
    if !changed {
        return Ok(pdf.to_vec());
    }
    save(&mut document)
}

/// Removes the pages after the last one with content: WebKit engines add a
/// blank page after a block that fills a page exactly.
pub(crate) fn trim_trailing_blank_pages(pdf: &[u8]) -> Result<Vec<u8>, AgentError> {
    let mut document = load(pdf)?;
    let bottoms = content_bottoms(&document, pdf)?;
    let Some(last) = bottoms.iter().rposition(|bottom| *bottom > 0.0) else {
        // Nothing at all: leave the pages as they are.
        return Ok(pdf.to_vec());
    };
    let total = bottoms.len();
    if last + 1 == total {
        return Ok(pdf.to_vec());
    }
    let trailing: Vec<u32> = ((last + 2) as u32..=total as u32).collect();
    document.delete_pages(&trailing);
    save(&mut document)
}

/// Crops every page's boxes to the bottom of its content plus 2 mm: the
/// trailing blank space of a page laid out on a continuous roll is removed,
/// and trailing blank pages are dropped. Content is found by rendering the
/// pages at 36 dpi.
pub(crate) fn crop_continuous(pdf: &[u8]) -> Result<Vec<u8>, AgentError> {
    let mut document = load(pdf)?;
    let pages: Vec<ObjectId> = document.get_pages().values().copied().collect();
    let mut boxes = Vec::with_capacity(pages.len());
    for &page_id in &pages {
        let Some(box_) = page_box(&document, page_id, b"MediaBox") else {
            return Err(invalid_document("a PDF page has no MediaBox"));
        };
        boxes.push(box_);
    }
    let bottoms = content_bottoms(&document, pdf)?;
    // Trailing blank pages are dropped; a document without any content
    // keeps its pages.
    let kept = match bottoms.iter().rposition(|bottom| *bottom > 0.0) {
        Some(last) => last + 1,
        None => pages.len(),
    };
    if kept < pages.len() {
        let trailing: Vec<u32> = ((kept + 1) as u32..=pages.len() as u32).collect();
        document.delete_pages(&trailing);
    }
    for (&page_id, (box_, bottom_mm)) in pages.iter().zip(boxes.iter().zip(bottoms)).take(kept) {
        let height = box_[3] - box_[1];
        let keep = ((bottom_mm + CROP_TRAILER_MM) * POINTS_PER_MM).clamp(1.0, height.max(1.0));
        let new_box = [box_[0], box_[3] - keep, box_[2], box_[3]];
        let page = document
            .get_dictionary_mut(page_id)
            .map_err(|err| invalid_document(format!("a PDF page cannot be read: {err}")))?;
        set_page_box(page, "MediaBox", new_box);
        if page.get(b"CropBox").is_ok() {
            set_page_box(page, "CropBox", new_box);
        }
    }
    save(&mut document)
}

/// Height of the lowest content row of `page` in millimetres from the page
/// top; 0 for a blank page.
fn content_bottom_mm(page: &raster::PageRaster, dpi: u16) -> f64 {
    let width = page.width as usize;
    let channels = usize::from(page.channels.max(1));
    let row_len = width * channels;
    let last = page
        .data
        .chunks_exact(row_len.max(1))
        .rposition(|row| row.iter().any(|&value| value < 255))
        .map_or(0, |row| row + 1);
    f64::from(last as u32) * 25.4 / f64::from(dpi)
}

/// The overlay HTML of a job's header and footer: one full-page `.page` per
/// body page with the header band centred in the top margin and the footer
/// band in the bottom margin, full width minus the left and right margins.
/// `{{page}}` and `{{pages}}` become the page number and count.
pub(crate) fn chrome_html(
    page: HtmlPage,
    chrome: &crate::document::HtmlChrome,
    pages: u32,
) -> String {
    let width = page.width_mm;
    let height = page.height_mm;
    let margins = &chrome.margins;
    let body_width = width - margins.left - margins.right;
    let header = match &chrome.header {
        Some(snippet) => js_string(snippet),
        None => "null".to_owned(),
    };
    let footer = match &chrome.footer {
        Some(snippet) => js_string(snippet),
        None => "null".to_owned(),
    };
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><style>\
@page{{size:{width}mm {height}mm;margin:0}}\
html,body{{margin:0;padding:0}}\
*{{box-sizing:border-box;-webkit-print-color-adjust:exact;print-color-adjust:exact}}\
.page{{position:relative;width:{width}mm;height:{height}mm;overflow:hidden;break-after:page}}\
.band{{position:absolute;left:{left}mm;width:{body_width}mm;display:flex;flex-direction:column;justify-content:center;overflow:hidden}}\
.band>*{{flex:none}}\
.header{{top:0;height:{top}mm}}\
.footer{{bottom:0;height:{bottom}mm}}\
</style></head><body><script>\
(function(){{\
var header={header},footer={footer},pages={pages};\
function fill(html,page){{return html.split('{{{{page}}}}').join(String(page)).split('{{{{pages}}}}').join(String(pages));}}\
for(var i=1;i<=pages;i++){{\
var page=document.createElement('div');page.className='page';\
if(header){{var h=document.createElement('div');h.className='band header';h.innerHTML=fill(header,i);page.appendChild(h);}}\
if(footer){{var f=document.createElement('div');f.className='band footer';f.innerHTML=fill(footer,i);page.appendChild(f);}}\
document.body.appendChild(page);\
}}\
}})();\
</script></body></html>",
        left = margins.left,
        top = margins.top,
        bottom = margins.bottom,
    )
}

/// A string as a JavaScript literal that cannot end the `<script>` element.
fn js_string(text: &str) -> String {
    serde_json::to_string(text)
        .unwrap_or_else(|_| "\"\"".to_owned())
        .replace('<', "\\u003c")
}

/// Composes each body page with the matching overlay page of `overlay`:
/// a full page holding the overlay page and the body page as a Form XObject
/// translated by the left and bottom margins.
pub(crate) fn compose_chrome(
    body: &[u8],
    overlay: &[u8],
    margins: &Margins,
) -> Result<Vec<u8>, AgentError> {
    let body_doc = load(body)?;
    let overlay_doc = load(overlay)?;
    let body_pages: Vec<ObjectId> = body_doc.get_pages().values().copied().collect();
    let overlay_pages: Vec<ObjectId> = overlay_doc.get_pages().values().copied().collect();
    if body_pages.is_empty() {
        return Err(invalid_document("the body PDF has no pages"));
    }
    let Some(&last_overlay) = overlay_pages.last() else {
        return Err(invalid_document("the overlay PDF has no pages"));
    };
    let left = f64::from(margins.left) * POINTS_PER_MM;
    let bottom = f64::from(margins.bottom) * POINTS_PER_MM;

    let mut out = Document::with_version("1.4");
    let pages_id = out.new_object_id();
    let mut kids = Vec::with_capacity(body_pages.len());
    for (index, &body_id) in body_pages.iter().enumerate() {
        let overlay_id = overlay_pages.get(index).copied().unwrap_or(last_overlay);
        let Some([ox, oy, ox2, oy2]) = page_box(&overlay_doc, overlay_id, b"MediaBox") else {
            return Err(invalid_document("an overlay page has no MediaBox"));
        };
        let body_form = form_xobject(&mut out, &body_doc, body_id)?;
        let overlay_form = form_xobject(&mut out, &overlay_doc, overlay_id)?;
        let content =
            format!("q 1 0 0 1 {left} {bottom} cm /Body Do Q\nq 1 0 0 1 0 0 cm /Overlay Do Q\n");
        let mut stream = Stream::new(Dictionary::new(), content.into_bytes());
        let _ = stream.compress();
        let content_id = out.add_object(stream);
        let page_id = out.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![
                Object::Real(ox),
                Object::Real(oy),
                Object::Real(ox2),
                Object::Real(oy2),
            ],
            "Resources" => dictionary! {
                "XObject" => dictionary! {
                    "Body" => body_form,
                    "Overlay" => overlay_form,
                },
            },
            "Contents" => content_id,
        });
        kids.push(page_id.into());
    }
    let count = kids.len() as i64;
    out.set_object(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => count,
        },
    );
    let catalog_id = out.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    out.trailer.set("Root", catalog_id);
    save(&mut out)
}

/// Adds the page `page_id` of `source` to `out` as a Form XObject and
/// returns its object id.
fn form_xobject(
    out: &mut Document,
    source: &Document,
    page_id: ObjectId,
) -> Result<ObjectId, AgentError> {
    let Some([llx, lly, urx, ury]) = page_box(source, page_id, b"MediaBox") else {
        return Err(invalid_document("a PDF page has no MediaBox"));
    };
    let content = source
        .get_page_content_with_limit(page_id, MAX_CONTENT_BYTES)
        .map_err(|err| invalid_document(format!("a PDF page cannot be read: {err}")))?;
    let mut map = HashMap::new();
    let resources = import_resources(out, source, page_id, &mut map)?;
    let mut dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "BBox" => vec![
            0.into(),
            0.into(),
            Object::Real(urx - llx),
            Object::Real(ury - lly),
        ],
    };
    if llx != 0.0 || lly != 0.0 {
        dict.set(
            "Matrix",
            vec![
                1.into(),
                0.into(),
                0.into(),
                1.into(),
                Object::Real(-llx),
                Object::Real(-lly),
            ],
        );
    }
    if let Some(resources) = resources {
        dict.set("Resources", resources);
    }
    let mut stream = Stream::new(dict, content);
    let _ = stream.compress();
    Ok(out.add_object(stream))
}

/// Imports the `/Resources` of a page of `source` into `out`.
fn import_resources(
    out: &mut Document,
    source: &Document,
    page_id: ObjectId,
    map: &mut HashMap<ObjectId, ObjectId>,
) -> Result<Option<Object>, AgentError> {
    let (dict, ids) = source
        .get_page_resources(page_id)
        .map_err(|err| invalid_document(format!("a PDF page's resources cannot be read: {err}")))?;
    if let Some(dict) = dict {
        let mut imported = Dictionary::new();
        for (key, value) in dict.iter() {
            imported.set(key.clone(), import_object(out, source, value, map)?);
        }
        return Ok(Some(Object::Dictionary(imported)));
    }
    match ids.first() {
        Some(&id) => Ok(Some(Object::Reference(import_object_id(
            out, source, id, map,
        )?))),
        None => Ok(None),
    }
}

fn import_object_id(
    out: &mut Document,
    source: &Document,
    id: ObjectId,
    map: &mut HashMap<ObjectId, ObjectId>,
) -> Result<ObjectId, AgentError> {
    if let Some(&mapped) = map.get(&id) {
        return Ok(mapped);
    }
    let new_id = out.new_object_id();
    map.insert(id, new_id);
    let object = source
        .get_object(id)
        .map_err(|err| invalid_document(format!("a PDF object cannot be read: {err}")))?
        .clone();
    let imported = import_object(out, source, &object, map)?;
    out.set_object(new_id, imported);
    Ok(new_id)
}

fn import_object(
    out: &mut Document,
    source: &Document,
    object: &Object,
    map: &mut HashMap<ObjectId, ObjectId>,
) -> Result<Object, AgentError> {
    Ok(match object {
        Object::Reference(id) => Object::Reference(import_object_id(out, source, *id, map)?),
        Object::Array(items) => Object::Array(
            items
                .iter()
                .map(|item| import_object(out, source, item, map))
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Object::Dictionary(dict) => {
            let mut imported = Dictionary::new();
            for (key, value) in dict.iter() {
                imported.set(key.clone(), import_object(out, source, value, map)?);
            }
            Object::Dictionary(imported)
        }
        Object::Stream(stream) => {
            let mut dict = Dictionary::new();
            for (key, value) in stream.dict.iter() {
                dict.set(key.clone(), import_object(out, source, value, map)?);
            }
            Object::Stream(Stream::new(dict, stream.content.clone()))
        }
        other => other.clone(),
    })
}

/// PDFs for tests in this crate: pages of a given size with plain content
/// streams, and rendering them back with the raster path to check where
/// content lands.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::model::Scale;
    use crate::raster::{PageRaster, RasterRequest, TargetPage};

    /// A one-page PDF of `width_mm` x `height_mm` with `content` as its
    /// content stream and Helvetica as `F1`.
    pub(crate) fn page_pdf(width_mm: f64, height_mm: f64, content: &str) -> Vec<u8> {
        pages_pdf(width_mm, height_mm, &[content])
    }

    /// A PDF with one page per content, each `width_mm` x `height_mm`.
    pub(crate) fn pages_pdf(width_mm: f64, height_mm: f64, contents: &[&str]) -> Vec<u8> {
        let mut document = Document::with_version("1.4");
        let pages_id = document.new_object_id();
        let font_id = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let mut kids = Vec::new();
        for content in contents {
            let content_id =
                document.add_object(Stream::new(Dictionary::new(), content.as_bytes().to_vec()));
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![
                    0.into(),
                    0.into(),
                    Object::Real(width_mm * POINTS_PER_MM),
                    Object::Real(height_mm * POINTS_PER_MM),
                ],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
                "Contents" => content_id,
            });
            kids.push(page_id.into());
        }
        let count = kids.len() as i64;
        document.set_object(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        save(&mut document).unwrap()
    }

    /// Content stream of a black rectangle `width_mm` x `height_mm` whose
    /// top-left corner is `x_mm` from the left and `top_mm` from the top of
    /// a `page_height_mm` tall page.
    pub(crate) fn rect(
        x_mm: f64,
        top_mm: f64,
        width_mm: f64,
        height_mm: f64,
        page_height_mm: f64,
    ) -> String {
        let x = x_mm * POINTS_PER_MM;
        let y = (page_height_mm - top_mm - height_mm) * POINTS_PER_MM;
        format!(
            "0 g {} {} {} {} re f\n",
            x,
            y,
            width_mm * POINTS_PER_MM,
            height_mm * POINTS_PER_MM
        )
    }

    /// Renders page `page` (1-based) of `pdf` at `dpi` on a page of its own
    /// size.
    pub(crate) fn rasterize_page(pdf: &[u8], page: u32, dpi: u16) -> PageRaster {
        let document = load(pdf).unwrap();
        let pages = document.get_pages();
        let page_id = pages[&page];
        let [llx, lly, urx, ury] = page_box(&document, page_id, b"MediaBox").unwrap();
        let width_mm = ((urx - llx) * 25.4 / 72.0) as f32;
        let height_mm = ((ury - lly) * 25.4 / 72.0) as f32;
        let request = RasterRequest {
            dpi_x: dpi,
            dpi_y: dpi,
            page: TargetPage {
                width_mm,
                height_mm: Some(height_mm),
            },
            orientation: None,
            scale: Scale::Actual,
            pages: Some(std::iter::once(page..=page).collect()),
            color: false,
        };
        let mut out = None;
        raster::render_pages(&PrintDocument::Pdf(pdf.to_vec()), &request, &mut |raster| {
            out = Some(raster);
            Ok(())
        })
        .unwrap();
        out.expect("the page was not rendered")
    }

    /// Whether the pixel at (`x_mm`, `y_mm`) from the top-left is dark.
    pub(crate) fn dark(raster: &PageRaster, x_mm: f64, y_mm: f64, dpi: u16) -> bool {
        let x = (x_mm * f64::from(dpi) / 25.4).floor() as usize;
        let y = (y_mm * f64::from(dpi) / 25.4).floor() as usize;
        let channels = usize::from(raster.channels);
        let index = (y * raster.width as usize + x) * channels;
        raster.data[index] < 128
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{dark, page_pdf, pages_pdf, rasterize_page, rect};
    use super::*;
    use crate::document::HtmlChrome;

    const DPI: u16 = 254;

    #[test]
    fn calibration_offsets_move_content_right_and_down() {
        let pdf = page_pdf(210.0, 297.0, &rect(10.0, 10.0, 10.0, 10.0, 297.0));
        assert!(dark(&rasterize_page(&pdf, 1, DPI), 15.0, 15.0, DPI));

        let calibration = Calibration {
            offset_x_mm: 10.0,
            offset_y_mm: 5.0,
            ..Calibration::default()
        };
        let out = calibrate_pdf(&pdf, &calibration).unwrap();
        // The page content is wrapped in one transform.
        let document = load(&out).unwrap();
        let page_id = *document.get_pages().values().next().unwrap();
        let content = document.get_page_content(page_id);
        let text = String::from_utf8_lossy(&content);
        assert!(text.trim_start().starts_with("q "), "{text}");
        assert!(text.contains(" cm\n"), "{text}");
        assert!(text.trim_end().ends_with('Q'), "{text}");

        let raster = rasterize_page(&out, 1, DPI);
        assert!(dark(&raster, 25.0, 20.0, DPI), "moved right and down");
        assert!(!dark(&raster, 15.0, 15.0, DPI), "old position is blank");
        // An identity calibration leaves the PDF untouched.
        assert_eq!(calibrate_pdf(&pdf, &Calibration::default()).unwrap(), pdf);
    }

    #[test]
    fn calibration_scale_is_about_the_top_left_corner() {
        let pdf = page_pdf(210.0, 297.0, &rect(10.0, 10.0, 10.0, 10.0, 297.0));
        let calibration = Calibration {
            scale_x_percent: 110.0,
            scale_y_percent: 120.0,
            ..Calibration::default()
        };
        let out = calibrate_pdf(&pdf, &calibration).unwrap();
        let raster = rasterize_page(&out, 1, DPI);
        // x: 10..20 → 11..22 mm; y from the top: 10..20 → 12..24 mm.
        assert!(dark(&raster, 11.5, 12.5, DPI));
        assert!(dark(&raster, 21.5, 23.5, DPI));
        assert!(!dark(&raster, 10.5, 10.5, DPI));
        assert!(!dark(&raster, 22.5, 24.5, DPI));
    }

    #[test]
    fn calibration_rotate180_turns_the_page_upside_down() {
        let pdf = page_pdf(210.0, 297.0, &rect(10.0, 10.0, 20.0, 10.0, 297.0));
        let calibration = Calibration {
            rotate180: true,
            offset_x_mm: 0.0,
            ..Calibration::default()
        };
        let out = calibrate_pdf(&pdf, &calibration).unwrap();
        let raster = rasterize_page(&out, 1, DPI);
        // x: 10..30 → 180..200 mm; y from the top: 10..20 → 277..287 mm.
        assert!(dark(&raster, 190.0, 282.0, DPI));
        assert!(!dark(&raster, 20.0, 15.0, DPI));
    }

    #[test]
    fn images_become_a_one_page_pdf_with_calibration() {
        // 100 x 50 px at the default 96 dpi: 26.46 x 13.23 mm, a black
        // 20 x 20 px square in the top-left corner.
        let mut image = image::RgbImage::from_pixel(100, 50, image::Rgb([255, 255, 255]));
        for y in 0..20 {
            for x in 0..20 {
                image.put_pixel(x, y, image::Rgb([0, 0, 0]));
            }
        }
        let mut png = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let calibration = Calibration {
            offset_x_mm: 5.0,
            offset_y_mm: 5.0,
            ..Calibration::default()
        };
        let pdf = image_to_pdf(&png, &calibration).unwrap();
        let document = load(&pdf).unwrap();
        assert_eq!(document.get_pages().len(), 1);
        let page_id = *document.get_pages().values().next().unwrap();
        let [llx, lly, urx, ury] = page_box(&document, page_id, b"MediaBox").unwrap();
        assert_eq!((llx, lly), (0.0, 0.0));
        let (width_mm, height_mm) = (urx * 25.4 / 72.0, ury * 25.4 / 72.0);
        assert!((width_mm - 26.458).abs() < 0.01, "{width_mm}");
        assert!((height_mm - 13.229).abs() < 0.01, "{height_mm}");
        let raster = rasterize_page(&pdf, 1, 508);
        // The 5.29 mm square moved right and down by 5 mm.
        assert!(dark(&raster, 7.0, 7.0, 508));
        assert!(!dark(&raster, 2.0, 2.0, 508));
    }

    #[test]
    fn continuous_pages_are_cropped_to_the_content_bottom_plus_2mm() {
        let pdf = page_pdf(80.0, 1000.0, &rect(10.0, 10.0, 10.0, 10.0, 1000.0));
        let out = crop_continuous(&pdf).unwrap();
        let document = load(&out).unwrap();
        let page_id = *document.get_pages().values().next().unwrap();
        let [llx, lly, urx, ury] = page_box(&document, page_id, b"MediaBox").unwrap();
        assert_eq!((llx, urx), (0.0, 80.0 * POINTS_PER_MM));
        assert_eq!(ury, 1000.0 * POINTS_PER_MM);
        // One 36 dpi row is 0.7 mm, so the content bottom is found within
        // one row.
        let kept_mm = (ury - lly) * 25.4 / 72.0;
        assert!((kept_mm - 22.0).abs() < 0.8, "{kept_mm}");
        // The content is still where it was, measured from the top.
        let raster = rasterize_page(&out, 1, DPI);
        assert!(dark(&raster, 15.0, 15.0, DPI));
        assert!(!dark(&raster, 15.0, 21.0, DPI));

        // A blank page keeps the 2 mm trailer only.
        let blank = crop_continuous(&page_pdf(80.0, 1000.0, "")).unwrap();
        let document = load(&blank).unwrap();
        let page_id = *document.get_pages().values().next().unwrap();
        let [_, lly, _, ury] = page_box(&document, page_id, b"MediaBox").unwrap();
        let kept_mm = (ury - lly) * 25.4 / 72.0;
        assert!((kept_mm - 2.0).abs() < 0.1, "{kept_mm}");
    }

    #[test]
    fn trailing_blank_pages_are_trimmed() {
        let pdf = pages_pdf(210.0, 297.0, &[&rect(5.0, 5.0, 10.0, 10.0, 297.0), "", ""]);
        let out = trim_trailing_blank_pages(&pdf).unwrap();
        assert_eq!(load(&out).unwrap().get_pages().len(), 1);

        // A blank page between content pages stays.
        let pdf = pages_pdf(
            210.0,
            297.0,
            &[
                &rect(5.0, 5.0, 10.0, 10.0, 297.0),
                "",
                &rect(5.0, 5.0, 10.0, 10.0, 297.0),
                "",
            ],
        );
        let out = trim_trailing_blank_pages(&pdf).unwrap();
        assert_eq!(load(&out).unwrap().get_pages().len(), 3);

        // Nothing to trim: unchanged.
        let pdf = pages_pdf(210.0, 297.0, &[&rect(5.0, 5.0, 10.0, 10.0, 297.0)]);
        assert_eq!(trim_trailing_blank_pages(&pdf).unwrap(), pdf);
        // All blank: left as it is.
        let pdf = pages_pdf(210.0, 297.0, &["", ""]);
        assert_eq!(trim_trailing_blank_pages(&pdf).unwrap(), pdf);
    }

    #[test]
    fn continuous_crop_drops_trailing_blank_pages() {
        let pdf = pages_pdf(
            80.0,
            1000.0,
            &[&rect(10.0, 10.0, 10.0, 10.0, 1000.0), "", ""],
        );
        let out = crop_continuous(&pdf).unwrap();
        assert_eq!(load(&out).unwrap().get_pages().len(), 1);
    }

    #[test]
    fn continuous_crop_also_shrinks_an_explicit_crop_box() {
        let mut document = load(&page_pdf(
            80.0,
            1000.0,
            &rect(10.0, 10.0, 10.0, 10.0, 1000.0),
        ))
        .unwrap();
        let page_id = *document.get_pages().values().next().unwrap();
        let page = document.get_dictionary_mut(page_id).unwrap();
        page.set(
            "CropBox",
            vec![
                0.into(),
                0.into(),
                Object::Real(80.0 * POINTS_PER_MM),
                Object::Real(1000.0 * POINTS_PER_MM),
            ],
        );
        let pdf = save(&mut document).unwrap();
        let out = crop_continuous(&pdf).unwrap();
        let document = load(&out).unwrap();
        let page_id = *document.get_pages().values().next().unwrap();
        let [_, lly, _, ury] = page_box(&document, page_id, b"CropBox").unwrap();
        let kept_mm = (ury - lly) * 25.4 / 72.0;
        assert!((kept_mm - 22.0).abs() < 0.8, "{kept_mm}");
    }

    #[test]
    fn chrome_html_lays_out_header_and_footer_bands() {
        let chrome = HtmlChrome {
            header: Some("<b>Title {{page}}</b>".to_owned()),
            footer: Some("</script><i>{{page}}/{{pages}}</i>".to_owned()),
            margins: Margins {
                top: 15.0,
                right: 10.0,
                bottom: 20.0,
                left: 5.0,
            },
        };
        let html = chrome_html(
            HtmlPage {
                width_mm: 210.0,
                height_mm: 297.0,
            },
            &chrome,
            3,
        );
        assert!(html.contains("@page{size:210mm 297mm;margin:0}"), "{html}");
        assert!(html.contains(".header{top:0;height:15mm}"), "{html}");
        assert!(html.contains(".footer{bottom:0;height:20mm}"), "{html}");
        assert!(html.contains("left:5mm;width:195mm"), "{html}");
        assert!(html.contains("pages=3"), "{html}");
        assert!(html.contains("Title {{page}}"), "{html}");
        assert!(html.contains("{{page}}/{{pages}}"), "{html}");
        // Snippets cannot end the script element.
        assert!(html.contains("\\u003c/script>"), "{html}");
        assert!(!html.contains("</script><i>"), "{html}");
    }

    fn margins() -> Margins {
        Margins {
            top: 15.0,
            right: 15.0,
            bottom: 15.0,
            left: 15.0,
        }
    }

    #[test]
    fn compose_places_the_body_in_the_margins_and_the_overlay_on_top() {
        // Body: 180 x 267 mm with a black square at 5..15 mm of its top-left.
        let body = page_pdf(180.0, 267.0, &rect(5.0, 5.0, 10.0, 10.0, 267.0));
        // Overlay: 210 x 297 mm with a black square in the header band.
        let overlay = page_pdf(210.0, 297.0, &rect(20.0, 2.0, 10.0, 5.0, 297.0));
        let out = compose_chrome(&body, &overlay, &margins()).unwrap();

        let document = load(&out).unwrap();
        assert_eq!(document.get_pages().len(), 1);
        let page_id = *document.get_pages().values().next().unwrap();
        let [_, _, urx, ury] = page_box(&document, page_id, b"MediaBox").unwrap();
        assert!((urx - 210.0 * POINTS_PER_MM).abs() < 0.01);
        assert!((ury - 297.0 * POINTS_PER_MM).abs() < 0.01);
        // The page draws both Form XObjects.
        let page = document.get_dictionary(page_id).unwrap();
        let resources = page.get(b"Resources").unwrap().as_dict().unwrap();
        let xobjects = resources.get(b"XObject").unwrap().as_dict().unwrap();
        for name in [b"Body".as_slice(), b"Overlay".as_slice()] {
            let id = xobjects.get(name).unwrap().as_reference().unwrap();
            let form = document.get_object(id).unwrap().as_stream().unwrap();
            assert_eq!(
                form.dict.get(b"Subtype").unwrap().as_name().unwrap(),
                b"Form"
            );
        }

        let raster = rasterize_page(&out, 1, DPI);
        // The body's square moved by (15, 15) mm: 20..30 mm on the page.
        assert!(dark(&raster, 25.0, 25.0, DPI));
        // Its old position is now in the top margin.
        assert!(!dark(&raster, 10.0, 10.0, DPI));
        // The overlay's square stays at 20..30 x 2..7 mm.
        assert!(dark(&raster, 25.0, 4.0, DPI));
    }

    #[test]
    fn compose_uses_one_overlay_page_per_body_page() {
        let body = pages_pdf(
            180.0,
            267.0,
            &[
                &rect(5.0, 5.0, 10.0, 10.0, 267.0),
                &rect(50.0, 5.0, 10.0, 10.0, 267.0),
            ],
        );
        let overlay = pages_pdf(
            210.0,
            297.0,
            &[
                &rect(20.0, 2.0, 10.0, 5.0, 297.0),
                &rect(20.0, 2.0, 30.0, 5.0, 297.0),
            ],
        );
        let out = compose_chrome(&body, &overlay, &margins()).unwrap();
        assert_eq!(load(&out).unwrap().get_pages().len(), 2);
        let second = rasterize_page(&out, 2, DPI);
        // Page 2's own overlay (20..50 mm) and body page (50 + 15 mm).
        assert!(dark(&second, 35.0, 4.0, DPI));
        assert!(dark(&second, 65.0, 25.0, DPI));
    }

    #[test]
    fn page_count_reads_the_number_of_pages() {
        let pdf = pages_pdf(210.0, 297.0, &["", "", ""]);
        assert_eq!(page_count(&pdf).unwrap(), 3);
        assert_eq!(
            page_count(b"not a pdf").unwrap_err().code,
            ErrorCode::InvalidDocument
        );
    }
}
