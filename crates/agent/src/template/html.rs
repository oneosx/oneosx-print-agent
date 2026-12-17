//! Template + data -> one self-contained HTML document, one `.page` per
//! record. The CSS rules here are the WYSIWYG contract with the designer
//! canvas (`ui/src/designer/canvas/`) and `docs/templates.md`: change them
//! together.

use std::collections::HashMap;
use std::fmt::Write as _;

use serde_json::Value;

use super::bind::{self, Scope};
use super::{
    Base, ColumnAlign, FontFamily, ImageFit, LineDirection, LineStyle, PrintTemplate, TableBorders,
    TableElement, TemplateElement, TextAlign, TextElement, TextFit, VerticalAlign, barcode, escape,
    invalid, num, records, validate, validate_image_url,
};
use crate::error::AgentError;
use crate::render::HtmlPage;

const DEFAULT_FONT_SIZE_PT: f64 = 10.0;
const DEFAULT_LINE_HEIGHT: f64 = 1.2;
const DEFAULT_TABLE_FONT_SIZE_PT: f64 = 9.0;
const DEFAULT_LINE_THICKNESS_MM: f64 = 0.3;
const DEFAULT_BORDER_MM: f64 = 0.3;
const BLACK: &str = "#000000";

/// Shrinks `fit: "shrink"` text in 0.5 pt steps down to 4 pt, then moves
/// elements below growing ones (`fit: "grow"` text, tables) down by the
/// growth. Runs synchronously at the end of `<body>`, before `load`.
const LAYOUT_SCRIPT: &str = r#"<script>(function(){
var P=96/25.4;
document.querySelectorAll("[data-shrink]").forEach(function(b){
var t=b.firstElementChild,s=parseFloat(t.style.fontSize);
while(s>4&&(t.offsetHeight>b.clientHeight+0.5||t.scrollWidth>t.clientWidth+0.5)){s=Math.max(4,s-0.5);t.style.fontSize=s+"pt";}
});
document.querySelectorAll(".page").forEach(function(p){
var items=[].slice.call(p.children).filter(function(e){return e.hasAttribute("data-y");}).map(function(e,i){return {e:e,i:i,y:parseFloat(e.dataset.y),h:parseFloat(e.dataset.h),s:0};});
items.slice().sort(function(a,b){return a.y-b.y||a.i-b.i;}).forEach(function(g){
if(!g.e.hasAttribute("data-grow"))return;
var d=g.e.getBoundingClientRect().height/P-g.h;
if(!(d>0))return;
var bottom=g.y+g.h-0.01;
items.forEach(function(o){if(o.y>=bottom)o.s+=d;});
});
items.forEach(function(o){if(o.s>0)o.e.style.top=(parseFloat(o.e.style.top)+o.s)+"mm";});
});
})();</script>"#;

/// Renders `template` with `data` (an object, an array of objects = one
/// page each, or nothing) on pages of `page`. `dpi` is the resolution of
/// the printer that receives the rasterized pages, when known: barcode
/// modules are then snapped to whole dots. Validates the template.
/// Errors: `invalid_template`, `invalid_barcode`, `too_many_pages`,
/// `empty_content`.
pub(crate) fn render_html(
    template: &PrintTemplate,
    data: Option<&Value>,
    page: HtmlPage,
    dpi: Option<u16>,
) -> Result<String, AgentError> {
    validate(template)?;
    let records = records(data)?;
    let dpi = dpi.filter(|&dpi| dpi > 0);
    let width = template.page.width_mm;
    // Continuous rolls: the renderer's page; the blank rest is trimmed later.
    let height = template.page.height_mm.unwrap_or(f64::from(page.height_mm));

    let mut images = Images::default();
    let mut body = String::new();
    for record in records {
        let scope = Scope::record(record);
        body.push_str(r#"<div class="page">"#);
        if let Some(background) = &template.page.background
            && background.print == Some(true)
        {
            let class = images.class(&background.image);
            let _ = write!(body, r#"<div class="bg {class}"></div>"#);
        }
        for element in &template.elements {
            render_element(&mut body, element, scope, dpi, &mut images)?;
        }
        body.push_str("</div>");
    }

    let mut out = String::with_capacity(body.len() + images.css.len() + 4096);
    out.push_str(r#"<!DOCTYPE html><html><head><meta charset="utf-8">"#);
    if let Some(name) = &template.name {
        let _ = write!(out, "<title>{}</title>", escape(name));
    }
    let _ = write!(
        out,
        "<style>\
@page{{size:{pw}mm {ph}mm;margin:0}}\
html,body{{margin:0;padding:0}}\
*{{box-sizing:border-box}}\
html{{-webkit-print-color-adjust:exact;print-color-adjust:exact}}\
.page{{position:relative;width:{w}mm;height:{h}mm;overflow:hidden;break-after:page;break-inside:avoid;background:#fff}}\
.page:last-of-type{{break-after:auto}}\
.el{{position:absolute;transform-origin:50% 50%}}\
.bg{{position:absolute;left:0;top:0;width:100%;height:100%;background-size:100% 100%;background-repeat:no-repeat}}\
.img{{width:100%;height:100%;background-position:50% 50%;background-repeat:no-repeat}}\
.sans{{font-family:{sans}}}\
.serif{{font-family:{serif}}}\
.mono{{font-family:{mono}}}\
.t{{width:100%;border-collapse:collapse;table-layout:fixed}}\
.t th,.t td{{padding:0.5mm 1mm;vertical-align:top;overflow-wrap:anywhere;white-space:pre-wrap;font-weight:400;text-align:left}}\
.t .hb th{{font-weight:700}}\
.rows tr{{border-bottom:0.2mm solid #000}}\
.all th,.all td{{border:0.2mm solid #000}}\
{images}</style></head><body>",
        pw = num(f64::from(page.width_mm)),
        ph = num(f64::from(page.height_mm)),
        w = num(width),
        h = num(height),
        sans = super::SANS_STACK,
        serif = super::SERIF_STACK,
        mono = super::MONO_STACK,
        images = images.css,
    );
    out.push_str(&body);
    drop(body);
    out.push_str(LAYOUT_SCRIPT);
    out.push_str("</body></html>");
    Ok(out)
}

/// Images are CSS backgrounds (equivalent to `<img>` with `object-fit`), so
/// a static image used on every page is embedded once.
#[derive(Default)]
struct Images {
    classes: HashMap<String, usize>,
    css: String,
}

impl Images {
    /// The class that paints `url` (a validated data URL).
    fn class(&mut self, url: &str) -> String {
        let next = self.classes.len();
        let index = *self.classes.entry(url.to_owned()).or_insert_with(|| {
            let _ = write!(self.css, ".i{next}{{background-image:url('{url}')}}");
            next
        });
        format!("i{index}")
    }
}

fn render_element(
    out: &mut String,
    element: &TemplateElement,
    scope: Scope<'_>,
    dpi: Option<u16>,
    images: &mut Images,
) -> Result<(), AgentError> {
    let base = element.base();
    if base.hidden {
        return Ok(());
    }
    if let Some(path) = base.visible_if
        && !scope.truthy(strip_braces(path))
    {
        return Ok(());
    }
    match element {
        TemplateElement::Text(text) => render_text(out, text, base, scope),
        TemplateElement::Barcode(code) => {
            let value = scope.bind(&code.value);
            let svg = barcode::element_svg(code, &value, dpi)?;
            let (x, y) = match dpi {
                Some(dpi) => snap(base, dpi),
                None => (base.x_mm, base.y_mm),
            };
            open_box(out, base, x, y, "height", "", "");
            out.push_str(&svg);
            out.push_str("</div>");
        }
        TemplateElement::Line(line) => {
            let border = format!(
                "{}mm {} {}",
                num(line.thickness_mm.unwrap_or(DEFAULT_LINE_THICKNESS_MM)),
                line_style(line.style),
                line.color.as_deref().unwrap_or(BLACK)
            );
            open_box(out, base, base.x_mm, base.y_mm, "height", "", "");
            let _ = match line.direction.unwrap_or(LineDirection::Horizontal) {
                LineDirection::Horizontal => write!(
                    out,
                    r#"<div style="position:absolute;top:50%;left:0;width:100%;border-top:{border};transform:translateY(-50%)"></div>"#
                ),
                LineDirection::Vertical => write!(
                    out,
                    r#"<div style="position:absolute;left:50%;top:0;height:100%;border-left:{border};transform:translateX(-50%)"></div>"#
                ),
            };
            out.push_str("</div>");
        }
        TemplateElement::Rect(rect) => {
            let border = rect.border_mm.unwrap_or(DEFAULT_BORDER_MM);
            let mut style = String::new();
            if border > 0.0 {
                let _ = write!(
                    style,
                    "border:{}mm {} {};",
                    num(border),
                    line_style(rect.style),
                    rect.color.as_deref().unwrap_or(BLACK)
                );
            }
            if let Some(radius) = rect.radius_mm.filter(|&r| r > 0.0) {
                let _ = write!(style, "border-radius:{}mm;", num(radius));
            }
            let _ = write!(
                style,
                "background:{}",
                rect.fill.as_deref().unwrap_or("transparent")
            );
            open_box(out, base, base.x_mm, base.y_mm, "height", "", &style);
            out.push_str("</div>");
        }
        TemplateElement::Image(image) => {
            let src = scope.bind(&image.src);
            // A placeholder without data draws nothing.
            if src.is_empty() {
                return Ok(());
            }
            if bind::has_placeholder(&image.src) && !images.classes.contains_key(&src) {
                validate_image_url(&src)
                    .map_err(|reason| invalid(format!("element {:?}: src: {reason}", image.id)))?;
            }
            let size = match image.fit.unwrap_or(ImageFit::Contain) {
                ImageFit::Contain => "contain",
                ImageFit::Cover => "cover",
                ImageFit::Fill => "100% 100%",
            };
            let class = images.class(&src);
            open_box(out, base, base.x_mm, base.y_mm, "height", "", "");
            let _ = write!(
                out,
                r#"<div class="img {class}" style="background-size:{size}"></div></div>"#
            );
        }
        TemplateElement::Table(table) => render_table(out, table, base, scope),
    }
    Ok(())
}

/// `visibleIf` is a path; tolerate it written as a placeholder.
fn strip_braces(path: &str) -> &str {
    let trimmed = path.trim();
    trimmed
        .strip_prefix("{{")
        .and_then(|rest| rest.strip_suffix("}}"))
        .unwrap_or(trimmed)
}

/// Opens an element box: `.el` with its declared position for the layout
/// script. `height_property` is `min-height` for boxes that grow; `marks`
/// are the script's attributes (` data-grow`, ` data-shrink`).
fn open_box(
    out: &mut String,
    base: Base<'_>,
    x: f64,
    y: f64,
    height_property: &str,
    marks: &str,
    extra_style: &str,
) {
    let _ = write!(
        out,
        r#"<div class="el" data-y="{}" data-h="{}"{marks} style="left:{}mm;top:{}mm;width:{}mm;{height_property}:{}mm;"#,
        num(base.y_mm),
        num(base.height_mm),
        num(x),
        num(y),
        num(base.width_mm),
        num(base.height_mm),
    );
    if base.rotation != 0 {
        let _ = write!(out, "transform:rotate({}deg);", base.rotation);
    }
    out.push_str(extra_style);
    out.push_str(r#"">"#);
}

/// Element position with the barcode's visible edges on the printer's dot
/// grid (a 90°/270° box turns around its centre, so its visible left edge
/// is not `x`).
fn snap(base: Base<'_>, dpi: u16) -> (f64, f64) {
    let dots_per_mm = f64::from(dpi) / 25.4;
    let grid = |mm: f64| (mm * dots_per_mm).round() / dots_per_mm;
    let (dx, dy) = if base.rotation % 180 == 90 {
        let d = (base.width_mm - base.height_mm) / 2.0;
        (d, -d)
    } else {
        (0.0, 0.0)
    };
    (grid(base.x_mm + dx) - dx, grid(base.y_mm + dy) - dy)
}

fn line_style(style: Option<LineStyle>) -> &'static str {
    match style.unwrap_or(LineStyle::Solid) {
        LineStyle::Solid => "solid",
        LineStyle::Dashed => "dashed",
        LineStyle::Dotted => "dotted",
    }
}

fn font_class(family: Option<FontFamily>) -> &'static str {
    match family.unwrap_or(FontFamily::Sans) {
        FontFamily::Sans => "sans",
        FontFamily::Serif => "serif",
        FontFamily::Mono => "mono",
    }
}

fn render_text(out: &mut String, text: &TextElement, base: Base<'_>, scope: Scope<'_>) {
    let fit = text.fit.unwrap_or(TextFit::Clip);
    let grow = fit == TextFit::Grow;
    let justify = match text.vertical_align.unwrap_or(VerticalAlign::Top) {
        VerticalAlign::Top => "flex-start",
        VerticalAlign::Middle => "center",
        VerticalAlign::Bottom => "flex-end",
    };
    let mut style =
        format!("display:flex;flex-direction:column;justify-content:{justify};overflow:hidden;");
    if let Some(background) = &text.background {
        let _ = write!(style, "background:{background};");
    }
    let marks = match fit {
        // Rotated boxes do not push others.
        TextFit::Grow if base.rotation == 0 => " data-grow",
        TextFit::Shrink => " data-shrink",
        _ => "",
    };
    open_box(
        out,
        base,
        base.x_mm,
        base.y_mm,
        if grow { "min-height" } else { "height" },
        marks,
        &style,
    );
    let align = match text.align.unwrap_or(TextAlign::Left) {
        TextAlign::Left => "left",
        TextAlign::Center => "center",
        TextAlign::Right => "right",
        TextAlign::Justify => "justify",
    };
    let _ = write!(
        out,
        r#"<div class="{}" style="font-size:{}pt;line-height:{};font-weight:{};font-style:{};text-decoration:{};text-align:{align};letter-spacing:{}mm;color:{};white-space:{};overflow-wrap:anywhere">{}</div></div>"#,
        font_class(text.font_family),
        num(text.font_size_pt.unwrap_or(DEFAULT_FONT_SIZE_PT)),
        num(text.line_height.unwrap_or(DEFAULT_LINE_HEIGHT)),
        if text.bold == Some(true) { 700 } else { 400 },
        if text.italic == Some(true) {
            "italic"
        } else {
            "normal"
        },
        if text.underline == Some(true) {
            "underline"
        } else {
            "none"
        },
        num(text.letter_spacing_mm.unwrap_or(0.0)),
        text.color.as_deref().unwrap_or(BLACK),
        if text.wrap == Some(false) {
            "pre"
        } else {
            "pre-wrap"
        },
        escape(&scope.bind(&text.text)),
    );
}

fn render_table(out: &mut String, table: &TableElement, base: Base<'_>, scope: Scope<'_>) {
    open_box(
        out,
        base,
        base.x_mm,
        base.y_mm,
        "min-height",
        if base.rotation == 0 { " data-grow" } else { "" },
        "",
    );
    let borders = match table.borders.unwrap_or(TableBorders::Rows) {
        TableBorders::None => "",
        TableBorders::Rows => " rows",
        TableBorders::All => " all",
    };
    let _ = write!(
        out,
        r#"<table class="t {}{borders}" style="font-size:{}pt"><colgroup>"#,
        font_class(table.font_family),
        num(table.font_size_pt.unwrap_or(DEFAULT_TABLE_FONT_SIZE_PT)),
    );
    for column in &table.columns {
        let _ = write!(out, r#"<col style="width:{}mm">"#, num(column.width_mm));
    }
    out.push_str("</colgroup>");
    let row_open = match table.row_height_mm.filter(|&h| h > 0.0) {
        Some(height) => format!(r#"<tr style="height:{}mm">"#, num(height)),
        None => "<tr>".to_owned(),
    };
    let cell = |out: &mut String, tag: &str, align: Option<ColumnAlign>, text: &str| {
        let _ = match align.unwrap_or(ColumnAlign::Left) {
            ColumnAlign::Left => write!(out, "<{tag}>{}</{tag}>", escape(text)),
            ColumnAlign::Center => write!(
                out,
                r#"<{tag} style="text-align:center">{}</{tag}>"#,
                escape(text)
            ),
            ColumnAlign::Right => write!(
                out,
                r#"<{tag} style="text-align:right">{}</{tag}>"#,
                escape(text)
            ),
        };
    };
    if table.show_header != Some(false) {
        out.push_str(if table.header_bold == Some(false) {
            "<thead>"
        } else {
            r#"<thead class="hb">"#
        });
        out.push_str(&row_open);
        for column in &table.columns {
            cell(out, "th", column.align, &scope.bind(&column.header));
        }
        out.push_str("</tr></thead>");
    }
    out.push_str("<tbody>");
    for (index, row) in scope.array(strip_braces(&table.rows)).iter().enumerate() {
        let row_scope = Scope::row(row, scope.root, index + 1);
        out.push_str(&row_open);
        for column in &table.columns {
            cell(out, "td", column.align, &row_scope.bind(&column.value));
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table></div>");
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::error::ErrorCode;

    const PAGE: HtmlPage = HtmlPage {
        width_mm: 100.0,
        height_mm: 150.0,
    };

    fn template(elements: Value) -> PrintTemplate {
        serde_json::from_value(json!({
            "version": 1,
            "page": { "widthMm": 100, "heightMm": 150 },
            "elements": elements,
        }))
        .unwrap()
    }

    fn html(elements: Value, data: Option<Value>) -> String {
        render_html(&template(elements), data.as_ref(), PAGE, None).unwrap()
    }

    #[test]
    fn data_cannot_inject_html() {
        let out = html(
            json!([
                { "type": "text", "id": "t", "xMm": 0, "yMm": 0, "widthMm": 50, "heightMm": 10,
                  "text": "<b>{{name}}</b> & {{note}}" },
                { "type": "table", "id": "tb", "xMm": 0, "yMm": 20, "widthMm": 50, "heightMm": 10,
                  "rows": "items",
                  "columns": [{ "header": "{{title}}", "value": "{{v}}", "widthMm": 50 }] },
                { "type": "barcode", "id": "b", "xMm": 0, "yMm": 40, "widthMm": 50, "heightMm": 10,
                  "symbology": "code128", "value": "{{code}}" },
            ]),
            Some(json!({
                "name": "</div><script>alert(1)</script>",
                "note": "\"quoted\" 'single'",
                "title": "<img src=x onerror=alert(1)>",
                "items": [{ "v": "</td></tr></table><script>x()</script>" }],
                "code": "<A&B>",
            })),
        );
        assert!(out.contains(
            "&lt;b&gt;&lt;/div&gt;&lt;script&gt;alert(1)&lt;/script&gt;&lt;/b&gt; &amp; &quot;quoted&quot; &#39;single&#39;"
        ));
        assert!(out.contains("&lt;img src=x onerror=alert(1)&gt;"));
        assert!(
            out.contains("&lt;/td&gt;&lt;/tr&gt;&lt;/table&gt;&lt;script&gt;x()&lt;/script&gt;")
        );
        assert!(out.contains(">&lt;A&amp;B&gt;</text>"));
        // The layout script is the only script.
        assert_eq!(out.matches("<script").count(), 1);
        assert!(!out.contains("<img"));
    }

    #[test]
    fn records_become_pages_in_order() {
        let elements = json!([
            { "type": "text", "id": "t", "xMm": 0, "yMm": 0, "widthMm": 50, "heightMm": 10,
              "text": "No. {{n}}" },
        ]);
        let out = html(
            elements.clone(),
            Some(json!([{ "n": 1 }, { "n": 2.5 }, { "n": "三" }])),
        );
        assert_eq!(out.matches(r#"<div class="page">"#).count(), 3);
        let first = out.find("No. 1<").unwrap();
        let second = out.find("No. 2.5<").unwrap();
        let third = out.find("No. 三<").unwrap();
        assert!(first < second && second < third);

        assert_eq!(
            html(elements.clone(), None)
                .matches(r#"class="page""#)
                .count(),
            1
        );
        let template = template(elements);
        let render = |data: Value| render_html(&template, Some(&data), PAGE, None);
        let many: Vec<Value> = (0..=super::super::MAX_RECORDS)
            .map(|n| json!({ "n": n }))
            .collect();
        assert_eq!(
            render(json!(many)).unwrap_err().code,
            ErrorCode::TooManyPages
        );
        assert_eq!(render(json!([])).unwrap_err().code, ErrorCode::EmptyContent);
        assert_eq!(
            render(json!([1])).unwrap_err().code,
            ErrorCode::InvalidTemplate
        );
        assert_eq!(
            render(json!("x")).unwrap_err().code,
            ErrorCode::InvalidTemplate
        );
    }

    #[test]
    fn hidden_and_conditional_elements_are_skipped() {
        let out = html(
            json!([
                { "type": "text", "id": "a", "xMm": 0, "yMm": 0, "widthMm": 10, "heightMm": 5,
                  "text": "ALWAYS" },
                { "type": "text", "id": "b", "xMm": 0, "yMm": 0, "widthMm": 10, "heightMm": 5,
                  "text": "HIDDEN", "hidden": true },
                { "type": "text", "id": "c", "xMm": 0, "yMm": 0, "widthMm": 10, "heightMm": 5,
                  "text": "PAID", "visibleIf": "paid" },
                { "type": "text", "id": "d", "xMm": 0, "yMm": 0, "widthMm": 10, "heightMm": 5,
                  "text": "COD", "visibleIf": "{{ cod }}" },
                { "type": "text", "id": "e", "xMm": 0, "yMm": 0, "widthMm": 10, "heightMm": 5,
                  "text": "LOCKED", "locked": true },
            ]),
            Some(json!({ "paid": true, "cod": 0 })),
        );
        assert!(out.contains("ALWAYS") && out.contains("PAID") && out.contains("LOCKED"));
        assert!(!out.contains("HIDDEN") && !out.contains("COD"));
    }

    #[test]
    fn css_follows_the_mapping() {
        let out = html(
            json!([
                { "type": "text", "id": "t", "xMm": 5, "yMm": 6.5, "widthMm": 40, "heightMm": 8,
                  "rotation": 90, "text": "x", "fontFamily": "mono", "fontSizePt": 12.5,
                  "bold": true, "italic": true, "underline": true, "align": "center",
                  "verticalAlign": "bottom", "lineHeight": 1.5, "letterSpacingMm": 0.2,
                  "wrap": false, "fit": "shrink", "color": "#ff0000", "background": "#eeeeee" },
                { "type": "line", "id": "l", "xMm": 0, "yMm": 20, "widthMm": 100, "heightMm": 2,
                  "style": "dashed", "thicknessMm": 0.5 },
                { "type": "line", "id": "v", "xMm": 50, "yMm": 20, "widthMm": 2, "heightMm": 30,
                  "direction": "vertical", "color": "#123abc" },
                { "type": "rect", "id": "r", "xMm": 1, "yMm": 1, "widthMm": 98, "heightMm": 148,
                  "borderMm": 0.4, "style": "dotted", "radiusMm": 2, "fill": "#fafafa" },
                { "type": "rect", "id": "r0", "xMm": 1, "yMm": 1, "widthMm": 9, "heightMm": 9,
                  "borderMm": 0 },
            ]),
            None,
        );
        assert!(out.contains("@page{size:100mm 150mm;margin:0}"));
        assert!(out.contains(".page{position:relative;width:100mm;height:150mm;overflow:hidden;break-after:page;break-inside:avoid;background:#fff}"));
        assert!(out.contains(
            r#"<div class="el" data-y="6.5" data-h="8" data-shrink style="left:5mm;top:6.5mm;width:40mm;height:8mm;transform:rotate(90deg);display:flex;flex-direction:column;justify-content:flex-end;overflow:hidden;background:#eeeeee;"><div class="mono" style="font-size:12.5pt;line-height:1.5;font-weight:700;font-style:italic;text-decoration:underline;text-align:center;letter-spacing:0.2mm;color:#ff0000;white-space:pre;overflow-wrap:anywhere">x</div></div>"#
        ));
        assert!(out.contains("border-top:0.5mm dashed #000000;transform:translateY(-50%)"));
        assert!(out.contains(
            "left:50%;top:0;height:100%;border-left:0.3mm solid #123abc;transform:translateX(-50%)"
        ));
        assert!(out.contains("border:0.4mm dotted #000000;border-radius:2mm;background:#fafafa"));
        assert!(out.contains(r#"width:9mm;height:9mm;background:transparent">"#));
    }

    #[test]
    fn tables_bind_rows_and_grow() {
        let out = html(
            json!([
                { "type": "table", "id": "items", "xMm": 2, "yMm": 30, "widthMm": 96, "heightMm": 10,
                  "rows": "lines", "borders": "all", "rowHeightMm": 5, "headerBold": false,
                  "columns": [
                    { "header": "#", "value": "{{$index}}", "widthMm": 8 },
                    { "header": "{{shop}}", "value": "{{name}} ({{$root.shop}})", "widthMm": 60 },
                    { "header": "数量", "value": "{{qty}}", "widthMm": 28, "align": "right" },
                  ] },
                { "type": "table", "id": "empty", "xMm": 2, "yMm": 60, "widthMm": 96, "heightMm": 10,
                  "rows": "missing", "showHeader": false,
                  "columns": [{ "header": "h", "value": "{{x}}", "widthMm": 96 }] },
            ]),
            Some(
                json!({ "shop": "混沌", "lines": [{ "name": "笔", "qty": 2 }, { "name": "纸", "qty": 10 }] }),
            ),
        );
        assert!(out.contains(
            r#"<div class="el" data-y="30" data-h="10" data-grow style="left:2mm;top:30mm;width:96mm;min-height:10mm;"><table class="t sans all" style="font-size:9pt"><colgroup><col style="width:8mm"><col style="width:60mm"><col style="width:28mm"></colgroup><thead><tr style="height:5mm"><th>#</th><th>混沌</th><th style="text-align:right">数量</th></tr></thead><tbody><tr style="height:5mm"><td>1</td><td>笔 (混沌)</td><td style="text-align:right">2</td></tr><tr style="height:5mm"><td>2</td><td>纸 (混沌)</td><td style="text-align:right">10</td></tr></tbody></table></div>"#
        ), "{out}");
        assert!(out.contains(r#"<table class="t sans rows" style="font-size:9pt"><colgroup><col style="width:96mm"></colgroup><tbody></tbody></table>"#));
    }

    #[test]
    fn images_are_embedded_once_and_bound_sources_checked() {
        let png = super::super::tests::png_data_url();
        let mut template = template(json!([
            { "type": "image", "id": "logo", "xMm": 0, "yMm": 0, "widthMm": 20, "heightMm": 20,
              "src": png, "fit": "cover" },
            { "type": "image", "id": "photo", "xMm": 0, "yMm": 30, "widthMm": 20, "heightMm": 20,
              "src": "{{photo}}" },
        ]));
        template.page.background = Some(super::super::TemplateBackground {
            image: png.clone(),
            opacity: Some(0.3),
            print: Some(true),
        });
        let data = json!([{ "photo": png }, { "photo": "" }, {}]);
        let out = render_html(&template, Some(&data), PAGE, None).unwrap();
        assert_eq!(
            out.matches(png.as_str()).count(),
            1,
            "one copy of the image"
        );
        assert_eq!(out.matches(r#"<div class="bg i0"></div>"#).count(), 3);
        assert_eq!(
            out.matches(r#"class="img i0" style="background-size:cover""#)
                .count(),
            3
        );
        // Only the first record has a photo.
        assert_eq!(out.matches("background-size:contain").count(), 1);

        let data = json!({ "photo": "data:image/gif;base64,R0lGODdh" });
        let err = render_html(&template, Some(&data), PAGE, None).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidTemplate);
        assert!(
            err.message.starts_with(r#"element "photo": src:"#),
            "{}",
            err.message
        );

        // Background printing is opt-in.
        template.page.background.as_mut().unwrap().print = None;
        let out = render_html(&template, Some(&json!({})), PAGE, None).unwrap();
        assert!(!out.contains(r#"class="bg"#));
    }

    #[test]
    fn grow_text_is_marked_for_the_flow_script() {
        let out = html(
            json!([
                { "type": "text", "id": "g", "xMm": 0, "yMm": 10, "widthMm": 50, "heightMm": 5,
                  "text": "{{address}}", "fit": "grow" },
                { "type": "text", "id": "r", "xMm": 0, "yMm": 20, "widthMm": 50, "heightMm": 5,
                  "text": "rotated", "fit": "grow", "rotation": 180 },
            ]),
            Some(json!({ "address": "很长的地址\n第二行" })),
        );
        assert!(out.contains(r#"data-y="10" data-h="5" data-grow style="left:0mm;top:10mm;width:50mm;min-height:5mm;"#));
        // Rotated boxes do not push others.
        assert!(out.contains(r#"data-y="20" data-h="5" style="left:0mm;top:20mm;width:50mm;min-height:5mm;transform:rotate(180deg);"#));
        assert!(out.contains("很长的地址\n第二行"));
        assert!(out.ends_with("</script></body></html>"));
    }

    #[test]
    fn barcodes_snap_to_the_printer_grid() {
        let elements = json!([
            { "type": "barcode", "id": "b", "xMm": 10.03, "yMm": 20.07, "widthMm": 60,
              "heightMm": 15, "symbology": "code128", "value": "SF123" },
            { "type": "barcode", "id": "q", "xMm": 10.03, "yMm": 40.07, "widthMm": 30,
              "heightMm": 20, "symbology": "qrcode", "value": "x", "rotation": 90 },
        ]);
        let plain = html(elements.clone(), None);
        assert!(plain.contains("left:10.03mm;top:20.07mm;"));
        let snapped = render_html(&template(elements), None, PAGE, Some(203)).unwrap();
        let dpm: f64 = 203.0 / 25.4;
        let x = (10.03 * dpm).round() / dpm;
        let y = (20.07 * dpm).round() / dpm;
        assert!(
            snapped.contains(&format!("left:{}mm;top:{}mm;", num(x), num(y))),
            "{snapped}"
        );
        // The rotated QR box's visible left edge is x + (w - h) / 2.
        let left = (15.03 * dpm).round() / dpm - 5.0;
        let top = (35.07 * dpm).round() / dpm + 5.0;
        assert!(
            snapped.contains(&format!("left:{}mm;top:{}mm;", num(left), num(top))),
            "{snapped}"
        );

        let err = render_html(
            &template(json!([
                { "type": "barcode", "id": "ean", "xMm": 0, "yMm": 0, "widthMm": 40,
                  "heightMm": 20, "symbology": "ean13", "value": "{{ean}}" },
            ])),
            Some(&json!({ "ean": "6901234567891" })),
            PAGE,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidBarcode);
        assert!(
            err.message
                .starts_with(r#"element "ean": value: wrong check digit"#),
            "{}",
            err.message
        );
    }

    #[test]
    fn continuous_templates_use_the_renderer_page() {
        let mut template = template(json!([]));
        template.page.height_mm = None;
        template.page.width_mm = 80.0;
        let page = HtmlPage {
            width_mm: 80.0,
            height_mm: 1000.0,
        };
        let out = render_html(&template, None, page, None).unwrap();
        assert!(out.contains("@page{size:80mm 1000mm;margin:0}"));
        assert!(out.contains(".page{position:relative;width:80mm;height:1000mm;"));
    }
}
