use base64::engine::general_purpose::STANDARD;
use serde_json::json;

use super::*;
use crate::error::ErrorCode;
use crate::job::{ContentType, JobContent, JobState};

/// A 1x1 PNG data URL.
pub(super) fn png_data_url() -> String {
    let image = image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]));
    let mut png = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    format!("data:image/png;base64,{}", STANDARD.encode(png))
}

fn parse(elements: serde_json::Value) -> PrintTemplate {
    serde_json::from_value(json!({
        "version": 1,
        "name": "面单",
        "page": { "widthMm": 100, "heightMm": 150 },
        "elements": elements,
    }))
    .unwrap()
}

fn text(id: &str) -> serde_json::Value {
    json!({ "type": "text", "id": id, "xMm": 5, "yMm": 5, "widthMm": 50, "heightMm": 10, "text": "x" })
}

fn err_of(template: &PrintTemplate) -> AgentError {
    validate(template).unwrap_err()
}

#[test]
fn template_json_matches_the_api_shape() {
    let template: PrintTemplate = serde_json::from_value(json!({
        "version": 1,
        "name": "面单",
        "page": {
            "widthMm": 100, "heightMm": 150,
            "background": { "image": png_data_url(), "opacity": 0.5, "print": true }
        },
        "elements": [
            { "type": "text", "id": "t", "name": "收件人", "xMm": 5, "yMm": 5, "widthMm": 50, "heightMm": 10,
              "rotation": 90, "locked": true, "hidden": false, "visibleIf": "name",
              "text": "{{name}}", "fontFamily": "serif", "fontSizePt": 12, "bold": true,
              "italic": true, "underline": true, "align": "justify", "verticalAlign": "middle",
              "lineHeight": 1.4, "letterSpacingMm": 0.1, "wrap": false, "fit": "grow",
              "color": "#112233", "background": "#ffffff" },
            { "type": "barcode", "id": "b", "xMm": 5, "yMm": 20, "widthMm": 80, "heightMm": 15,
              "symbology": "qrcode", "value": "{{code}}", "showText": false, "textSizePt": 7,
              "errorCorrection": "H" },
            { "type": "line", "id": "l", "xMm": 0, "yMm": 40, "widthMm": 100, "heightMm": 1,
              "direction": "vertical", "thicknessMm": 0.5, "style": "dashed", "color": "#000000" },
            { "type": "rect", "id": "r", "xMm": 0, "yMm": 0, "widthMm": 100, "heightMm": 150,
              "borderMm": 0.5, "style": "dotted", "color": "#000000", "fill": "#eeeeee", "radiusMm": 2 },
            { "type": "image", "id": "i", "xMm": 0, "yMm": 0, "widthMm": 20, "heightMm": 20,
              "src": "{{logo}}", "fit": "cover" },
            { "type": "table", "id": "tb", "xMm": 5, "yMm": 60, "widthMm": 90, "heightMm": 20,
              "rows": "items", "showHeader": true, "headerBold": false, "fontFamily": "mono",
              "fontSizePt": 8, "borders": "all", "rowHeightMm": 5,
              "columns": [{ "header": "品名", "value": "{{name}}", "widthMm": 60, "align": "right" }] },
        ],
    }))
    .unwrap();
    assert_eq!(template.version, 1);
    assert_eq!(template.elements.len(), 6);
    assert_eq!(
        template.elements[1],
        TemplateElement::Barcode(BarcodeElement {
            id: "b".into(),
            name: None,
            x_mm: 5.0,
            y_mm: 20.0,
            width_mm: 80.0,
            height_mm: 15.0,
            rotation: None,
            locked: None,
            hidden: None,
            visible_if: None,
            symbology: BarcodeSymbology::Qrcode,
            value: "{{code}}".into(),
            show_text: Some(false),
            text_size_pt: Some(7.0),
            error_correction: Some(ErrorCorrection::H),
        })
    );
    // Round-trips through JSON.
    let json = serde_json::to_value(&template).unwrap();
    assert_eq!(
        serde_json::from_value::<PrintTemplate>(json).unwrap(),
        template
    );

    // Unknown fields are refused everywhere, including inside elements.
    for (path, bad) in [
        (
            "root",
            json!({ "version": 1, "page": { "widthMm": 100, "heightMm": 150 }, "elements": [], "extra": 1 }),
        ),
        (
            "page",
            json!({ "version": 1, "page": { "widthMm": 100, "heightMm": 150, "margin": 0 }, "elements": [] }),
        ),
        (
            "element",
            json!({ "version": 1, "page": { "widthMm": 100, "heightMm": 150 },
            "elements": [{ "type": "text", "id": "t", "xMm": 0, "yMm": 0, "widthMm": 10, "heightMm": 10, "text": "x", "colour": "#000" }] }),
        ),
        (
            "type",
            json!({ "version": 1, "page": { "widthMm": 100, "heightMm": 150 },
            "elements": [{ "type": "circle", "id": "c", "xMm": 0, "yMm": 0, "widthMm": 10, "heightMm": 10 }] }),
        ),
        (
            "symbology",
            json!({ "version": 1, "page": { "widthMm": 100, "heightMm": 150 },
            "elements": [{ "type": "barcode", "id": "b", "xMm": 0, "yMm": 0, "widthMm": 10, "heightMm": 10, "symbology": "code11", "value": "1" }] }),
        ),
    ] {
        assert!(
            serde_json::from_value::<PrintTemplate>(bad).is_err(),
            "{path}"
        );
    }
}

#[test]
fn limits_name_the_element_and_field() {
    // Page.
    let mut t = parse(json!([]));
    t.page.width_mm = 9.9;
    assert_eq!(err_of(&t).code, ErrorCode::InvalidTemplate);
    assert!(
        err_of(&t).message.contains("page.widthMm"),
        "{}",
        err_of(&t).message
    );
    t.page.width_mm = 100.0;
    t.page.height_mm = Some(2000.1);
    assert!(err_of(&t).message.contains("page.heightMm"));
    t.page.height_mm = None;
    assert!(validate(&t).is_ok());
    t.page.height_mm = Some(9.0);
    assert!(err_of(&t).message.contains("page.heightMm"));
    t.page.height_mm = Some(150.0);
    t.page.background = Some(TemplateBackground {
        image: "data:image/gif;base64,R0lGODdh".into(),
        opacity: None,
        print: None,
    });
    assert!(err_of(&t).message.contains("page.background.image"));
    t.page.background = Some(TemplateBackground {
        image: png_data_url(),
        opacity: Some(1.5),
        print: None,
    });
    assert!(err_of(&t).message.contains("page.background.opacity"));

    // Version and name.
    t = parse(json!([]));
    t.version = 2;
    assert!(err_of(&t).message.contains("version"));
    t.version = 1;
    t.name = Some("x".repeat(101));
    assert!(err_of(&t).message.contains("name"));

    // Elements: ids and count.
    t = parse(json!([text("a"), text("a")]));
    let err = err_of(&t);
    assert!(err.message.contains(r#"element "a""#) && err.message.contains("more than once"));
    t = parse(json!([text("")]));
    assert!(err_of(&t).message.contains("elements[0].id"));
    t = parse(json!([text(&"x".repeat(65))]));
    assert!(err_of(&t).message.contains("elements[0].id"));
    let many: Vec<_> = (0..501).map(|i| text(&format!("e{i}"))).collect();
    t = parse(json!(many));
    assert!(err_of(&t).message.contains("500"));

    // Box and rotation.
    for (field, edit) in [
        ("xMm", 2000.1),
        ("yMm", -1000.1),
        ("widthMm", 0.05),
        ("heightMm", 2000.1),
    ] {
        let mut element = text("t");
        element[field] = json!(edit);
        let err = err_of(&parse(json!([element])));
        assert!(
            err.message.contains(r#"element "t""#) && err.message.contains(field),
            "{err}"
        );
    }
    let mut element = text("t");
    element["rotation"] = json!(45);
    let err = err_of(&parse(json!([element])));
    assert!(err.message.contains("rotation"));
    let mut element = text("t");
    element["xMm"] = json!("5");
    assert!(
        serde_json::from_value::<PrintTemplate>(json!({
            "version": 1, "page": { "widthMm": 100, "heightMm": 150 }, "elements": [element]
        }))
        .is_err()
    );

    // Text.
    let mut element = text("t");
    element["text"] = json!("字".repeat(10_001));
    let err = err_of(&parse(json!([element])));
    assert!(err.message.contains(r#"element "t""#) && err.message.contains("text"));
    for (field, value) in [
        ("fontSizePt", json!(3.5)),
        ("lineHeight", json!(3.5)),
        ("letterSpacingMm", json!(11.0)),
        ("color", json!("red")),
        ("background", json!("#fff")),
    ] {
        let mut element = text("t");
        element[field] = json!(value);
        let err = err_of(&parse(json!([element])));
        assert!(err.message.contains(field), "{err}");
    }

    // Barcode, line, rect.
    let mut element = json!({ "type": "barcode", "id": "b", "xMm": 0, "yMm": 0, "widthMm": 40,
        "heightMm": 10, "symbology": "code128", "value": "1", "textSizePt": 80 });
    assert!(
        err_of(&parse(json!([element.clone()])))
            .message
            .contains("textSizePt")
    );
    element["textSizePt"] = json!(8);
    assert!(validate(&parse(json!([element]))).is_ok());
    let line = json!({ "type": "line", "id": "l", "xMm": 0, "yMm": 0, "widthMm": 10, "heightMm": 1,
        "thicknessMm": 0.01 });
    assert!(
        err_of(&parse(json!([line])))
            .message
            .contains("thicknessMm")
    );
    let rect = json!({ "type": "rect", "id": "r", "xMm": 0, "yMm": 0, "widthMm": 10, "heightMm": 10,
        "borderMm": 11 });
    assert!(err_of(&parse(json!([rect]))).message.contains("borderMm"));

    // Images: only PNG/JPEG data URLs that decode, at most 10 MB.
    let mut element = json!({ "type": "image", "id": "i", "xMm": 0, "yMm": 0, "widthMm": 10,
        "heightMm": 10, "src": "https://example.com/a.png" });
    assert!(
        err_of(&parse(json!([element.clone()])))
            .message
            .contains("data: URL")
    );
    element["src"] = json!("data:image/png;base64,iVBORw0KGgo=");
    assert!(
        err_of(&parse(json!([element.clone()])))
            .message
            .contains("cannot read")
    );
    element["src"] = json!(format!(
        "data:image/png;base64,{}",
        STANDARD.encode(vec![0u8; 10 * 1024 * 1024 + 1])
    ));
    assert!(
        err_of(&parse(json!([element.clone()])))
            .message
            .contains("10 MB")
    );
    element["src"] = json!("data:image/png;base64,!!!");
    assert!(err_of(&parse(json!([element]))).message.contains("base64"));
    // A placeholder source is checked when rendered.
    assert!(
        validate(&parse(
            json!([{ "type": "image", "id": "i", "xMm": 0, "yMm": 0,
        "widthMm": 10, "heightMm": 10, "src": "{{logo}}" }])
        ))
        .is_ok()
    );

    // Tables.
    let column = json!({ "header": "h", "value": "{{v}}", "widthMm": 10 });
    let mut table = json!({ "type": "table", "id": "tb", "xMm": 0, "yMm": 0, "widthMm": 50,
        "heightMm": 10, "rows": "rows", "columns": [column.clone()] });
    assert!(validate(&parse(json!([table.clone()]))).is_ok());
    table["columns"] = json!(vec![column.clone(); 21]);
    assert!(
        err_of(&parse(json!([table.clone()])))
            .message
            .contains("columns")
    );
    table["columns"] = json!([]);
    assert!(
        err_of(&parse(json!([table.clone()])))
            .message
            .contains("columns")
    );
    table["columns"] = json!([{ "header": "h", "value": "{{v}}", "widthMm": 0.5 }]);
    assert!(
        err_of(&parse(json!([table.clone()])))
            .message
            .contains("columns[0].widthMm")
    );
    table["columns"] = json!([column]);
    table["rowHeightMm"] = json!(1.0);
    assert!(
        err_of(&parse(json!([table.clone()])))
            .message
            .contains("rowHeightMm")
    );
    table["rowHeightMm"] = json!(0.0);
    assert!(validate(&parse(json!([table]))).is_ok());

    // NaN and infinities are refused (they cannot come from JSON, but from
    // an in-process caller building the struct).
    let mut t = parse(json!([text("t")]));
    if let TemplateElement::Text(element) = &mut t.elements[0] {
        element.width_mm = f64::NAN;
    }
    assert!(err_of(&t).message.contains("widthMm"));
}

#[test]
fn a_waybill_renders_with_chinese_text_a_code128_a_qr_code_and_a_table() {
    let template: PrintTemplate = serde_json::from_value(json!({
        "version": 1,
        "name": "电子面单 100×150",
        "page": { "widthMm": 100, "heightMm": 150 },
        "elements": [
            { "type": "text", "id": "title", "xMm": 4, "yMm": 4, "widthMm": 60, "heightMm": 8,
              "text": "混沌快递 标准面单", "fontSizePt": 14, "bold": true },
            { "type": "text", "id": "date", "xMm": 60, "yMm": 4, "widthMm": 36, "heightMm": 8,
              "text": "{{date}}", "fontSizePt": 9, "align": "right", "color": "#555555" },
            { "type": "rect", "id": "frame", "xMm": 3, "yMm": 3, "widthMm": 94, "heightMm": 144,
              "borderMm": 0.3, "radiusMm": 1.5 },
            { "type": "line", "id": "rule1", "xMm": 4, "yMm": 13, "widthMm": 92, "heightMm": 0.3,
              "thicknessMm": 0.4 },
            { "type": "text", "id": "bigcode", "xMm": 6, "yMm": 16, "widthMm": 88, "heightMm": 14,
              "text": "{{code}}", "fontSizePt": 26, "bold": true, "letterSpacingMm": 0.6 },
            { "type": "barcode", "id": "bc", "xMm": 8, "yMm": 32, "widthMm": 84, "heightMm": 18,
              "symbology": "code128", "value": "{{code}}", "textSizePt": 9 },
            { "type": "barcode", "id": "qr", "xMm": 74, "yMm": 54, "widthMm": 20, "heightMm": 20,
              "symbology": "qrcode", "value": "https://oneosx.com/t/{{code}}", "showText": false },
            { "type": "text", "id": "to", "xMm": 6, "yMm": 54, "widthMm": 66, "heightMm": 20,
              "text": "收：{{receiver.name}}\n{{receiver.phone}}\n{{receiver.address}}",
              "fontSizePt": 10, "lineHeight": 1.3, "fit": "grow" },
            { "type": "line", "id": "rule2", "xMm": 4, "yMm": 78, "widthMm": 92, "heightMm": 0.3,
              "thicknessMm": 0.2, "style": "dashed" },
            { "type": "table", "id": "items", "xMm": 6, "yMm": 82, "widthMm": 88, "heightMm": 20,
              "rows": "items", "rowHeightMm": 6, "fontSizePt": 8,
              "columns": [
                { "header": "品名", "value": "{{name}}", "widthMm": 40 },
                { "header": "数量", "value": "{{qty}}", "widthMm": 16, "align": "right" },
                { "header": "备注", "value": "{{$index}}. {{note}}", "widthMm": 32 }
              ] },
            { "type": "text", "id": "footer", "xMm": 6, "yMm": 140, "widthMm": 88, "heightMm": 5,
              "text": "共 {{$count}} 件 · 打印时间 {{date}}", "fontSizePt": 8, "align": "center" }
        ]
    }))
    .unwrap();
    validate(&template).unwrap();
    let data = json!({
        "code": "SF1234567890123",
        "date": "2026-12-17 10:30",
        "$count": 2,
        "receiver": {
            "name": "张三",
            "phone": "138 0000 0000",
            "address": "上海市浦东新区张江路 88 号 <3 楼> & 东侧"
        },
        "items": [
            { "name": "打印纸 80mm", "qty": 2, "note": "易碎" },
            { "name": "碳带", "qty": 1, "note": "" }
        ]
    });
    let page = crate::render::HtmlPage {
        width_mm: 100.0,
        height_mm: 150.0,
    };
    let html = render_html(&template, Some(&data), page, Some(203)).unwrap();
    assert!(html.contains("@page{size:100mm 150mm;margin:0}"));
    assert!(html.contains("<title>电子面单 100×150</title>"));
    assert!(
        html.contains(
            "收：张三\n138 0000 0000\n上海市浦东新区张江路 88 号 &lt;3 楼&gt; &amp; 东侧"
        )
    );
    assert!(html.contains("<th>品名</th><th style=\"text-align:right\">数量</th><th>备注</th>"));
    assert!(html.contains("<td>1. 易碎</td>"));
    assert!(html.contains("<td>2. </td>"));
    assert!(html.contains("共 2 件 · 打印时间 2026-12-17 10:30"));
    // Code 128 and QR symbols are inline SVG, the QR snapped to 203 dpi.
    assert_eq!(html.matches("<svg ").count(), 2);
    assert!(html.contains(">SF1234567890123</text>"));
    assert!(html.contains("<script>"));
    // Rendered once, the HTML fits a single page per record.
    assert_eq!(html.matches(r#"<div class="page">"#).count(), 1);
    // Save for inspection when asked (`cargo test ... -- --nocapture`).
    if std::env::var_os("ONEOSX_DUMP_TEMPLATE_HTML").is_some() {
        std::fs::write("/tmp/waybill-template.html", &html).unwrap();
    }
}

#[tokio::test]
async fn a_template_job_reaches_the_printer_through_the_html_renderer() {
    use std::time::Duration;

    use crate::job::{JobRequest, Source};
    use crate::model::PrinterState;
    use crate::system::Document;
    use crate::testing::{FakeHtmlRenderer, FakeSystem, TestAgent, eventually};

    let renderer = FakeHtmlRenderer::ok(crate::document::test_page_pdf());
    let t = TestAgent::start_with_html(
        FakeSystem::new(&[("Printer A", PrinterState::Ready)]),
        renderer.clone(),
    )
    .await;
    let template = parse(json!([
        { "type": "text", "id": "t", "xMm": 2, "yMm": 2, "widthMm": 40, "heightMm": 6,
          "text": "{{name}}" },
        { "type": "barcode", "id": "b", "xMm": 2, "yMm": 10, "widthMm": 50, "heightMm": 12,
          "symbology": "code128", "value": "{{code}}" },
    ]));
    let printer = t.agent.printers().into_iter().next().unwrap();
    let request = JobRequest {
        printer: Some(printer.id.clone()),
        content: JobContent::Template {
            template: Box::new(template),
            data: Some(json!([
                { "name": "第一页", "code": "SF0001" },
                { "name": "第二页", "code": "SF0002" },
            ])),
        },
        copies: None,
        idempotency_key: None,
        document_name: None,
        options: None,
    };
    let record = t.agent.submit(request, Source::Local).unwrap();
    assert_eq!(record.content_type, ContentType::Template);
    eventually("the template job to be printed", || {
        t.agent
            .jobs()
            .first()
            .is_some_and(|r| r.id == record.id && r.state == JobState::Printed)
    })
    .await;
    let calls = renderer.calls();
    assert_eq!(calls.len(), 1);
    let html = &calls[0].html;
    assert!(html.contains("第一页") && html.contains("第二页"));
    assert_eq!(html.matches(r#"<div class="page">"#).count(), 2);
    // No paper option: the template's 100x150 page is the paper. The
    // renderer gets the page padded by 0.5% (rounded up to 1 mm) so WebKit
    // engines do not spill a page; the PDF is cropped back afterwards.
    assert_eq!(calls[0].page.width_mm, 100.0);
    assert_eq!(
        calls[0].page.height_mm,
        150.0 + crate::document::template_pad_mm(150.0)
    );
    assert!(calls[0].timeout > Duration::ZERO);
    // System printers get the rendered PDF.
    let documents = t.fake.documents();
    assert_eq!(documents.len(), 1);
    assert!(matches!(documents[0].2, Document::Pdf(_)));

    // Invalid template data fails at submit: no job is created.
    let bad = JobRequest {
        printer: Some(printer.id.clone()),
        content: JobContent::Template {
            template: Box::new(parse(json!([
                { "type": "barcode", "id": "ean", "xMm": 0, "yMm": 0, "widthMm": 40,
                  "heightMm": 10, "symbology": "ean13", "value": "6901234567891" },
            ]))),
            data: None,
        },
        copies: None,
        idempotency_key: None,
        document_name: None,
        options: None,
    };
    let err = t.agent.submit(bad, Source::Local).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidBarcode);
    assert!(err.message.contains(r#"element "ean""#));
    assert_eq!(t.agent.jobs().len(), 1);

    // Too many records.
    let many: Vec<_> = (0..1001).map(|i| json!({ "name": i })).collect();
    let request = JobRequest {
        printer: Some(printer.id.clone()),
        content: JobContent::Template {
            template: Box::new(parse(json!([text("t")]))),
            data: Some(json!(many)),
        },
        copies: None,
        idempotency_key: None,
        document_name: None,
        options: None,
    };
    assert_eq!(
        t.agent.submit(request, Source::Local).unwrap_err().code,
        ErrorCode::TooManyPages
    );
}

#[test]
fn a_continuous_template_takes_the_roll_and_snaps_barcodes_to_its_dots() {
    use crate::document::{PreparedDocument, prepare};
    use crate::model::{CommandLanguage, Media, PrinterProfile};
    use crate::printers::raw_capabilities;

    let profile = PrinterProfile {
        language: CommandLanguage::Tspl,
        dpi: 203,
        media: Some(Media {
            width_mm: 80.0,
            height_mm: None,
            gap_mm: 0.0,
        }),
        ..Default::default()
    };
    let capabilities = raw_capabilities(&profile);
    let mut template = parse(json!([
        { "type": "barcode", "id": "b", "xMm": 3.03, "yMm": 4.04, "widthMm": 60, "heightMm": 12,
          "symbology": "code128", "value": "123456" },
    ]));
    template.page.width_mm = 80.0;
    template.page.height_mm = None;
    let content = || JobContent::Template {
        template: Box::new(template.clone()),
        data: None,
    };
    // No paper option: the printer's 80 mm roll, laid out on the continuous
    // page length; the barcode is snapped to the 203 dpi dot grid.
    let PreparedDocument::Html { html, page, .. } =
        prepare(content(), None, &capabilities, 1, Some(profile.dpi)).unwrap()
    else {
        panic!("expected html");
    };
    assert_eq!(page.width_mm, 80.0);
    assert_eq!(page.height_mm, crate::document::CONTINUOUS_HTML_PAGE_MM);
    let dpm: f64 = 203.0 / 25.4;
    let x = (3.03 * dpm).round() / dpm;
    let y = (4.04 * dpm).round() / dpm;
    assert!(
        html.contains(&format!("left:{}mm;top:{}mm;", num(x), num(y))),
        "{html}"
    );
    assert!(html.contains(".page{position:relative;width:80mm;height:"));
    assert!(html.contains(&format!(
        "height:{}mm;",
        num(f64::from(crate::document::CONTINUOUS_HTML_PAGE_MM))
    )));

    // Without a raster dpi (system printers) nothing is snapped.
    let PreparedDocument::Html { html, .. } =
        prepare(content(), None, &capabilities, 1, None).unwrap()
    else {
        panic!("expected html");
    };
    assert!(html.contains("left:3.03mm;top:4.04mm;"));

    // Header, footer and margins are HTML-only.
    let err = prepare(
        content(),
        Some(crate::model::PrintOptions {
            footer: Some("<p>1</p>".to_owned()),
            ..Default::default()
        }),
        &capabilities,
        1,
        None,
    )
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::BadRequest);

    // A fixed-size template on the 80 mm roll: the roll takes any length.
    let mut fixed = template.clone();
    fixed.page.height_mm = Some(150.0);
    let PreparedDocument::Html { html, page, .. } = prepare(
        JobContent::Template {
            template: Box::new(fixed),
            data: None,
        },
        None,
        &capabilities,
        1,
        None,
    )
    .unwrap() else {
        panic!("expected html");
    };
    assert_eq!((page.width_mm, page.height_mm), (80.0, 150.0));
    assert!(html.contains(".page{position:relative;width:80mm;height:150mm;"));

    // A system printer without a roll cannot take a continuous template
    // unless the job gives a paper size.
    let sheet = crate::model::Capabilities {
        documents: true,
        papers: vec![crate::model::Paper {
            id: "a4".to_owned(),
            name: "A4".to_owned(),
            width_mm: 210.0,
            height_mm: 297.0,
        }],
        default_paper: Some("a4".to_owned()),
        custom_paper: true,
        trays: Vec::new(),
        duplex: false,
        color: false,
        dpi: Some(300),
    };
    let err = prepare(content(), None, &sheet, 1, None).unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedOption);
    let PreparedDocument::Html { page, .. } = prepare(
        content(),
        Some(crate::model::PrintOptions {
            paper_size: Some(crate::model::PaperSize {
                width_mm: 80.0,
                height_mm: 200.0,
            }),
            ..Default::default()
        }),
        &sheet,
        1,
        None,
    )
    .unwrap() else {
        panic!("expected html");
    };
    assert_eq!((page.width_mm, page.height_mm), (80.0, 200.0));

    // A fixed-size template on a printer with custom paper uses its page
    // size as the paper.
    let mut fixed = template.clone();
    fixed.page.height_mm = Some(150.0);
    let PreparedDocument::Html { page, .. } = prepare(
        JobContent::Template {
            template: Box::new(fixed),
            data: None,
        },
        None,
        &sheet,
        1,
        None,
    )
    .unwrap() else {
        panic!("expected html");
    };
    assert_eq!((page.width_mm, page.height_mm), (80.0, 150.0));
}
