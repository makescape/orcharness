//! The search of one task's worktree: what `orcharness.grep` runs. Phase 1 reads
//! every file git sees; phase 2 (flag `search.index`) reads only the index
//! candidates of the base commit plus the files changed since. Both read the
//! same files in the same order, so they give the same reply.
use crate::index::{self, plan, IndexConfig, IndexHandle, Status};
use crate::matcher::Matcher;
use crate::overlay::Overlay;
use crate::paths::PathFilter;
use crate::read::Root;
use crate::reply::{Engine, GrepReply, IndexState, Stats};
use crate::request::{GrepRequest, RequestError};
use crate::scan;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Instant;

/// The worktree search could not be planned or performed.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    /// The search pattern, path scope or limits are invalid.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// Git could not enumerate the worktree candidates.
    #[error("git: {0}")]
    Git(#[from] orcharness_kernel_git::GitError),
    /// The worktree could not be opened for relative reads.
    #[error("worktree: {0}")]
    Io(#[from] std::io::Error),
}

/// Phase 2 settings of a worktree.
pub struct IndexOptions {
    /// Storage and size budget for its base-commit index.
    pub config: IndexConfig,
    /// Shared git directory: indexes are per repository.
    pub common_dir: PathBuf,
    /// Commit the worktree was created from.
    pub base: String,
    /// Private directory for the FSEvents barrier; `None`: changes from git only.
    pub cookies: Option<PathBuf>,
}

struct Indexed {
    handle: IndexHandle,
    overlay: Overlay,
}

/// Searches a task checkout with an optional base index and live worktree overlay.
pub struct WorktreeSearch {
    root: PathBuf,
    indexed: Option<Indexed>,
}

struct Plan {
    paths: Vec<String>,
    engine: Engine,
    index: IndexState,
    skipped: usize,
}

impl WorktreeSearch {
    /// Phase 1: every search reads every file.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            indexed: None,
        }
    }

    /// Phase 2: starts building (or opening) the index of the base commit.
    pub fn with_index(root: impl Into<PathBuf>, options: IndexOptions) -> Self {
        let root = root.into();
        let handle = IndexHandle::start(
            options.config,
            root.clone(),
            options.common_dir,
            options.base.clone(),
        );
        let overlay = Overlay::new(root.clone(), options.base, options.cookies);
        Self {
            root,
            indexed: Some(Indexed { handle, overlay }),
        }
    }

    /// Current state of the configured index, or `None` when indexing is disabled.
    pub fn index_status(&self) -> Option<Status> {
        self.indexed.as_ref().map(|i| i.handle.status())
    }

    /// Waits for the index (tests and the CLI); `None` without phase 2.
    pub fn wait_for_index(&self, timeout: std::time::Duration) -> Option<Status> {
        self.indexed.as_ref().map(|i| i.handle.wait(timeout))
    }

    /// Whether an indexed search has a filesystem watcher for its worktree overlay.
    pub fn watching(&self) -> bool {
        self.indexed.as_ref().is_some_and(|i| i.overlay.watching())
    }

    /// The changes since the base commit are known before the first search.
    pub fn primed(&self) -> bool {
        self.indexed.as_ref().is_some_and(|i| i.overlay.primed())
    }

    /// Searches current worktree content, using the index when available.
    pub fn grep(&self, request: &GrepRequest) -> Result<GrepReply, SearchError> {
        self.grep_with(request, false)
    }

    /// Phase 1 whatever the settings: the reference the index is checked against.
    pub fn grep_scan(&self, request: &GrepRequest) -> Result<GrepReply, SearchError> {
        self.grep_with(request, true)
    }

    fn grep_with(&self, request: &GrepRequest, force_scan: bool) -> Result<GrepReply, SearchError> {
        let start = Instant::now();
        request.validate()?;
        let matcher = Matcher::new(request)?;
        let filter = PathFilter::new(request)?;
        let plan = match (&self.indexed, force_scan) {
            (Some(indexed), false) => match indexed.handle.status() {
                Status::Ready(index) => {
                    match self.plan_indexed(indexed, &index, &matcher, &filter)? {
                        Ok(plan) => plan,
                        Err(damage) => {
                            indexed.handle.fail(damage.clone());
                            self.plan_scan(&filter, IndexState::Failed { error: damage })?
                        }
                    }
                }
                Status::NotReady(state) => self.plan_scan(&filter, state)?,
            },
            _ => self.plan_scan(&filter, IndexState::Off)?,
        };
        let root = Root::open(&self.root)?;
        let found = scan::run(&root, &plan.paths, &matcher, request);
        Ok(GrepReply {
            files: found.hits.len(),
            lines: found.lines,
            limit_hit: found.limit_hit,
            truncated: found.truncated,
            matches: found.hits,
            stats: Stats {
                engine: plan.engine,
                candidates: plan.paths.len(),
                elapsed_ms: start.elapsed().as_millis() as u64,
                index: plan.index,
                skipped: found.skipped + plan.skipped,
            },
        })
    }

    fn plan_scan(&self, filter: &PathFilter, index: IndexState) -> Result<Plan, SearchError> {
        let listing = orcharness_kernel_git::files::list(&self.root)?;
        Ok(Plan {
            paths: listing
                .paths
                .into_iter()
                .filter(|p| filter.allows(p))
                .collect(),
            engine: Engine::Scan,
            index,
            skipped: listing.skipped,
        })
    }

    /// The inner `Err` is a damaged index: the caller falls back to the scan.
    fn plan_indexed(
        &self,
        indexed: &Indexed,
        index: &index::format::Index,
        matcher: &Matcher,
        filter: &PathFilter,
    ) -> Result<Result<Plan, String>, SearchError> {
        let changes = indexed.overlay.changes(&index.files)?;
        // The regex compiled, so it parses; `All` is the safe answer anyway.
        let query = plan::plan(&matcher.pattern, matcher.ignore_case).unwrap_or(plan::Query::All);
        let ids = match index::candidates(index, &query) {
            Ok(ids) => ids,
            Err(damage) => return Ok(Err(damage.to_string())),
        };
        let unchanged = |path: &&String| filter.allows(path) && !changes.paths.contains(*path);
        let mut paths: BTreeSet<String> = match ids {
            None => index.files.iter().filter(unchanged).cloned().collect(),
            Some(ids) => ids
                .iter()
                .map(|&id| &index.files[id as usize])
                .filter(unchanged)
                .cloned()
                .collect(),
        };
        paths.extend(changes.paths.iter().filter(|p| filter.allows(p)).cloned());
        Ok(Ok(Plan {
            paths: paths.into_iter().collect(),
            engine: Engine::Index,
            index: IndexState::Ready {
                commit: index.meta.commit.clone(),
                changed: changes.paths.len(),
                changes_from: changes.from,
            },
            skipped: 0,
        }))
    }
}
