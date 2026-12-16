//! Serves the phone page from the frontend Tauri embedded in the binary, so
//! the agent and the desktop window share one copy of the assets.

use std::borrow::Cow;

use oneosx_print_agent::StaticAssets;
use tauri::AppHandle;

pub struct EmbeddedAssets(pub AppHandle);

impl StaticAssets for EmbeddedAssets {
    fn get(&self, path: &str) -> Option<(Cow<'static, [u8]>, String)> {
        // Development builds load the UI from the Vite dev server and embed
        // nothing; the phone page is then unavailable.
        let asset = self.0.asset_resolver().get(path.to_owned())?;
        let mime = asset.mime_type().to_owned();
        Some((Cow::Owned(asset.bytes().to_vec()), mime))
    }
}
