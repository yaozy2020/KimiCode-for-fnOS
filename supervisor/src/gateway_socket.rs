// 来源：QwenPaw for fnOS supervisor/src/control.rs 与 gateway.rs；本次仅保留通用 Socket 绑定和身份清理。

use std::{
    ffi::CString,
    fs, io,
    os::{
        fd::FromRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
};

struct UmaskGuard(libc::mode_t);

impl UmaskGuard {
    fn restrictive() -> Self {
        Self(unsafe { libc::umask(0o077) })
    }
}

impl Drop for UmaskGuard {
    fn drop(&mut self) {
        unsafe { libc::umask(self.0) };
    }
}

pub struct SocketCleanup {
    path: PathBuf,
    dev: u64,
    ino: u64,
    _file: fs::File,
}

impl Drop for SocketCleanup {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|metadata| {
            metadata.file_type().is_socket()
                && metadata.uid() == unsafe { libc::geteuid() }
                && (metadata.dev(), metadata.ino()) == (self.dev, self.ino)
        }) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn bind(path: &Path) -> io::Result<(tokio::net::UnixListener, SocketCleanup)> {
    if !path.is_absolute()
        || path.as_os_str().as_bytes().contains(&0)
        || path.as_os_str().as_bytes().len() >= 108
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid gateway socket path",
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    remove_stale(path)?;
    let listener = {
        let _umask = UmaskGuard::restrictive();
        std::os::unix::net::UnixListener::bind(path)?
    };
    let identity = match identity(path) {
        Ok(identity) => identity,
        Err(error) => {
            drop(listener);
            return Err(error);
        }
    };
    if let Err(error) = fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .and_then(|()| verify(path, None))
    {
        drop(listener);
        remove_if_owned(path, Some(&identity))?;
        return Err(error);
    }
    listener.set_nonblocking(true)?;
    Ok((tokio::net::UnixListener::from_std(listener)?, identity))
}

fn verify(path: &Path, expected: Option<(u64, u64)>) -> io::Result<(u64, u64)> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_socket()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.permissions().mode() & 0o7777 != 0o600
        || expected.is_some_and(|identity| identity != (metadata.dev(), metadata.ino()))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe gateway socket",
        ));
    }
    Ok((metadata.dev(), metadata.ino()))
}

fn remove_stale(path: &Path) -> io::Result<()> {
    let identity = match fs::symlink_metadata(path) {
        Ok(_) => verify(path, None)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    match UnixStream::connect(path) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "gateway socket is active",
            ));
        }
        Err(error) if error.raw_os_error() == Some(libc::ECONNREFUSED) => {}
        Err(error) => return Err(error),
    }
    verify(path, Some(identity))?;
    fs::remove_file(path)
}

fn identity(path: &Path) -> io::Result<SocketCleanup> {
    let path_c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "socket path contains NUL"))?;
    let fd = unsafe {
        libc::open(
            path_c.as_ptr(),
            libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { fs::File::from_raw_fd(fd) };
    let metadata = file.metadata()?;
    if !metadata.file_type().is_socket() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "gateway socket identity mismatch",
        ));
    }
    Ok(SocketCleanup {
        path: path.to_path_buf(),
        dev: metadata.dev(),
        ino: metadata.ino(),
        _file: file,
    })
}

fn remove_if_owned(path: &Path, expected: Option<&SocketCleanup>) -> io::Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        let owned = metadata.file_type().is_socket()
            && metadata.uid() == unsafe { libc::geteuid() }
            && expected.is_none_or(|cleanup| {
                (metadata.dev(), metadata.ino()) == (cleanup.dev, cleanup.ino)
            });
        if owned {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}
