//! Opening beneath a directory without following a link: Windows' counterpart
//! of `openat` + `O_NOFOLLOW`. Each component is opened relative to the handle
//! of its parent with `OBJ_DONT_REPARSE`, so a symlink or a junction, even one
//! swapped in during the walk, fails the open instead of being followed.
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    NtCreateFile, FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
    FILE_OPEN_IF, FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, ERROR_NO_MORE_FILES, HANDLE, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE,
    UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileFullDirectoryInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FULL_DIR_INFO, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_TRAVERSE, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

/// False for a name Windows would reinterpret, or that tools could not open
/// afterwards: `a.txt:stream`, `CON`, `NUL.txt`, `name.` or `name `.
pub fn valid_name(name: &str) -> bool {
    const RESERVED: &[&str] = &["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    let numbered = upper.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && upper.as_bytes()[3].is_ascii_digit();
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
        && !RESERVED.contains(&upper.as_str())
        && !numbered
}

/// Handle of a directory; everything below it is reached without links.
pub struct Dir(OwnedHandle);

/// An entry of a directory, as its listing says it, without opening it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// Name relative to the directory that was listed.
    pub name: String,
    /// The listing marked the entry as a directory; consult `reparse` before opening.
    pub directory: bool,
    /// A symbolic link, a junction or any other reparse point.
    pub reparse: bool,
}

fn open_at(
    parent: HANDLE,
    name: &str,
    access: u32,
    disposition: u32,
    options: u32,
) -> io::Result<OwnedHandle> {
    if !valid_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("file name refused on Windows: {name:?}"),
        ));
    }
    let mut text: Vec<u16> = OsStr::new(name).encode_wide().collect();
    let bytes = (text.len() * 2) as u16;
    let unicode = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: text.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent,
        ObjectName: &unicode,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let mut handle: HANDLE = null_mut();
    // SAFETY: `text`, `unicode` and `attributes` outlive the call; the handle
    // it returns is owned right after.
    unsafe {
        let mut status_block: IO_STATUS_BLOCK = std::mem::zeroed();
        let status = NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &attributes,
            &mut status_block,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            disposition,
            options | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        );
        if status < 0 {
            return Err(io::Error::from_raw_os_error(
                RtlNtStatusToDosError(status) as i32
            ));
        }
        Ok(OwnedHandle::from_raw_handle(handle))
    }
}

const DIR_ACCESS: u32 = FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES;

impl Dir {
    /// The root itself may be reached through links: only what lies below it
    /// comes from the sandboxed side.
    pub fn open(path: &Path) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let file = std::fs::OpenOptions::new()
            .access_mode(DIR_ACCESS | SYNCHRONIZE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        Ok(Self(OwnedHandle::from(file)))
    }

    fn raw(&self) -> HANDLE {
        self.0.as_raw_handle() as HANDLE
    }

    /// Opens a named child directory, creating it when requested and absent; refuses reparse points.
    pub fn child(&self, name: &str, create: bool) -> io::Result<Self> {
        let disposition = if create { FILE_OPEN_IF } else { FILE_OPEN };
        open_at(
            self.raw(),
            name,
            DIR_ACCESS,
            disposition,
            FILE_DIRECTORY_FILE,
        )
        .map(Self)
    }

    /// Opens one existing file for reading beneath this handle, without following reparse points.
    pub fn open_read(&self, name: &str) -> io::Result<File> {
        open_at(
            self.raw(),
            name,
            FILE_GENERIC_READ,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
        )
        .map(File::from)
    }

    /// At most `limit` entries of this directory, and whether more follow,
    /// read from its handle: nothing in it is opened, a link included.
    pub fn entries(&self, limit: usize) -> io::Result<(Vec<Listed>, bool)> {
        // u64 keeps each record 8-byte aligned, as the system writes them.
        let mut buffer = vec![0u64; 8 * 1024];
        let mut found = Vec::new();
        loop {
            // SAFETY: the buffer outlives the call and its size is the one given.
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    self.raw(),
                    FileFullDirectoryInfo,
                    buffer.as_mut_ptr().cast(),
                    (buffer.len() * size_of::<u64>()) as u32,
                )
            };
            if ok == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    return Ok((found, false));
                }
                return Err(error);
            }
            let mut offset = 0usize;
            loop {
                // SAFETY: the system wrote a chain of records in the buffer;
                // each name follows its record for `FileNameLength` bytes.
                let (next, attributes, name) = unsafe {
                    let record = buffer
                        .as_ptr()
                        .cast::<u8>()
                        .add(offset)
                        .cast::<FILE_FULL_DIR_INFO>();
                    let name = std::slice::from_raw_parts(
                        std::ptr::addr_of!((*record).FileName).cast::<u16>(),
                        (*record).FileNameLength as usize / 2,
                    );
                    (
                        (*record).NextEntryOffset as usize,
                        (*record).FileAttributes,
                        String::from_utf16_lossy(name),
                    )
                };
                if name != "." && name != ".." {
                    if found.len() == limit {
                        return Ok((found, true));
                    }
                    found.push(Listed {
                        name,
                        directory: attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
                        reparse: attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0,
                    });
                }
                if next == 0 {
                    break;
                }
                offset += next;
            }
        }
    }

    /// Opens or creates `name` for writing, without truncating it.
    pub fn open_write(&self, name: &str) -> io::Result<File> {
        open_at(
            self.raw(),
            name,
            FILE_GENERIC_READ | FILE_GENERIC_WRITE,
            FILE_OPEN_IF,
            FILE_NON_DIRECTORY_FILE,
        )
        .map(File::from)
    }

    /// Creates a new file without replacing an existing name or its aliases.
    pub fn create_new(&self, name: &str) -> io::Result<File> {
        open_at(
            self.raw(),
            name,
            FILE_GENERIC_READ | FILE_GENERIC_WRITE,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE,
        )
        .map(File::from)
    }
}

/// Number of hard links of an open file, and whether it is a reparse point.
pub fn link_state(file: &File) -> io::Result<(u32, bool)> {
    // SAFETY: plain data filled by the call on a handle we hold.
    unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        let reparse = info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        Ok((info.nNumberOfLinks, reparse))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_windows_would_reinterpret_are_refused() {
        for name in [
            "CON", "nul.txt", "COM1", "lpt9.log", "a:b", "a.", "a ", "a?", "..", "",
        ] {
            assert!(!valid_name(name), "{name:?}");
        }
        for name in ["a.txt", ".git", "console", "COMA", "é"] {
            assert!(valid_name(name), "{name:?}");
        }
    }

    #[test]
    fn a_junction_is_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let inside = root.path().join("wt");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret"), b"no").unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(inside.join("link"))
            .arg(&outside)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let dir = Dir::open(&inside).unwrap();
        assert!(dir.child("link", false).is_err());
        assert!(dir.child("sub", true).is_ok());
        assert!(dir.open_read("link").is_err());
        dir.open_write("file").unwrap();
        let file = dir.open_read("file").unwrap();
        assert_eq!(link_state(&file).unwrap(), (1, false));
        let (mut listed, more) = Dir::open(&inside).unwrap().entries(10).unwrap();
        listed.sort_by(|a, b| a.name.cmp(&b.name));
        assert!(!more);
        let kinds: Vec<_> = listed
            .iter()
            .map(|e| (e.name.as_str(), e.directory, e.reparse))
            .collect();
        assert_eq!(
            kinds,
            [
                ("file", false, false),
                ("link", true, true),
                ("sub", true, false)
            ]
        );
        let (cut, more) = Dir::open(&inside).unwrap().entries(1).unwrap();
        assert!(more && cut.len() == 1);
    }

    #[test]
    fn a_hard_link_is_reported() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a"), b"x").unwrap();
        std::fs::hard_link(root.path().join("a"), root.path().join("b")).unwrap();
        let file = Dir::open(root.path()).unwrap().open_read("b").unwrap();
        assert_eq!(link_state(&file).unwrap().0, 2);
    }
}
