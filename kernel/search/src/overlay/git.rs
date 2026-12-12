//! Changed files according to git: tracked changes since the base commit
//! (deletions included) and untracked files no ignore rule excludes.
use orcharness_kernel_git::GitError;
use std::collections::BTreeSet;
use std::path::Path;

/// Collects tracked changes and non-ignored untracked paths relative to the base commit.
pub fn changes(root: &Path, base: &str) -> Result<BTreeSet<String>, GitError> {
    Ok(orcharness_kernel_git::files::changed_since(root, base)?
        .paths
        .into_iter()
        .collect())
}
