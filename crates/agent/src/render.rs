//! HTML to PDF conversion. The agent defines the interface; the desktop
//! shell implements it with the platform web view (an HTML engine cannot
//! live in this GUI-free crate).

use crate::error::AgentError;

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
