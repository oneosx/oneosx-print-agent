//! HTML to PDF conversion. The agent defines the interface and the HTML
//! sandboxing every implementation applies; the desktop shell implements it
//! with the platform web view (an HTML engine cannot live in this GUI-free
//! crate).

use crate::error::AgentError;

/// Only inline content and `data:` URLs may be used by the document.
/// [`sandbox_html`] embeds it; engines that accept a policy for every
/// document they load also get it directly.
pub const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; img-src data:; \
     style-src 'unsafe-inline'; font-src data:; media-src data:; \
     script-src 'unsafe-inline'; connect-src 'none'; frame-src 'none'; \
     object-src 'none'; base-uri 'none'; form-action 'none'";

/// Physical page the HTML is laid out on. Margins are zero; the document's
/// own CSS provides spacing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HtmlPage {
    pub width_mm: f32,
    pub height_mm: f32,
}

/// Converts self-contained HTML into a paginated PDF.
///
/// Implementations must not load anything from the network or the file
/// system (only `data:` URLs and inline content), must not give the page
/// access to IPC, and must finish or fail within `timeout`.
/// Blocking; called from a blocking thread.
pub trait HtmlRenderer: Send + Sync + 'static {
    /// Errors: `render_failed`.
    fn render(
        &self,
        html: &str,
        page: HtmlPage,
        timeout: std::time::Duration,
    ) -> Result<Vec<u8>, AgentError>;
}

/// Returns `html` with a restrictive Content-Security-Policy `<meta>` as the
/// first element of its head. The policy blocks every external request
/// (network and file system) while keeping inline styles, inline scripts and
/// `data:` images/fonts working. Renderers apply it before loading the
/// document, in addition to their engine-level request blocking.
pub fn sandbox_html(html: &str) -> String {
    let meta = format!(
        r#"<meta http-equiv="Content-Security-Policy" content="{CONTENT_SECURITY_POLICY}">"#
    );
    if let Some(end) = find_start_tag_end(html, "head") {
        return insert_at(html, end + 1, &meta);
    }
    if let Some(end) = find_start_tag_end(html, "html") {
        return insert_at(html, end + 1, &format!("<head>{meta}</head>"));
    }
    if let Some(end) = find_doctype_end(html) {
        return insert_at(html, end + 1, &meta);
    }
    format!("{meta}{html}")
}

fn insert_at(html: &str, index: usize, text: &str) -> String {
    let (before, after) = html.split_at(index);
    format!("{before}{text}{after}")
}

/// Returns the byte index of the `>` that closes the first start tag named
/// `name`, skipping comments and the contents of `<script>`/`<style>`.
fn find_start_tag_end(html: &str, name: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let name = name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // Skip comments.
        if bytes[i..].starts_with(b"<!--") {
            let rest = &bytes[i + 4..];
            let end = find_bytes(rest, b"-->")?;
            i = i + 4 + end + 3;
            continue;
        }
        if tag_matches(bytes, i + 1, name) {
            let end = find_tag_close(bytes, i + 1 + name.len())?;
            if is_raw_text(name) && !matches!(bytes[end.saturating_sub(1)], b'/') {
                // A raw text element: its contents are not markup.
                if let Some(close) = find_raw_text_close(bytes, end + 1, name) {
                    i = close;
                    continue;
                }
                return None;
            }
            return Some(end);
        }
        for raw in [b"script".as_slice(), b"style".as_slice()] {
            if tag_matches(bytes, i + 1, raw) {
                let end = find_tag_close(bytes, i + 1 + raw.len())?;
                if !matches!(bytes[end.saturating_sub(1)], b'/') {
                    i = find_raw_text_close(bytes, end + 1, raw)?;
                }
                break;
            }
        }
        i += 1;
    }
    None
}

/// Whether `bytes[start..]` starts with the tag name `name` followed by a
/// tag-name boundary.
fn tag_matches(bytes: &[u8], start: usize, name: &[u8]) -> bool {
    let end = start + name.len();
    end <= bytes.len()
        && bytes[start..end].eq_ignore_ascii_case(name)
        && (end == bytes.len() || matches!(bytes[end], b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/'))
}

fn is_raw_text(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b"script") || name.eq_ignore_ascii_case(b"style")
}

fn find_tag_close(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    let mut quote = None;
    while i < bytes.len() {
        let byte = bytes[i];
        match quote {
            Some(q) if byte == q => quote = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'>' => return Some(i),
            None => {}
        }
        i += 1;
    }
    None
}

/// Finds the `>` of the closing tag `</name...>` starting at `from`.
fn find_raw_text_close(bytes: &[u8], from: usize, name: &[u8]) -> Option<usize> {
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'<' && i + 2 + name.len() <= bytes.len() && bytes[i + 1] == b'/' {
            let end = i + 2 + name.len();
            if bytes[i + 2..end].eq_ignore_ascii_case(name) {
                return find_tag_close(bytes, end);
            }
        }
        i += 1;
    }
    None
}

fn find_doctype_end(html: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    const DOCTYPE: &[u8] = b"<!doctype";
    if bytes.len() < i + DOCTYPE.len() || !bytes[i..i + DOCTYPE.len()].eq_ignore_ascii_case(DOCTYPE)
    {
        return None;
    }
    find_tag_close(bytes, i + DOCTYPE.len())
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn csp_meta_count(html: &str) -> usize {
        html.matches("Content-Security-Policy").count()
    }

    #[test]
    fn csp_is_inserted_into_head() {
        let html = "<!doctype html><html><head><title>x</title></head><body>hi</body></html>";
        let result = sandbox_html(html);
        assert_eq!(csp_meta_count(&result), 1);
        let head = result.find("<head>").unwrap();
        let meta = result.find("Content-Security-Policy").unwrap();
        let title = result.find("<title>").unwrap();
        assert!(head < meta && meta < title);
    }

    #[test]
    fn csp_handles_attributes_and_case() {
        let html = "<HTML><HEAD lang=\"zh\"><style>p{}</style></HEAD><BODY>x</BODY></HTML>";
        let result = sandbox_html(html);
        assert_eq!(csp_meta_count(&result), 1);
        let meta = result.find("Content-Security-Policy").unwrap();
        let style = result.find("<style>").unwrap();
        assert!(meta < style);
    }

    #[test]
    fn csp_adds_head_after_html_when_missing() {
        let html = "<html lang=\"en\"><body>x</body></html>";
        let result = sandbox_html(html);
        assert_eq!(csp_meta_count(&result), 1);
        assert!(result.contains("<head><meta"));
        assert!(result.ends_with("<body>x</body></html>"));
    }

    #[test]
    fn csp_follows_doctype_for_fragments() {
        let html = "<!doctype html><div>x</div>";
        let result = sandbox_html(html);
        assert_eq!(csp_meta_count(&result), 1);
        assert!(result.starts_with("<!doctype html><meta"));
    }

    #[test]
    fn csp_is_prepended_without_any_wrapper() {
        let html = "<div>x</div>";
        let result = sandbox_html(html);
        assert_eq!(csp_meta_count(&result), 1);
        assert!(result.starts_with("<meta"));
        assert!(result.ends_with("<div>x</div>"));
    }

    #[test]
    fn header_and_script_text_are_not_mistaken_for_head() {
        let html = "<head></head><script>const x = \"<head>\";</script><header>h</header>";
        let result = sandbox_html(html);
        assert_eq!(csp_meta_count(&result), 1);
        let meta = result.find("Content-Security-Policy").unwrap();
        let script = result.find("<script>").unwrap();
        assert!(meta < script);
        let head_close = result.find("</head>").unwrap();
        assert!(meta < head_close);
    }

    #[test]
    fn comment_with_head_is_ignored() {
        let html = "<!-- <head> --><html><head></head></html>";
        let result = sandbox_html(html);
        assert_eq!(csp_meta_count(&result), 1);
        let comment = result.find("<!--").unwrap();
        let meta = result.find("Content-Security-Policy").unwrap();
        assert!(comment < meta);
    }

    #[test]
    fn script_text_before_head_is_not_markup() {
        let html = "<script>const fake = \"<head>\";</script><head><title>x</title></head>";
        let result = sandbox_html(html);
        assert_eq!(csp_meta_count(&result), 1);
        let meta = result.find("Content-Security-Policy").unwrap();
        let script_end = result.find("</script>").unwrap();
        assert!(meta > script_end);
        assert!(meta < result.find("<title>").unwrap());
    }
}
