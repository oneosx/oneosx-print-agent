//! The UI build embedded at compile time (see `build.rs`): the admin UI at
//! `/admin/`, and the phone page the agent serves at `/m/`.

use std::borrow::Cow;

use oneosx_print_agent::StaticAssets;

mod files {
    include!(concat!(env!("OUT_DIR"), "/ui_files.rs"));
}

/// A file of the UI build by its path relative to `ui/dist`, like
/// `index.html` or `assets/index-abc.js`.
pub fn get(path: &str) -> Option<&'static [u8]> {
    files::FILES
        .binary_search_by(|(name, _)| (*name).cmp(path))
        .ok()
        .map(|index| files::FILES[index].1)
}

/// MIME type by file extension.
pub fn mime(path: &str) -> &'static str {
    let extension = path.rsplit_once('.').map_or("", |(_, ext)| ext);
    match extension {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Serves the phone page and its assets to the agent.
pub struct EmbeddedAssets;

impl StaticAssets for EmbeddedAssets {
    fn get(&self, path: &str) -> Option<(Cow<'static, [u8]>, String)> {
        get(path).map(|bytes| (Cow::Borrowed(bytes), mime(path).to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ui_build_is_embedded_and_sorted_for_lookup() {
        assert!(files::FILES.windows(2).all(|pair| pair[0].0 < pair[1].0));
        let index = get("index.html").unwrap();
        assert!(String::from_utf8_lossy(index).contains("<html"));
        assert!(get("mobile.html").is_some());
        assert!(get("../Cargo.toml").is_none());
    }
}
