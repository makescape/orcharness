//! Changed files according to git: tracked changes since the base commit
//! (deletions included) and untracked files no ignore rule excludes.
use escape_git::GitError;
use std::collections::BTreeSet;
use std::path::Path;

pub fn changes(root: &Path, base: &str) -> Result<BTreeSet<String>, GitError> {
    Ok(escape_git::files::changed_since(root, base)?
        .paths
        .into_iter()
        .collect())
}
