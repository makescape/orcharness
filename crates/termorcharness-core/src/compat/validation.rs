//! Local, model-free contract results, `compat-validations.json` of the data directory:
//! read and matched here, with no network, by termorcharness-host and by the CLI and the bench.
//! termorcharness-host alone runs a contract suite and records its result (`compat/validation.rs`
//! there). A result validates one exact version of one engine on one platform, for the
//! adapter whose sources hash to its contract digest ([`Contract::digest`]); remote
//! manifests can revoke it, never create it.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

pub const FILE: &str = "compat-validations.json";
pub const MAX_BYTES: u64 = 32 * 1024;

/// A result is valid only for this adapter's source and this platform.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Validation {
    #[serde(default = "legacy_codex")]
    pub engine: String,
    pub version: String,
    pub contract: String,
    pub platform: String,
}

fn legacy_codex() -> String {
    "codex".into()
}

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
        return Err("fichier de validations trop volumineux".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// What is said, on stderr and in the journal, of a file [`read`] refused.
pub fn ignored(error: &str) -> String {
    format!("validations locales des moteurs ignorées : {error}")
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

/// The suite which validates a driver's installed CLI without a paid model call, and the
/// sources a result of it holds for. Declared by each engine crate (`CONTRACT`), so that
/// termorcharness-host and the CLI compute the same digest.
pub struct Contract {
    pub package: &'static str,
    pub suite: &'static str,
    pub version_env: &'static str,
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
    pub const fn new(
        package: &'static str,
        suite: &'static str,
        version_env: &'static str,
        sources: &'static [(&'static str, &'static [u8])],
    ) -> Self {
        Self {
            package,
            suite,
            version_env,
            sources,
            features: &[],
            hash: OnceLock::new(),
        }
    }

    /// The same suite, built with `features` of its package.
    pub const fn with_features(self, features: &'static [&'static str]) -> Self {
        let with = Self {
            package: self.package,
            suite: self.suite,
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
    /// containment and termorcharness's version: any change revokes the results recorded before.
    pub fn digest(&self) -> String {
        self.hash
            .get_or_init(|| {
                let mut hash = Sha256::new();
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
                    "/../termorcharness-sandbox/src/lib.rs"
                )));
                hash.update(crate::VERSION.as_bytes());
                format!("{:x}", hash.finalize())
            })
            .clone()
    }
}
