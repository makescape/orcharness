//! A search as the model asks for it (`orcharness.grep(...)` in Python), with
//! every bound checked before anything runs. Same shape as Cursor's grep tool.
use serde::Deserialize;
use serde_json::Value;

/// Maximum UTF-8 byte length of a search pattern.
pub const MAX_PATTERN_BYTES: usize = 1024;
/// Enough to show a whole function around its signature; the reply stays
/// bounded by `MAX_REPLY_BYTES`.
pub const MAX_CONTEXT: usize = 50;
/// Matching-line limit when a request leaves it unset or supplies zero in JSON.
pub const DEFAULT_MAX_RESULTS: usize = 200;
/// Matching lines returned at most, like Cursor's 1000 occurrences.
pub const MAX_RESULTS: usize = 1000;
/// Maximum number of globs in each include or exclude list.
pub const MAX_GLOBS: usize = 32;
const MAX_GLOB_BYTES: usize = 256;

/// An invalid search parameter, glob or regex.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct RequestError(pub String);

/// Parameters of the `search.grep` host call, as sent by the kernel.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Params {
    pattern: String,
    literal: bool,
    ignore_case: bool,
    whole_word: bool,
    path: Option<String>,
    include: Vec<String>,
    exclude: Vec<String>,
    before: usize,
    after: usize,
    max_results: usize,
}

/// Pattern, path scope, context and result bounds for one worktree search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepRequest {
    /// Regex source, or search text when `literal` is enabled.
    pub pattern: String,
    /// Match the pattern as plain text.
    pub literal: bool,
    /// Match without case distinctions.
    pub ignore_case: bool,
    /// Only whole words (`\b` on both sides).
    pub whole_word: bool,
    /// File or directory, relative to the worktree root.
    pub path: Option<String>,
    /// Globs; a glob without `/` applies to the file name, in any directory.
    pub include: Vec<String>,
    /// Same globs; an exclusion wins over an inclusion.
    pub exclude: Vec<String>,
    /// Number of context lines requested before each match.
    pub before: usize,
    /// Number of context lines requested after each match.
    pub after: usize,
    /// Maximum number of matching lines, excluding context.
    pub max_results: usize,
}

fn fail(message: impl Into<String>) -> RequestError {
    RequestError(message.into())
}

/// A relative path inside the worktree: no root, no `..`, no NUL.
pub fn validate_relative(path: &str) -> Result<(), RequestError> {
    let bad = path.is_empty()
        || path.starts_with('/')
        || path.contains('\0')
        || path.split('/').any(|part| part == "..");
    if bad {
        return Err(fail(format!(
            "path must be relative to the worktree: {path:?}"
        )));
    }
    Ok(())
}

impl GrepRequest {
    /// Creates a regex search with default bounds and no path restriction.
    pub fn new(pattern: impl Into<String>) -> Self {
        Self {
            pattern: pattern.into(),
            literal: false,
            ignore_case: false,
            whole_word: false,
            path: None,
            include: Vec::new(),
            exclude: Vec::new(),
            before: 0,
            after: 0,
            max_results: DEFAULT_MAX_RESULTS,
        }
    }

    /// Decodes kernel helper parameters, fills defaults and validates the request.
    pub fn from_json(params: &Value) -> Result<Self, RequestError> {
        let p: Params = serde_json::from_value(params.clone())
            .map_err(|e| fail(format!("invalid search parameters: {e}")))?;
        let request = Self {
            pattern: p.pattern,
            literal: p.literal,
            ignore_case: p.ignore_case,
            whole_word: p.whole_word,
            path: p
                .path
                .map(|p| p.trim_end_matches('/').to_owned())
                .filter(|p| p != "." && !p.is_empty()),
            include: p.include,
            exclude: p.exclude,
            before: p.before,
            after: p.after,
            max_results: if p.max_results == 0 {
                DEFAULT_MAX_RESULTS
            } else {
                p.max_results
            },
        };
        request.validate()?;
        Ok(request)
    }

    /// Checks limits and path syntax before compiling globs and the pattern.
    pub fn validate(&self) -> Result<(), RequestError> {
        // An empty pattern matches every line, as with `rg ''`: models use it
        // to print a file they are not sure exists.
        if self.pattern.len() > MAX_PATTERN_BYTES {
            return Err(fail(format!(
                "pattern longer than {MAX_PATTERN_BYTES} bytes"
            )));
        }
        if self.before > MAX_CONTEXT || self.after > MAX_CONTEXT {
            return Err(fail(format!("context is at most {MAX_CONTEXT} lines")));
        }
        if self.max_results == 0 || self.max_results > MAX_RESULTS {
            return Err(fail(format!("max_results is between 1 and {MAX_RESULTS}")));
        }
        if self.include.len() > MAX_GLOBS || self.exclude.len() > MAX_GLOBS {
            return Err(fail(format!(
                "at most {MAX_GLOBS} include and exclude globs"
            )));
        }
        if let Some(glob) = self
            .include
            .iter()
            .chain(&self.exclude)
            .find(|g| g.is_empty() || g.len() > MAX_GLOB_BYTES)
        {
            return Err(fail(format!("invalid glob: {glob:?}")));
        }
        if let Some(path) = &self.path {
            validate_relative(path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parameters_are_bounded() {
        let ok =
            GrepRequest::from_json(&json!({ "pattern": "fn main", "path": "src/", "before": 2 }))
                .unwrap();
        assert_eq!(
            (ok.path.as_deref(), ok.before, ok.max_results),
            (Some("src"), 2, 200)
        );
        assert_eq!(
            GrepRequest::from_json(&json!({ "pattern": "x", "path": "." }))
                .unwrap()
                .path,
            None
        );
        assert!(GrepRequest::from_json(&json!({ "pattern": "" })).is_ok());
        assert!(
            GrepRequest::from_json(&json!({ "pattern": "x", "before": 50, "after": 50 })).is_ok()
        );
        for bad in [
            json!({ "pattern": "x".repeat(1025) }),
            json!({ "pattern": "x", "after": 51 }),
            json!({ "pattern": "x", "max_results": 1001 }),
            json!({ "pattern": "x", "path": "../etc" }),
            json!({ "pattern": "x", "path": "/etc" }),
            json!({ "pattern": "x", "include": [""] }),
            json!({ "pattern": "x", "unknown": 1 }),
            json!({ "pattern": 3 }),
        ] {
            assert!(GrepRequest::from_json(&bad).is_err(), "{bad}");
        }
    }
}
