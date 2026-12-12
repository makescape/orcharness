//! Materialize the exact Git tree without running checkout filters or hooks.

use super::containment;
use orcharness_kernel_core::harness::MissionCheckDefinition;
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;

pub(super) fn materialize(
    bwrap: &Path,
    objects: &Path,
    checkpoint: &str,
    scratch: &Path,
    delegated_cgroup: &Path,
    definition: &MissionCheckDefinition,
    started: Instant,
) -> io::Result<PathBuf> {
    let deadline = started + Duration::from_secs(definition.timeout_seconds);
    let metadata = scratch.join("archive-git");
    for subdir in ["objects", "refs", "info"] {
        fs::create_dir_all(metadata.join(subdir))?;
    }
    let config = match checkpoint.len() {
        40 => "[core]\n\trepositoryFormatVersion = 0\n\tbare = true\n",
        _ => "[core]\n\trepositoryFormatVersion = 1\n\tbare = true\n[extensions]\n\tobjectFormat = sha256\n",
    };
    fs::write(metadata.join("config"), config)?;
    fs::write(metadata.join("HEAD"), "ref: refs/heads/empty\n")?;
    // Repository attributes may request omissions or substitutions from an
    // archive. The synthetic repository's highest-priority rules disable both.
    fs::write(
        metadata.join("info/attributes"),
        "* -export-ignore -export-subst -text -eol -crlf -filter -ident -working-tree-encoding\n",
    )?;

    let mut archive = tempfile::tempfile_in(scratch)?;
    let (mut git, filter) = containment::offline_command(bwrap, definition, deadline)?;
    git.arg("--ro-bind")
        .arg(&metadata)
        .arg("/metadata")
        .arg("--ro-bind")
        .arg(objects)
        .arg("/objects")
        .args([
            "--setenv",
            "GIT_OBJECT_DIRECTORY",
            "/objects",
            "--setenv",
            "GIT_CONFIG_NOSYSTEM",
            "1",
            "--setenv",
            "GIT_ATTR_NOSYSTEM",
            "1",
            "--setenv",
            "GIT_NO_LAZY_FETCH",
            "1",
            "--remount-ro",
            "/",
            "--",
            "/usr/bin/git",
            "--no-replace-objects",
            "--git-dir=/metadata",
            "archive",
            "--format=tar",
            checkpoint,
        ])
        .stdout(archive.try_clone()?);
    let (status, _) = containment::run_scoped(
        git,
        &filter,
        delegated_cgroup,
        definition,
        deadline,
        Some(ARCHIVE_BYTES),
        None,
    )?;
    if !status.success() {
        return Err(io::Error::other(
            "cannot archive the exact mission checkpoint",
        ));
    }
    verify_commit(&mut archive, checkpoint)?;

    let tree = scratch.join("checkpoint");
    fs::create_dir(&tree)?;

    // Unpack in a second sandbox. The only writable mount on the host is the
    // disposable destination. This phase shares the check's wall deadline.
    let (mut tar, filter) = containment::offline_command(bwrap, definition, deadline)?;
    tar.arg("--bind")
        .arg(&tree)
        .arg("/checkpoint")
        .args([
            "--remount-ro",
            "/",
            "--",
            "/usr/bin/tar",
            "--extract",
            "--no-same-owner",
            "--no-same-permissions",
            "--file=-",
            "--directory=/checkpoint",
        ])
        .stdin(archive);
    let (status, _) = containment::run_scoped(
        tar,
        &filter,
        delegated_cgroup,
        definition,
        deadline,
        Some(ARCHIVE_BYTES),
        None,
    )?;
    if !status.success() {
        return Err(io::Error::other(
            "cannot materialize the mission checkpoint",
        ));
    }
    Ok(tree)
}

fn verify_commit(archive: &mut File, checkpoint: &str) -> io::Result<()> {
    archive.rewind()?;
    let mut first_record = [0_u8; 1024];
    archive.read_exact(&mut first_record)?;
    let expected = format!("{} comment={checkpoint}\n", checkpoint.len() + 12);
    // git archive emits a global PAX comment with the exact commit ID.
    // A tree object has no such header.
    if first_record[156] != b'g' || !first_record[512..].starts_with(expected.as_bytes()) {
        return Err(io::Error::other(
            "archive does not identify the approved commit",
        ));
    }
    archive.rewind()
}
