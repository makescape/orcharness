//! What the server listens on: a Unix socket (0600 in a 0700 directory, peers
//! with another uid dropped) or, on Windows, a named pipe whose DACL only lets
//! the current user and SYSTEM in, closed to remote clients.
use crate::ApiError;
use std::path::{Path, PathBuf};

#[cfg(unix)]
pub use unix::Listener;
#[cfg(windows)]
pub use windows::Listener;

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use tokio::net::{UnixListener, UnixStream};

    pub type Stream = UnixStream;

    /// `sun_path` holds 104 bytes on macOS, the terminating NUL included.
    const MAX_SOCKET_PATH: usize = 103;

    pub struct Listener {
        listener: UnixListener,
        uid: u32,
    }

    /// Default socket of a data directory.
    pub(crate) fn default_path(data_dir: &Path) -> PathBuf {
        data_dir.join(crate::SOCKET_FILE)
    }

    impl Listener {
        /// A stale socket left by a killed server is replaced; a live one, or
        /// anything that is not a socket, is left alone.
        pub fn bind(path: &Path) -> Result<Self, ApiError> {
            let length = path.as_os_str().len();
            if length > MAX_SOCKET_PATH {
                return Err(ApiError::PathTooLong(length));
            }
            if let Some(parent) = path.parent() {
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
            }
            match std::fs::symlink_metadata(path) {
                Ok(meta) if meta.file_type().is_socket() => {
                    if std::os::unix::net::UnixStream::connect(path).is_ok() {
                        return Err(ApiError::AlreadyRunning(path.to_path_buf()));
                    }
                    std::fs::remove_file(path)?;
                }
                Ok(_) => return Err(ApiError::NotASocket(path.to_path_buf())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            let listener = std::os::unix::net::UnixListener::bind(path)?;
            // The parent is 0700, so nobody else could connect before this chmod.
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            listener.set_nonblocking(true)?;
            Ok(Self {
                listener: UnixListener::from_std(listener)?,
                // SAFETY: plain query of the process' own uid.
                uid: unsafe { libc::geteuid() },
            })
        }

        /// The next client, or `None` for a peer that was dropped.
        pub async fn accept(&mut self) -> std::io::Result<Option<Stream>> {
            let (stream, _) = self.listener.accept().await?;
            let same_user = stream.peer_cred().is_ok_and(|cred| cred.uid() == self.uid);
            Ok(same_user.then_some(stream))
        }

        pub fn close(self, path: &Path) {
            if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    pub async fn connect(socket: &Path) -> std::io::Result<Stream> {
        UnixStream::connect(socket).await
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_ACCESS_DENIED, HLOCAL};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};

    /// Both ends of the pipe go through this type.
    pub enum Stream {
        Server(NamedPipeServer),
        Client(NamedPipeClient),
    }

    pub struct Listener {
        path: PathBuf,
        next: NamedPipeServer,
    }

    /// Pipes have no directory: the name is derived from the data directory.
    pub(crate) fn default_path(data_dir: &Path) -> PathBuf {
        let key = data_dir.to_string_lossy().to_lowercase();
        let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3)
        });
        PathBuf::from(format!(r"\\.\pipe\orcharness-kernel-api-{hash:016x}"))
    }

    fn create(path: &Path, first: bool) -> std::io::Result<NamedPipeServer> {
        let sid = orcharness_kernel_platform::user_sid()?;
        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        // SAFETY: `descriptor` is allocated by the first call, stays alive
        // during the second and is freed right after.
        unsafe {
            let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            ) == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            let mut attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let name: Vec<u16> = path.as_os_str().encode_wide().collect();
            let server = ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(
                    String::from_utf16_lossy(&name),
                    &mut attributes as *mut _ as *mut c_void,
                );
            LocalFree(descriptor as HLOCAL);
            server
        }
    }

    impl Listener {
        pub fn bind(path: &Path) -> Result<Self, ApiError> {
            let next = create(path, true).map_err(|error| {
                if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
                    ApiError::AlreadyRunning(path.to_path_buf())
                } else {
                    error.into()
                }
            })?;
            Ok(Self {
                path: path.to_path_buf(),
                next,
            })
        }

        /// The next client; the DACL already kept everybody else out.
        pub async fn accept(&mut self) -> std::io::Result<Option<Stream>> {
            self.next.connect().await?;
            let following = create(&self.path, false)?;
            let connected = std::mem::replace(&mut self.next, following);
            Ok(Some(Stream::Server(connected)))
        }

        /// The pipe goes away with its last handle.
        pub fn close(self, _path: &Path) {}
    }

    pub async fn connect(socket: &Path) -> std::io::Result<Stream> {
        ClientOptions::new().open(socket).map(Stream::Client)
    }

    macro_rules! both {
        ($self:ident, $stream:ident => $body:expr) => {
            match $self.get_mut() {
                Stream::Server($stream) => {
                    let $stream = std::pin::Pin::new($stream);
                    $body
                }
                Stream::Client($stream) => {
                    let $stream = std::pin::Pin::new($stream);
                    $body
                }
            }
        };
    }

    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

    impl AsyncRead for Stream {
        fn poll_read(
            self: Pin<&mut Self>,
            context: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let this = self;
            both!(this, stream => stream.poll_read(context, buffer))
        }
    }

    impl AsyncWrite for Stream {
        fn poll_write(
            self: Pin<&mut Self>,
            context: &mut Context<'_>,
            buffer: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            let this = self;
            both!(this, stream => stream.poll_write(context, buffer))
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            context: &mut Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            let this = self;
            both!(this, stream => stream.poll_flush(context))
        }

        fn poll_shutdown(
            self: Pin<&mut Self>,
            context: &mut Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            let this = self;
            both!(this, stream => stream.poll_shutdown(context))
        }
    }
}

#[cfg(unix)]
pub(crate) use unix::{connect, default_path};
#[cfg(windows)]
pub(crate) use windows::{connect, default_path};
