//! Local, model-free contract results, `compat-validations.json` of the data directory:
//! read and matched here, with no network, by orcharness-kernel-host and by the CLI and the bench.
//! orcharness-kernel-host alone runs a contract suite and records its result (`compat/validation.rs`
//! there). A result validates one exact version of one engine on one platform, for the
//! adapter whose sources hash to its contract digest ([`Contract::digest`]); remote
//! manifests can revoke it, never create it.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

/// Name of the local store for successful adapter contract results.
pub const FILE: &str = "compat-validations.json";
/// Maximum size of the validation store the reader accepts, in bytes.
pub const MAX_BYTES: u64 = 32 * 1024;

/// A result is valid only for this adapter's source and this platform.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Validation {
    /// Adapter identifier whose contract passed.
    #[serde(default = "legacy_codex")]
    pub engine: String,
    /// Engine version reported during that contract run.
    pub version: String,
    /// Digest binding the result to the tested adapter sources.
    pub contract: String,
    /// Architecture and operating system on which the contract ran.
    pub platform: String,
}

fn legacy_codex() -> String {
    "codex".into()
}

/// Local platform identifier used to key contract results.
pub fn platform() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

/// Every result of `data_dir`; none without the file. Read up to [`MAX_BYTES`].
pub fn read(data_dir: &Path) -> Result<Vec<Validation>, String> {
    let file = match std::fs::File::open(data_dir.join(FILE)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("validation file too large".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// What is said, on stderr and in the journal, of a file [`read`] refused.
pub fn ignored(error: &str) -> String {
    format!("local engine validations ignored: {error}")
}

/// The `(engine, version)` pairs of `data_dir` that validate here: this platform, a
/// stable version, and the digest `contract` gives for the engine. An engine whose digest
/// cannot be known (`None`) validates nothing.
pub fn matching(
    data_dir: &Path,
    contract: impl Fn(&str) -> Option<String>,
) -> Result<Vec<(String, String)>, String> {
    let platform = platform();
    Ok(read(data_dir)?
        .into_iter()
        .filter(|v| v.platform == platform)
        .filter(|v| contract(&v.engine).is_some_and(|digest| digest == v.contract))
        .filter(|v| crate::semver::Version::parse_stable(&v.version).is_some())
        .map(|v| (v.engine, v.version))
        .collect())
}

/// A version nobody else checked (`unknown`) is supported because a local result of the
/// same engine validated it exactly. `broken`, `unsupported` and `graceful` stay.
pub(super) fn supports(
    local: &[(String, String)],
    engine: &str,
    version: Option<&str>,
    status: super::Status,
) -> bool {
    status == super::Status::Unknown
        && version.is_some_and(|version| {
            local
                .iter()
                .any(|(driver, v)| driver == engine && v == version)
        })
}

/// The suites which validate a driver's installed CLI without a paid model call, and the
/// sources a result of it holds for. Declared by each engine crate (`CONTRACT`), so that
/// orcharness-kernel-host and the CLI compute the same digest.
pub struct Contract {
    /// Cargo package that owns the adapter's contract test.
    pub package: &'static str,
    /// Primary integration test target used when validating the adapter.
    pub suite: &'static str,
    additional_suites: &'static [&'static str],
    /// Environment variable supplying the version expected by the suite.
    pub version_env: &'static str,
    /// Named source bytes used to compute this contract's digest.
    pub sources: &'static [(&'static str, &'static [u8])],
    /// Cargo features of `package` the suite needs ([`Self::with_features`]); none by default.
    pub features: &'static [&'static str],
    hash: OnceLock<String>,
}

/// `(path, bytes)` of a file of the calling crate, for [`Contract::sources`].
#[macro_export]
macro_rules! contract_source {
    ($path:literal) => {
        (
            $path,
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/", $path)) as &[u8],
        )
    };
}

impl Contract {
    /// Defines an adapter contract, initially without feature overrides.
    pub const fn new(
        package: &'static str,
        suite: &'static str,
        version_env: &'static str,
        sources: &'static [(&'static str, &'static [u8])],
    ) -> Self {
        Self {
            package,
            suite,
            additional_suites: &[],
            version_env,
            sources,
            features: &[],
            hash: OnceLock::new(),
        }
    }

    /// The same suite, built with `features` of its package.
    pub const fn with_features(self, features: &'static [&'static str]) -> Self {
        let suites = self.additional_suites;
        self.with_options(features, suites)
    }

    /// Requires these integration targets in addition to the primary suite.
    pub const fn with_additional_suites(self, suites: &'static [&'static str]) -> Self {
        let features = self.features;
        self.with_options(features, suites)
    }

    /// All targets that must succeed before recording one validation.
    pub fn suites(&self) -> impl Iterator<Item = &'static str> {
        std::iter::once(self.suite).chain(self.additional_suites.iter().copied())
    }

    const fn with_options(
        self,
        features: &'static [&'static str],
        additional_suites: &'static [&'static str],
    ) -> Self {
        let with = Self {
            package: self.package,
            suite: self.suite,
            additional_suites,
            version_env: self.version_env,
            sources: self.sources,
            features,
            hash: OnceLock::new(),
        };
        // Its digest is not computed yet: nothing is lost (a const fn cannot drop it).
        std::mem::forget(self);
        with
    }

    /// Its sources, then this workspace's lockfile, the engine environment, the
    /// containment and orcharness's version: any change revokes the results recorded before.
    pub fn digest(&self) -> String {
        self.hash
            .get_or_init(|| {
                let mut hash = Sha256::new();
                for suite in self.additional_suites {
                    hash.update(b"--test\0");
                    hash.update(suite.as_bytes());
                    hash.update([0]);
                }
                for (name, bytes) in self.sources {
                    hash.update(name.as_bytes());
                    hash.update([0]);
                    hash.update(bytes);
                }
                hash.update(include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../Cargo.lock"
                )));
                hash.update(include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/src/engine_env.rs"
                )));
                hash.update(include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../sandbox/src/lib.rs"
                )));
                hash.update(crate::VERSION.as_bytes());
                format!("{:x}", hash.finalize())
            })
            .clone()
    }
}
