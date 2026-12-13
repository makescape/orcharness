//! Linux execution of checks already approved by a trusted mission embedder.

mod containment;
mod snapshot;
#[cfg(test)]
mod tests;

use orcharness_kernel_core::harness::{MissionCheck, MissionCheckDefinition, MissionCheckRequest};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

const MAX_RECEIPT_BYTES: u64 = 128 * 1024;
const STARTED: u8 = b'.';

/// Run a host-approved request against its exact checkpoint and reuse completed
/// receipts by operation ID. The caller must enforce policy approval and supply
/// the trusted, local Git directory containing the checkpoint's objects.
///
/// The scratch root must be a dedicated, persistent 0700 directory owned by
/// the host account. Retain it across retries. A dispatch without a completed
/// receipt is held for the operator. The cgroup parent must be an operator
/// delegated cgroup v2 with the memory and pids controllers enabled for
/// children. The sandbox exposes system tools, the read-only snapshot, and
/// writable, memory-backed scratch. The check's limits include its launcher.
pub fn run_checks(
    request: &MissionCheckRequest,
    git_dir: &Path,
    scratch_root: &Path,
    delegated_cgroup: &Path,
) -> Result<Vec<MissionCheck>, String> {
    run(request, git_dir, scratch_root, delegated_cgroup)
        .map_err(|error| format!("isolated mission checks: {error}"))
}

fn run(
    request: &MissionCheckRequest,
    git_dir: &Path,
    scratch_root: &Path,
    delegated_cgroup: &Path,
) -> io::Result<Vec<MissionCheck>> {
    validate(request)?;
    if request.definitions.is_empty() {
        return Ok(Vec::new());
    }

    let git_dir = fs::canonicalize(git_dir)?;
    let objects = git_dir.join("objects");
    let objects_metadata = fs::symlink_metadata(&objects)?;
    if !objects_metadata.is_dir() {
        return Err(io::Error::other("expected a local Git object directory"));
    }
    let scratch_metadata = fs::symlink_metadata(scratch_root)?;
    // SAFETY: geteuid has no arguments.
    let uid = unsafe { libc::geteuid() };
    if !scratch_metadata.is_dir()
        || scratch_metadata.uid() != uid
        || scratch_metadata.mode() & 0o777 != 0o700
    {
        return Err(io::Error::other(
            "expected a private mission check scratch root",
        ));
    }
    let scratch_root = fs::canonicalize(scratch_root)?;
    let receipt_path = scratch_root.join(format!("{}.json", request.binding.operation_id));
    let encoded = serde_json::to_vec(&(
        git_dir.as_os_str().as_bytes(),
        objects_metadata.dev(),
        objects_metadata.ino(),
        &request.binding,
        &request.definitions,
    ))?;
    let digest = format!("{:x}", Sha256::digest(encoded));
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&receipt_path)
    {
        Ok(intent) => {
            intent.sync_all()?;
            File::open(&scratch_root)?.sync_all()?;
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return read_receipt(&receipt_path, &digest);
        }
        Err(error) => return Err(error),
    }

    let bwrap = containment::trusted_bwrap()?;
    let mut checks = Vec::with_capacity(request.definitions.len());
    for (id, definition) in &request.definitions {
        let started = Instant::now();
        let scratch = tempfile::Builder::new()
            .prefix("check-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&scratch_root)?;
        let result = (|| {
            let tree = snapshot::materialize(
                bwrap,
                &objects,
                &request.binding.checkpoint,
                scratch.path(),
                delegated_cgroup,
                definition,
                started,
            )?;
            let (passed, stop_receipt) =
                check(bwrap, &tree, delegated_cgroup, definition, started)?;
            Ok::<_, io::Error>(MissionCheck {
                id: id.clone(),
                binding: request.binding.clone(),
                passed,
                stop_receipt,
            })
        })();
        scratch.close()?;
        checks.push(result?);
    }

    let mut file = tempfile::NamedTempFile::new_in(&scratch_root)?;
    let receipt = Receipt { digest, checks };
    serde_json::to_writer(&mut file, &receipt)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(&receipt_path)?;
    File::open(&scratch_root)?.sync_all()?;
    Ok(receipt.checks)
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    digest: String,
    checks: Vec<MissionCheck>,
}

fn read_receipt(path: &Path, digest: &str) -> io::Result<Vec<MissionCheck>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("invalid mission check receipt"));
    }
    let receipt: Receipt = serde_json::from_reader(file.take(MAX_RECEIPT_BYTES))
        .map_err(|_| io::Error::other("mission check operation has no completed receipt"))?;
    if receipt.digest != digest {
        return Err(io::Error::other("mission check operation inputs changed"));
    }
    Ok(receipt.checks)
}

fn validate(request: &MissionCheckRequest) -> io::Result<()> {
    let hex = |value: &str| value.bytes().all(|byte| byte.is_ascii_hexdigit());
    let binding = &request.binding;
    if !matches!(binding.checkpoint.len(), 40 | 64)
        || !hex(&binding.checkpoint)
        || binding.operation_id.len() != 64
        || !hex(&binding.operation_id)
        || binding.revision.is_empty()
        || binding.revision.len() > 256
        || binding.policy_digest.len() != 64
        || !hex(&binding.policy_digest)
        || request.definitions.len() > 64
        || request.definitions.iter().any(|(id, definition)| {
            id.is_empty()
                || id.len() > 64
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
                || definition
                    .argv
                    .first()
                    .is_none_or(|program| program.trim().is_empty() || program.starts_with('-'))
                || definition.argv.len() > 32
                || definition
                    .argv
                    .iter()
                    .any(|arg| arg.len() > 1024 || arg.contains('\0'))
                || !(1..=2700).contains(&definition.timeout_seconds)
                || !(1..=i64::MAX as u64).contains(&definition.memory_bytes)
                || definition.max_processes == 0
                || !(1..=65_536).contains(&definition.output_bytes)
        })
    {
        return Err(io::Error::other("invalid approved mission check request"));
    }
    Ok(())
}

fn check(
    bwrap: &Path,
    tree: &Path,
    delegated_cgroup: &Path,
    definition: &MissionCheckDefinition,
    started: Instant,
) -> io::Result<(bool, String)> {
    let deadline = started + Duration::from_secs(definition.timeout_seconds);
    let (mut command, filter) = containment::offline_command(bwrap, definition, deadline)?;
    let (reader, writer) = io::pipe()?;
    // Marker from the fixed bootstrap shell after bubblewrap has installed the
    // sandbox. The approved argv is passed positionally and executed literally.
    command
        .arg("--ro-bind")
        .arg(tree)
        .arg("/checkpoint")
        .args([
            "--chdir",
            "/checkpoint",
            "--remount-ro",
            "/",
            "--",
            "/bin/sh",
            "-ec",
            "command -v \"$1\" >/dev/null; printf .; exec \"$@\"",
            "mission-check",
        ])
        .args(&definition.argv)
        .stdout(writer.try_clone()?)
        .stderr(writer);
    let mut output = containment::Output::new(reader, definition.output_bytes)?;
    let (status, receipt) = containment::run_scoped(
        command,
        &filter,
        delegated_cgroup,
        definition,
        deadline,
        None,
        Some(&mut output),
    )?;
    if output.first() != Some(STARTED) {
        return Err(io::Error::other(
            "mission check launcher did not establish the sandbox",
        ));
    }
    Ok((status.success(), receipt))
}
