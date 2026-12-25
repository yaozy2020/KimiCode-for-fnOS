// 来源：QwenPaw for fnOS supervisor/src/web_static.rs；本次改为 Axum 响应并扩展 Kimi Web 资源类型。

use std::{
    ffi::CString,
    fs,
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::OpenOptionsExt,
    },
    path::{Path, PathBuf},
};

use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::Response,
};

use crate::api::ApiError;

const MAX_STATIC_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug)]
enum ResourceError {
    NotFound,
    Internal,
}

pub fn serve(root: &Path, relative: &str, head: bool) -> Result<Response, ApiError> {
    let relative = if relative.is_empty() {
        "index.html"
    } else {
        relative
    };
    let body = read(root, relative, MAX_STATIC_BYTES)?;
    response(relative, body, head)
}

pub(crate) fn serve_absolute(path: &Path, head: bool) -> Result<Response, ApiError> {
    let relative = path
        .strip_prefix("/")
        .ok()
        .and_then(|value| value.to_str())
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "静态资源路径无效"))?;
    validate_relative(relative)?;
    let root = open_root(Path::new("/")).map_err(resource_response)?;
    let file = open_resource(&root, relative).map_err(resource_response)?;
    let metadata = file
        .metadata()
        .map_err(resource_error)
        .map_err(resource_response)?;
    if !metadata.is_file() {
        return Err(not_found());
    }
    if metadata.len() > MAX_STATIC_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "文件超过大小上限",
        ));
    }
    let mut body = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_STATIC_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(resource_error)
        .map_err(resource_response)?;
    if body.len() as u64 > MAX_STATIC_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "文件超过大小上限",
        ));
    }
    response(relative, body, head)
}

pub(crate) fn read(root: &Path, relative: &str, limit: u64) -> Result<Vec<u8>, ApiError> {
    let limit = limit.min(MAX_STATIC_BYTES);
    validate_relative(relative)?;
    let root = open_root(root).map_err(resource_response)?;
    let file = open_resource(&root, relative).map_err(resource_response)?;
    let metadata = file
        .metadata()
        .map_err(resource_error)
        .map_err(resource_response)?;
    if !metadata.is_file() {
        return Err(not_found());
    }
    if metadata.len() > limit {
        return Err(resource_response(ResourceError::Internal));
    }
    let mut body = Vec::with_capacity(metadata.len() as usize);
    file.take(limit + 1)
        .read_to_end(&mut body)
        .map_err(resource_error)
        .map_err(resource_response)?;
    if body.len() as u64 > limit {
        return Err(resource_response(ResourceError::Internal));
    }
    Ok(body)
}

pub(crate) fn response(relative: &str, body: Vec<u8>, head: bool) -> Result<Response, ApiError> {
    let length = body.len();
    let mut response = Response::new(if head {
        Body::empty()
    } else {
        Body::from(body)
    });
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(mime_type(relative)),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&length.to_string())
            .map_err(|_| resource_response(ResourceError::Internal))?,
    );
    if matches!(
        relative.rsplit_once('.').map(|(_, extension)| extension),
        Some("html" | "htm")
    ) {
        protect_page(&mut response);
        response.headers_mut().insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        );
    }
    if revalidate_asset(relative) {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    Ok(response)
}

fn revalidate_asset(relative: &str) -> bool {
    !relative.starts_with("assets/")
        && matches!(
            relative.rsplit_once('.').map(|(_, extension)| extension),
            Some("html" | "htm" | "js")
        )
}

pub(crate) fn protect_page(response: &mut Response) {
    response.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(
                "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self' data:; connect-src 'self'; worker-src 'self' blob:; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'self'",
            ),
        );
}

fn validate_relative(relative: &str) -> Result<(), ApiError> {
    let path = PathBuf::from(relative);
    if relative.is_empty()
        || relative.len() > 4096
        || relative.contains(['\\', '%', '\0'])
        || relative.starts_with('/')
        || relative.bytes().any(|byte| byte.is_ascii_control())
        || path.components().any(|part| {
            !matches!(part, std::path::Component::Normal(name) if !name.as_encoded_bytes().starts_with(b"."))
        })
    {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "静态资源路径无效"));
    }
    Ok(())
}

fn open_root(root: &Path) -> Result<fs::File, ResourceError> {
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(root)
        .map_err(resource_error)
}

fn open_resource(root: &fs::File, relative: &str) -> Result<fs::File, ResourceError> {
    let mut directory = root.try_clone().map_err(resource_error)?;
    let mut components = relative.split('/').peekable();
    while let Some(component) = components.next() {
        if component.is_empty() || component == "." || component == ".." {
            return Err(ResourceError::NotFound);
        }
        let name = CString::new(component).map_err(|_| ResourceError::NotFound)?;
        let is_directory = components.peek().is_some();
        let flags = libc::O_RDONLY
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | if is_directory { libc::O_DIRECTORY } else { 0 };
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(resource_error(io::Error::last_os_error()));
        }
        let file = unsafe { fs::File::from_raw_fd(fd) };
        if is_directory {
            directory = file;
        } else {
            return Ok(file);
        }
    }
    Err(ResourceError::NotFound)
}

fn resource_error(error: io::Error) -> ResourceError {
    match error.raw_os_error() {
        Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP | libc::EACCES) => ResourceError::NotFound,
        _ => ResourceError::Internal,
    }
}

fn resource_response(error: ResourceError) -> ApiError {
    match error {
        ResourceError::NotFound => not_found(),
        ResourceError::Internal => {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "无法读取静态资源")
        }
    }
}

fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "静态资源不存在")
}

fn mime_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "application/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        Some("txt") => "text/plain; charset=utf-8",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("ttf") => "font/ttf",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serve_absolute_rejects_symlinks_hidden_dot_segments_and_parent_traversal() {
        let root = tempfile::Builder::new()
            .prefix("serve-abs-")
            .tempdir()
            .unwrap();
        let sub = root.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let file = sub.join("photo.jpg");
        std::fs::write(&file, b"jpeg-bytes").unwrap();
        std::fs::write(sub.join(".secret"), b"secret").unwrap();
        let link = sub.join("link.jpg");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let parent_link = root.path().join("dirlink");
        std::os::unix::fs::symlink(&sub, &parent_link).unwrap();

        let ok = serve_absolute(&file, false).unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(ok.headers()[header::CONTENT_TYPE], "image/jpeg");
        assert_eq!(
            axum::body::to_bytes(ok.into_body(), 1024)
                .await
                .unwrap()
                .as_ref(),
            b"jpeg-bytes"
        );

        assert!(serve_absolute(&sub.join(".secret"), false).is_err());
        assert!(serve_absolute(&link, false).is_err());
        assert!(serve_absolute(&parent_link.join("photo.jpg"), false).is_err());
        assert!(serve_absolute(&sub, false).is_err());
        assert!(serve_absolute(&root.path().join("sub/../sub/photo.jpg"), false).is_err());
    }

    #[test]
    fn html_has_csp_but_other_assets_do_not() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("index.html"), b"<html></html>").unwrap();
        std::fs::write(root.path().join("app.js"), b"void 0").unwrap();

        let html = serve(root.path(), "index.html", false)
            .map_err(|_| "html serve failed")
            .unwrap();
        let csp = html.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(csp.contains("object-src 'none'"));
        assert!(csp.contains("script-src 'self' 'wasm-unsafe-eval';"));
        assert!(!csp.contains("script-src 'self' 'unsafe-inline'"));
        assert_eq!(
            html.headers()[header::REFERRER_POLICY],
            HeaderValue::from_static("same-origin")
        );
        let asset = serve(root.path(), "app.js", false)
            .map_err(|_| "asset serve failed")
            .unwrap();
        assert!(
            !asset
                .headers()
                .contains_key(header::CONTENT_SECURITY_POLICY)
        );
    }

    #[tokio::test]
    async fn fixed_pages_and_scripts_revalidate_while_hashed_assets_keep_cache_policy() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("plugins/fnos")).unwrap();
        std::fs::create_dir_all(root.path().join("assets")).unwrap();
        for relative in [
            "index.html",
            "plugins/fnos/callback.html",
            "plugins/fnos/client.js",
            "plugins/fnos/projects.js",
            "plugins/fnos/callback.js",
            "boot.js",
        ] {
            let path = root.path().join(relative);
            std::fs::write(&path, b"v1").unwrap();
            let response = serve(root.path(), relative, false).unwrap();
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL),
                Some(&HeaderValue::from_static("no-cache")),
                "{relative} must revalidate instead of heuristically caching"
            );
            std::fs::write(&path, b"v2-longer").unwrap();
            let refreshed = serve(root.path(), relative, false).unwrap();
            assert_eq!(
                axum::body::to_bytes(refreshed.into_body(), 64)
                    .await
                    .unwrap()
                    .as_ref(),
                b"v2-longer",
                "{relative} must serve upgraded bytes"
            );

            let head = serve(root.path(), relative, true).unwrap();
            assert_eq!(
                head.headers().get(header::CACHE_CONTROL),
                Some(&HeaderValue::from_static("no-cache"))
            );
            assert_eq!(head.headers()[header::CONTENT_LENGTH], "9");
            assert!(
                axum::body::to_bytes(head.into_body(), 64)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }

        let bridge = response("_fnos.js", b"bridge".to_vec(), false).unwrap();
        assert_eq!(
            bridge.headers().get(header::CACHE_CONTROL),
            Some(&HeaderValue::from_static("no-cache"))
        );

        for relative in ["assets/index-AbCdEf12.js", "assets/index-AbCdEf12.css"] {
            let path = root.path().join(relative);
            std::fs::write(&path, b"hashed").unwrap();
            let asset = serve(root.path(), relative, false).unwrap();
            assert!(
                !asset.headers().contains_key(header::CACHE_CONTROL),
                "hashed asset {relative} must keep its existing cache policy"
            );
        }
    }
}
