//! Installs the version termorcharness drives of an engine, for a machine that has none: the
//! official package of the release, checked by its sha256, in the data directory where
//! the engine sandbox can read it. Codex, and an ACP agent whose entry has a release
//! (OpenCode, [`agent`]); Claude Code has no such package to take: the account card
//! gives its official install command.
mod archive;

use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Bytes between two progress reports.
const PROGRESS_STEP: u64 = 2 * 1024 * 1024;

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// Copies `reader` to `writer` and returns the sha256 of what went through.
fn copy_hashed(
    reader: &mut impl Read,
    writer: &mut impl Write,
    cancelled: &AtomicBool,
    on_progress: impl Fn(u64),
) -> Result<String, String> {
    let (mut hasher, mut buffer) = (Sha256::new(), vec![0u8; 64 * 1024]);
    let (mut received, mut reported) = (0u64, 0u64);
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err("installation annulée".into());
        }
        let read = reader.read(&mut buffer).map_err(text)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        writer.write_all(&buffer[..read]).map_err(text)?;
        received += read as u64;
        if received - reported >= PROGRESS_STEP {
            reported = received;
            on_progress(received);
        }
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// What is downloaded: from where, its sha256, and whose it is (for the errors).
struct Package<'a> {
    name: &'a str,
    url: &'a str,
    sha256: &'a str,
}

fn download(
    package: &Package<'_>,
    archive: &Path,
    cancelled: &AtomicBool,
    on_progress: impl Fn(u64, Option<u64>),
) -> Result<(), String> {
    let mut response = reqwest::blocking::Client::builder()
        .user_agent("termorcharness-desktop")
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(30 * 60))
        .build()
        .and_then(|client| client.get(package.url).send()?.error_for_status())
        .map_err(text)?;
    let total = response.content_length();
    let mut file = File::create(archive).map_err(text)?;
    let digest = copy_hashed(&mut response, &mut file, cancelled, |received| {
        on_progress(received, total)
    })?;
    if digest != package.sha256 {
        return Err(format!(
            "archive de {} corrompue : somme de contrôle différente",
            package.name
        ));
    }
    Ok(())
}

fn unpack(archive: &Path, into: &Path) -> Result<(), String> {
    let file = File::open(archive).map_err(text)?;
    tar::Archive::new(GzDecoder::new(file))
        .unpack(into)
        .map_err(text)
}

/// Nothing appears at the final path until the package is complete.
pub fn codex(
    data_dir: &Path,
    cancelled: &AtomicBool,
    on_progress: impl Fn(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let release =
        termorcharness_engine_codex::release().ok_or("pas de Codex officiel pour cette machine")?;
    let target = release.dir(data_dir);
    if target.join("codex-package.json").exists() {
        return Ok(target);
    }
    let parent = target.parent().ok_or("dossier d'installation invalide")?;
    let staging = parent.join(format!("{}.part", release.name));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(text)?;
    let (archive, package) = (staging.join("codex.tar.gz"), staging.join("package"));
    let source = Package {
        name: "Codex",
        url: &release.url,
        sha256: release.sha256,
    };
    let result = download(&source, &archive, cancelled, on_progress)
        .and_then(|()| unpack(&archive, &package))
        .and_then(|()| std::fs::rename(&package, &target).map_err(text));
    let _ = std::fs::remove_dir_all(&staging);
    result.map(|()| target)
}

/// The validated release of an ACP agent (`setup` of its entry), its program alone in
/// `runtime/<agent>/<version>-<target>/`, which `program` of its entry then prefers to
/// the PATH. Nothing appears there until the program is complete.
pub fn agent(
    agent: &termorcharness_engine_acp::AcpAgent,
    data_dir: &Path,
    cancelled: &AtomicBool,
    on_progress: impl Fn(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let release = agent
        .setup
        .and_then(|setup| (setup.release)())
        .ok_or_else(|| {
            format!(
                "pas de paquet officiel de {} pour cette machine",
                agent.name
            )
        })?;
    let (target, program) = (release.dir(data_dir), release.program(data_dir));
    if program.is_file() {
        return Ok(program);
    }
    let parent = target.parent().ok_or("dossier d'installation invalide")?;
    std::fs::create_dir_all(parent).map_err(text)?;
    let staging = parent.join(format!("{}.part", release.name));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(staging.join("package")).map_err(text)?;
    let archive = staging.join("archive");
    let package = staging.join("package");
    let source = Package {
        name: agent.name,
        url: &release.url,
        sha256: release.sha256,
    };
    let result = download(&source, &archive, cancelled, on_progress)
        .and_then(|()| {
            archive::extract_program(
                release.archive,
                &archive,
                release.binary,
                &package.join(release.binary),
            )
        })
        .and_then(|()| {
            // A folder left without its program (removed by hand) gives way.
            if target.exists() {
                std::fs::remove_dir_all(&target).map_err(text)?;
            }
            std::fs::rename(&package, &target).map_err(text)
        });
    let _ = std::fs::remove_dir_all(&staging);
    result.map(|()| program)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn the_copy_gives_the_sha256_of_the_bytes() {
        let mut out = Vec::new();
        let digest = copy_hashed(
            &mut Cursor::new(b"abc"),
            &mut out,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        assert_eq!(out, b"abc");
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_cancelled_copy_stops() {
        let result = copy_hashed(
            &mut Cursor::new(b"abc"),
            &mut Vec::new(),
            &AtomicBool::new(true),
            |_| {},
        );
        assert_eq!(result.unwrap_err(), "installation annulée");
    }

    #[test]
    fn a_package_is_unpacked_with_its_tree() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.tar.gz");
        let gz = flate2::write::GzEncoder::new(
            File::create(&archive).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(gz);
        let mut header = tar::Header::new_gnu();
        header.set_size(2);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, "bin/codex", &b"ok"[..])
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap();

        unpack(&archive, &dir.path().join("out")).unwrap();

        let unpacked = std::fs::read(dir.path().join("out/bin/codex")).unwrap();
        assert_eq!(unpacked, b"ok");
    }

    /// Downloads OpenCode's real package (about 90 MB) into `TERMORCHARNESS_INSTALL_TEST_DIR`,
    /// then runs it with the agent's environment: `--version` is the validated one.
    #[test]
    #[ignore = "télécharge le paquet officiel d'OpenCode"]
    fn the_official_package_of_opencode_installs_and_runs() {
        let dir = PathBuf::from(std::env::var_os("TERMORCHARNESS_INSTALL_TEST_DIR").unwrap());
        let agent = &termorcharness_engine_acp::opencode::OPENCODE;
        let program = super::agent(agent, &dir, &AtomicBool::new(false), |_, _| {}).unwrap();
        assert!(program.starts_with(dir.join("runtime/opencode")));
        let mut config = termorcharness_engine_acp::AcpConfig::new(agent, &dir);
        config.program = vec![program.into()];
        let version = config.installed_version().unwrap();
        assert_eq!(
            version.as_deref(),
            Some(termorcharness_engine_acp::opencode::OPENCODE_VERSION)
        );
        // Already there: nothing downloaded again.
        let again = super::agent(agent, &dir, &AtomicBool::new(true), |_, _| {}).unwrap();
        assert!(again.is_file());
    }

    /// Downloads the real package (about 150 MB) into `TERMORCHARNESS_INSTALL_TEST_DIR`.
    #[test]
    #[ignore = "télécharge le paquet officiel de Codex"]
    fn the_official_package_installs_and_runs() {
        let dir = PathBuf::from(std::env::var_os("TERMORCHARNESS_INSTALL_TEST_DIR").unwrap());
        let target = codex(&dir, &AtomicBool::new(false), |_, _| {}).unwrap();
        let binary = target
            .join("bin/codex")
            .with_extension(std::env::consts::EXE_EXTENSION);
        let mut config = termorcharness_engine_codex::CodexConfig::isolated(&dir);
        config.program = vec![binary.into()];
        let version = config.installed_version().unwrap();
        assert_eq!(
            version.as_deref(),
            Some(termorcharness_engine_codex::CODEX_VERSION)
        );
    }
}
