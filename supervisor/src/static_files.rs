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
    Ok(response)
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
}
