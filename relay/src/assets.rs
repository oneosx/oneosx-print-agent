//! The phone page embedded at compile time (see `build.rs`): `mobile.html`
//! and the UI build's `assets/`.

mod files {
    include!(concat!(env!("OUT_DIR"), "/ui_files.rs"));
}

/// A file of the phone page by its path relative to `ui/dist`, like
/// `mobile.html` or `assets/mobile-abc.js`.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_phone_page_is_embedded_and_sorted_for_lookup() {
        assert!(files::FILES.windows(2).all(|pair| pair[0].0 < pair[1].0));
        let page = get("mobile.html").unwrap();
        assert!(String::from_utf8_lossy(page).contains("<html"));
        assert!(
            files::FILES
                .iter()
                .any(|(name, _)| name.starts_with("assets/"))
        );
        // Only the phone page, not the desktop UI.
        assert!(get("index.html").is_none());
        assert!(get("../Cargo.toml").is_none());
    }
}
