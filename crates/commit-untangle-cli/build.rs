use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=GITSCOPE_DIST_DIR");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let dist_dir = env::var_os("GITSCOPE_DIST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir.join("../../gitscope/dist-server"));

    println!("cargo:rerun-if-changed={}", dist_dir.display());

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let dest_path = out_dir.join("gitscope_assets.rs");

    let mut files = Vec::new();
    if dist_dir.join("index.html").is_file() {
        collect_files(&dist_dir, &dist_dir, &mut files);
        files.sort_by(|a, b| a.0.cmp(&b.0));
    }

    let mut code = String::new();
    let available = !files.is_empty();
    code.push_str(&format!(
        "pub const EMBEDDED_UI_AVAILABLE: bool = {available};\n\n"
    ));
    if files.is_empty() {
        code.push_str(
            "pub fn lookup_embedded_asset(_path: &str) -> Option<(&'static str, &'static [u8])> {\n    None\n}\n",
        );
    } else {
        code.push_str(
            "pub fn lookup_embedded_asset(path: &str) -> Option<(&'static str, &'static [u8])> {\n",
        );
        code.push_str("    match path {\n");

        for (url_path, abs_path) in &files {
            println!("cargo:rerun-if-changed={}", abs_path.display());
            let mime = guess_mime(url_path);
            let abs_str = abs_path.to_str().expect("UTF-8 asset path");
            code.push_str(&format!(
                "        {url_path:?} => Some(({mime:?}, include_bytes!({abs_str:?}))),\n"
            ));
        }

        code.push_str("        _ => None,\n");
        code.push_str("    }\n");
        code.push_str("}\n");
    }

    fs::write(&dest_path, code).expect("failed to write gitscope_assets.rs");
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                let rel_posix = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                let url_path = format!("/{rel_posix}");
                let abs = fs::canonicalize(&path).unwrap_or(path);
                out.push((url_path, abs));
            }
        }
    }
}

fn guess_mime(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if lower.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if lower.ends_with(".json") || lower.ends_with(".webmanifest") {
        "application/json; charset=utf-8"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".ico") {
        "image/x-icon"
    } else if lower.ends_with(".woff2") {
        "font/woff2"
    } else if lower.ends_with(".woff") {
        "font/woff"
    } else if lower.ends_with(".ttf") {
        "font/ttf"
    } else if lower.ends_with(".wasm") {
        "application/wasm"
    } else if lower.ends_with(".map") {
        "application/json; charset=utf-8"
    } else if lower.ends_with(".txt") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}
