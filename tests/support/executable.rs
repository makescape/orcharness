use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

/// Write a Unix executable fixture without opening it for writing in the test process.
///
/// On Linux, another test's fork can retain an open writer until its own exec, causing
/// ETXTBSY even if the original descriptor was closed and the file was renamed. The
/// shell opens the file in the writer process, and we wait for that process to exit.
#[track_caller]
pub(crate) fn write(path: &Path, contents: impl AsRef<[u8]>, mode: u32) {
    let mut writer = Command::new("/bin/sh")
        .args(["-c", r#"exec /bin/cat > "$1""#, "write-executable"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("start executable fixture writer");
    let written = writer.stdin.take().unwrap().write_all(contents.as_ref());
    let status = writer.wait().expect("wait for executable fixture writer");
    assert!(status.success(), "write {}: {status}", path.display());
    written.unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .unwrap_or_else(|error| panic!("set permissions on {}: {error}", path.display()));
}
