//! Embeds the phone page of the UI build (`ui/dist/mobile.html` and
//! `ui/dist/assets/`) into the binary, so a phone that scans a relay pairing
//! QR code opens it from the relay over HTTPS.

// A build script reports problems by panicking.
#![allow(clippy::expect_used)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    let dist = manifest.join("../ui/dist");
    println!("cargo:rerun-if-changed={}", dist.display());
    let dist = dist
        .canonicalize()
        .expect("ui/dist is missing: run `pnpm --dir ui build` first");
    let page = dist.join("mobile.html");
    assert!(
        page.is_file(),
        "ui/dist has no mobile.html: run `pnpm --dir ui build` first"
    );

    let mut files = vec![("mobile.html".to_owned(), page)];
    collect(&dist, &dist.join("assets"), &mut files);
    files.sort();

    let mut out = String::from("pub static FILES: &[(&str, &[u8])] = &[\n");
    for (name, path) in &files {
        writeln!(out, "    ({name:?}, include_bytes!({:?})),", path.display()).expect("write");
    }
    out.push_str("];\n");
    let target = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets it"));
    std::fs::write(target.join("ui_files.rs"), out).expect("write ui_files.rs");
}

/// Files under `dir` as (`/`-separated path relative to `root`, absolute
/// path). Hidden files are skipped.
fn collect(root: &Path, dir: &Path, files: &mut Vec<(String, PathBuf)>) {
    let entries = std::fs::read_dir(dir).expect("read ui/dist/assets");
    for entry in entries {
        let path = entry.expect("read ui/dist entry").path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name.is_empty() || name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect(root, &path, files);
        } else {
            let relative = path
                .strip_prefix(root)
                .expect("inside ui/dist")
                .components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            files.push((relative, path));
        }
    }
}
