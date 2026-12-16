//! Serve the UI from the same verified npm installation as the running server.
//! Only the entry module imports the path adapter. Leave all upstream files on disk intact.
use std::path::{Path, PathBuf};

use axum::response::Response;

use crate::{
    api::{ApiError, unavailable},
    static_files,
};

const LAYOUTS: [&str; 2] = ["package/web-dist", "package/dist-web"];
const MAX_INDEX: u64 = 128 * 1024;
const MAX_ASSET: u64 = 16 * 1024 * 1024;
const BRIDGE: &str = include_str!("npm_web.js");
const IMPORT: &[u8] = b"import { window, location, history, Worker } from '../_fnos.js';\n";

pub fn is_package(root: &Path) -> bool {
    LAYOUTS.iter().any(|layout| root.ends_with(layout))
}

fn asset<'a>(html: &'a str, tag: &str, suffix: &str) -> Option<&'a str> {
    let mut entries = html.match_indices(tag);
    let (offset, _) = entries.next()?;
    let path = html[offset + tag.len()..].split_once('"')?.0;
    let file = path.strip_prefix("assets/index-")?.strip_suffix(suffix)?;
    (entries.next().is_none()
        && !file.is_empty()
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then_some(path)
}

fn entry(html: &str) -> Option<&str> {
    asset(html, r#"<script type="module" crossorigin src="/"#, ".js")
}

fn supported(dir: &Path, layout: &str) -> Option<()> {
    let read = |file: &str, limit| {
        static_files::read(dir, &format!("{layout}/{file}"), limit)
            .ok()
            .filter(|v| !v.is_empty())
    };
    let html = String::from_utf8(read("index.html", MAX_INDEX)?).ok()?;
    if !html.contains("<head>")
        || !html.contains(r#"<script src="/boot.js"></script>"#)
        || html.matches("<script").count() != 2
    {
        return None;
    }
    let css = asset(
        &html,
        r#"<link rel="stylesheet" crossorigin href="/"#,
        ".css",
    )?;
    read("boot.js", MAX_INDEX)?;
    read(css, MAX_ASSET)?;
    let module = String::from_utf8(read(entry(&html)?, MAX_ASSET)?).ok()?;
    // Decline unrecognized client contracts instead of guessing the server URL.
    [
        "kimi-desktop-server-origin",
        "we-add-directory",
        "showOpenDialog",
        "data-dir-key",
    ]
    .iter()
    .all(|key| module.contains(key))
    .then_some(())
}

pub fn resolve(dir: &Path, version: &str) -> Option<PathBuf> {
    let package = static_files::read(dir, "package/package.json", MAX_INDEX).ok()?;
    let metadata: serde_json::Value = serde_json::from_slice(&package).ok()?;
    if metadata["name"] != "@moonshot-ai/kimi-code" || metadata["version"] != version {
        return None;
    }
    LAYOUTS
        .into_iter()
        .find(|layout| supported(dir, layout).is_some())
        .map(|layout| dir.join(layout))
}

pub fn page(html: &str, base: &str) -> String {
    html.replace("src=\"/", &format!("src=\"{base}/"))
        .replace("href=\"/", &format!("href=\"{base}/"))
        .replacen(
            "<head>",
            "<head><meta name=\"fnos-web\" content=\"npm\">",
            1,
        )
}

pub fn serve(root: &Path, relative: &str, head: bool) -> Result<Response, ApiError> {
    if relative == "_fnos.js" {
        return static_files::response(relative, BRIDGE.as_bytes().to_vec(), head);
    }
    if !matches!(relative, "boot.js" | "favicon.ico") && !relative.starts_with("assets/") {
        return Err(ApiError::new(
            axum::http::StatusCode::NOT_FOUND,
            "工作台资源不存在",
        ));
    }
    if relative.starts_with("assets/index-") && relative.ends_with(".js") {
        let html = static_files::read(root, "index.html", MAX_INDEX)?;
        let html = std::str::from_utf8(&html).map_err(|_| unavailable("工作台入口无效"))?;
        if entry(html) == Some(relative) {
            let module = static_files::read(root, relative, MAX_ASSET)?;
            return static_files::response(relative, [IMPORT, &module].concat(), head);
        }
    }
    if relative.ends_with(".css") {
        let css = static_files::read(root, relative, MAX_ASSET)?;
        let css = std::str::from_utf8(&css).map_err(|_| unavailable("工作台样式无效"))?;
        // Fonts and icons live beside the stylesheet within the same instance.
        return static_files::response(relative, css.replace("/assets/", "./").into_bytes(), head);
    }
    static_files::serve(root, relative, head)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};
    const INDEX: &str = r#"<head><script src="/boot.js"></script><script type="module" crossorigin src="/assets/index-x_2.js"></script><link rel="stylesheet" crossorigin href="/assets/index-W.css"></head>"#;
    const JS: &str = "// kimi-desktop-server-origin we-add-directory showOpenDialog data-dir-key";

    fn fixture(dir: &Path, layout: &str) -> PathBuf {
        let web = dir.join(layout);
        fs::create_dir_all(web.join("assets")).unwrap();
        fs::write(
            dir.join("package/package.json"),
            r#"{"name":"@moonshot-ai/kimi-code","version":"2.10.1"}"#,
        )
        .unwrap();
        fs::write(web.join("index.html"), INDEX).unwrap();
        fs::write(web.join("boot.js"), "// boot").unwrap();
        fs::write(web.join("assets/index-x_2.js"), JS).unwrap();
        fs::write(
            web.join("assets/index-W.css"),
            "src:url(/assets/font.woff2)",
        )
        .unwrap();
        web
    }

    #[test]
    fn package_layouts_require_the_matching_version_and_a_complete_client() {
        for layout in LAYOUTS {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let root = fixture(dir, layout);
            assert_eq!(resolve(dir, "2.10.1").as_ref(), Some(&root));
            assert_eq!(resolve(dir, "2.10.0"), None);
            let js = root.join("assets/index-x_2.js");
            fs::write(&js, "// incompatible").unwrap();
            assert_eq!(resolve(dir, "2.10.1"), None);
            fs::remove_file(&js).unwrap();
            assert_eq!(resolve(dir, "2.10.1"), None);
            fs::write(dir.join("file"), JS).unwrap();
            symlink(dir.join("file"), &js).unwrap();
            assert_eq!(resolve(dir, "2.10.1"), None);
            assert!(serve(&root, "assets/index-x_2.js", false).is_err());
            assert!(serve(&root, "../package.json", false).is_err());
        }
    }

    #[tokio::test]
    async fn only_entry_imports_adapter_and_assets_stay_with_the_instance() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fixture(tmp.path(), LAYOUTS[0]);
        let html = page(INDEX, "/app/kimicode/web/instance/a");
        assert_eq!(html.matches("/app/kimicode/web/instance/a/").count(), 3);
        assert!(!html.contains("plugins/"));
        fs::write(root.join("assets/index-other.js"), JS).unwrap();
        for (file, expected) in [
            ("assets/index-x_2.js", [IMPORT, JS.as_bytes()].concat()),
            ("assets/index-other.js", JS.as_bytes().to_vec()),
            ("assets/index-W.css", b"src:url(./font.woff2)".to_vec()),
        ] {
            for head in [false, true] {
                let res = serve(&root, file, head)
                    .map_err(|_| "resource failed")
                    .unwrap();
                assert_eq!(res.headers()["content-length"], expected.len().to_string());
                let bytes = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
                assert_eq!(
                    bytes.as_ref(),
                    if head { &[][..] } else { expected.as_slice() }
                );
            }
        }
    }
}
