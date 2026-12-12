//! Which files a request covers: a path prefix, include and exclude globs.
use crate::request::{GrepRequest, RequestError};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

/// Compiled worktree-relative path and glob restrictions.
pub struct PathFilter {
    prefix: Option<String>,
    include_full: GlobSet,
    include_name: GlobSet,
    exclude_full: GlobSet,
    exclude_name: GlobSet,
    has_include: bool,
}

/// Globs with a `/` match the whole path, the others the file name only.
fn sets(globs: &[String]) -> Result<(GlobSet, GlobSet), RequestError> {
    let (mut full, mut name) = (GlobSetBuilder::new(), GlobSetBuilder::new());
    for glob in globs {
        let compiled = GlobBuilder::new(glob.trim_start_matches("./"))
            .literal_separator(true)
            .build()
            .map_err(|e| RequestError(format!("invalid glob {glob:?}: {e}")))?;
        if glob.contains('/') {
            full.add(compiled);
        } else {
            name.add(compiled);
        }
    }
    let build = |b: GlobSetBuilder| b.build().map_err(|e| RequestError(e.to_string()));
    Ok((build(full)?, build(name)?))
}

impl PathFilter {
    /// Compiles the request's include and exclude globs and optional path prefix.
    pub fn new(request: &GrepRequest) -> Result<Self, RequestError> {
        let (include_full, include_name) = sets(&request.include)?;
        let (exclude_full, exclude_name) = sets(&request.exclude)?;
        Ok(Self {
            prefix: request.path.clone(),
            include_full,
            include_name,
            exclude_full,
            exclude_name,
            has_include: !request.include.is_empty(),
        })
    }

    /// Whether the relative path is within scope and passes the glob rules.
    pub fn allows(&self, path: &str) -> bool {
        if let Some(prefix) = &self.prefix {
            let inside = path == prefix
                || path
                    .strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.starts_with('/'));
            if !inside {
                return false;
            }
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        if self.exclude_full.is_match(path) || self.exclude_name.is_match(name) {
            return false;
        }
        !self.has_include || self.include_full.is_match(path) || self.include_name.is_match(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_globs_and_exclusions() {
        let mut request = GrepRequest::new("x");
        request.path = Some("src".into());
        request.include = vec!["*.rs".into(), "docs/**/*.md".into()];
        request.exclude = vec!["generated.rs".into()];
        let f = PathFilter::new(&request).unwrap();
        assert!(f.allows("src/a/b.rs"));
        assert!(
            !f.allows("srcx/b.rs"),
            "a prefix is a directory, not a string prefix"
        );
        assert!(!f.allows("src/a/generated.rs"));
        assert!(!f.allows("src/a/b.py"));
        let mut request = GrepRequest::new("x");
        request.include = vec!["docs/**/*.md".into()];
        let f = PathFilter::new(&request).unwrap();
        assert!(f.allows("docs/x/y.md") && !f.allows("other/docs/y.md"));
        assert!(PathFilter::new(&GrepRequest::new("x"))
            .unwrap()
            .allows("anything"));
        let mut bad = GrepRequest::new("x");
        bad.include = vec!["[".into()];
        assert!(PathFilter::new(&bad).is_err());
    }
}
