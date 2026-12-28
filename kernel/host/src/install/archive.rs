//! The program of a release archive whose only entry it is (an ACP agent's package):
//! taken by its exact name, as a regular file. Anything else refuses the archive: another
//! entry, a directory, a link, a path that climbs out or is absolute. Its sha256 was
//! checked before, so a refusal says the release changed shape, not that it was forged.
use flate2::read::GzDecoder;
use orcharness_kernel_engine_acp::setup::Archive;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::{Component, Path};

/// Larger than any program orcharness installs (OpenCode 2.2.6: 259 MB on Linux).
const MAX_PROGRAM: u64 = 1024 * 1024 * 1024;

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// `name` alone, or `./name`: never a folder, `..` nor a root.
fn is_entry(path: &Path, name: &str) -> bool {
    let mut parts = path
        .components()
        .filter(|part| !matches!(part, Component::CurDir));
    matches!(parts.next(), Some(Component::Normal(first)) if first == name)
        && parts.next().is_none()
}

fn unexpected(path: impl std::fmt::Debug) -> String {
    format!("unexpected entry in the archive: {path:?}")
}

/// Writes `reader` to a new file `to`, executable, within [`MAX_PROGRAM`].
fn write_program(reader: &mut impl Read, to: &Path) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o755);
    let mut file = options.open(to).map_err(text)?;
    let copied = io::copy(&mut reader.take(MAX_PROGRAM + 1), &mut file).map_err(text)?;
    if copied > MAX_PROGRAM {
        return Err("program too large in the archive".into());
    }
    file.sync_all().map_err(text)
}

/// Extracts the program `name`, the archive's only entry, to the new file `to`.
pub fn extract_program(kind: Archive, archive: &Path, name: &str, to: &Path) -> Result<(), String> {
    let file = File::open(archive).map_err(text)?;
    let result = match kind {
        Archive::TarGz => from_tar(file, name, to),
        Archive::Zip => from_zip(file, name, to),
    };
    if result.is_err() {
        let _ = std::fs::remove_file(to);
    }
    result
}

fn from_tar(file: File, name: &str, to: &Path) -> Result<(), String> {
    let mut archive = tar::Archive::new(GzDecoder::new(file));
    let mut found = false;
    for entry in archive.entries().map_err(text)? {
        let mut entry = entry.map_err(text)?;
        let path = entry.path().map_err(text)?.into_owned();
        let regular = entry.header().entry_type().is_file();
        if found || !regular || !is_entry(&path, name) {
            return Err(unexpected(path));
        }
        write_program(&mut entry, to)?;
        found = true;
    }
    found
        .then_some(())
        .ok_or_else(|| format!("{name} missing from the archive"))
}

fn from_zip(file: File, name: &str, to: &Path) -> Result<(), String> {
    let mut archive = zip::ZipArchive::new(file).map_err(text)?;
    if archive.len() != 1 {
        let names: Vec<String> = archive
            .file_names()
            .map(|name| name.map_or_else(|e| e.to_string(), |n| n.into_owned()))
            .collect();
        return Err(unexpected(names));
    }
    let mut entry = archive.by_index(0).map_err(text)?;
    let raw = entry.name().map_err(text)?.into_owned();
    // `enclosed_name` is `None` for an absolute path or one that climbs out.
    let safe = entry.enclosed_name();
    let path_ok = safe.is_some_and(|path| is_entry(&path, name)) && is_entry(Path::new(&raw), name);
    if !path_ok || !entry.is_file() || entry.is_symlink() {
        return Err(unexpected(raw));
    }
    write_program(&mut entry, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tar_gz(path: &Path, entries: &[(&str, tar::EntryType, &[u8])]) {
        let gz =
            flate2::write::GzEncoder::new(File::create(path).unwrap(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        for (name, kind, data) in entries {
            let mut header = tar::Header::new_gnu();
            // Written by hand: `set_path` refuses `..`, a hostile archive does not.
            let bytes = name.as_bytes();
            header.as_old_mut().name[..bytes.len()].copy_from_slice(bytes);
            header.set_entry_type(*kind);
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append(&header, *data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }

    fn zip_file(path: &Path, entries: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o755);
        for (name, data) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    #[cfg(unix)]
    fn assert_program_mode(path: &Path) {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        // Use the same directory without reading and resetting the process-wide umask.
        let control = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(path.with_file_name("control"))
            .unwrap();
        let expected = control.metadata().unwrap().permissions().mode() & 0o777;
        let actual = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(actual, expected);
        assert_eq!(actual & 0o700, 0o700);
    }

    #[test]
    fn the_only_entry_of_a_tar_is_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.tar.gz");
        tar_gz(&archive, &[("opencode", tar::EntryType::Regular, b"#!bin")]);
        let to = dir.path().join("opencode");
        extract_program(Archive::TarGz, &archive, "opencode", &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"#!bin");
        #[cfg(unix)]
        assert_program_mode(&to);
    }

    #[test]
    fn a_tar_that_climbs_out_holds_a_link_or_more_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let cases: [&[(&str, tar::EntryType, &[u8])]; 5] = [
            &[("../opencode", tar::EntryType::Regular, b"x")],
            &[("/opencode", tar::EntryType::Regular, b"x")],
            &[("opencode", tar::EntryType::Symlink, b"")],
            &[("bin/opencode", tar::EntryType::Regular, b"x")],
            &[
                ("opencode", tar::EntryType::Regular, b"x"),
                ("README", tar::EntryType::Regular, b"y"),
            ],
        ];
        for (index, entries) in cases.iter().enumerate() {
            let archive = dir.path().join(format!("{index}.tar.gz"));
            tar_gz(&archive, entries);
            let to = dir.path().join(format!("out-{index}"));
            let error = extract_program(Archive::TarGz, &archive, "opencode", &to).unwrap_err();
            assert!(error.contains("unexpected"), "{index}: {error}");
            assert!(!to.exists(), "{index}");
        }
        let empty = dir.path().join("empty.tar.gz");
        tar_gz(&empty, &[]);
        let error =
            extract_program(Archive::TarGz, &empty, "opencode", &dir.path().join("e")).unwrap_err();
        assert!(error.contains("missing"), "{error}");
    }

    #[test]
    fn the_only_entry_of_a_zip_is_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.zip");
        zip_file(&archive, &[("opencode", b"program")]);
        let to = dir.path().join("opencode");
        extract_program(Archive::Zip, &archive, "opencode", &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"program");
        #[cfg(unix)]
        assert_program_mode(&to);
    }

    #[test]
    fn a_zip_that_climbs_out_holds_a_link_or_more_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let cases: [&[(&str, &[u8])]; 4] = [
            &[("../opencode", b"x")],
            &[("/opencode", b"x")],
            &[("bin/opencode", b"x")],
            &[("opencode", b"x"), ("README", b"y")],
        ];
        for (index, entries) in cases.iter().enumerate() {
            let archive = dir.path().join(format!("{index}.zip"));
            zip_file(&archive, entries);
            let to = dir.path().join(format!("out-{index}"));
            let error = extract_program(Archive::Zip, &archive, "opencode", &to).unwrap_err();
            assert!(error.contains("unexpected"), "{index}: {error}");
            assert!(!to.exists(), "{index}");
        }
        let link = dir.path().join("link.zip");
        let mut zip = zip::ZipWriter::new(File::create(&link).unwrap());
        zip.add_symlink(
            "opencode",
            "/etc/passwd",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.finish().unwrap();
        let error =
            extract_program(Archive::Zip, &link, "opencode", &dir.path().join("l")).unwrap_err();
        assert!(error.contains("unexpected"), "{error}");
        // Not an archive at all.
        let junk = dir.path().join("junk.zip");
        std::fs::write(&junk, b"not an archive").unwrap();
        assert!(extract_program(Archive::Zip, &junk, "opencode", &dir.path().join("j")).is_err());
    }
}
