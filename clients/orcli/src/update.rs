//! `orcli harness update`: installs the matching harness from `makescape/orcharness`.
//! A shared release pins its own tag. Standalone releases select by RPC compatibility.
//!
//! A release carries per target `orcharness-kernel-<target>.tar.gz`, its `harness.json` as
//! `orcharness-kernel-<target>.json` and a `SHA256SUMS` (the harness's `scripts-release.ts`). The
//! manifests are read first, so only the archive chosen is downloaded. The archive is checked
//! against `SHA256SUMS`, every file it unpacks against `harness.json`, and the package is read as
//! `check-package` reads it before `harness/current` changes: any refusal leaves the installation
//! as it was. `curl` and `tar` do the network and the unpacking, as the installers do.
use crate::install;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The release list of the harness repository; `ORCLI_HARNESS_RELEASES` replaces it (tests,
/// mirrors). HTTPS downloads and local `file://` fixtures are supported.
pub(crate) const RELEASES: &str =
    "https://api.github.com/repos/makescape/orcharness/releases?per_page=30";
pub(crate) fn tag_url(tag: &str) -> String {
    format!("https://api.github.com/repos/makescape/orcharness/releases/tags/{tag}")
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Releases {
    Single(Release),
    List(Vec<Release>),
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    #[serde(default)]
    id: String,
    version: String,
    target: String,
    #[serde(default)]
    rpc_protocol: serde_json::Value,
    files: std::collections::BTreeMap<String, Pinned>,
}

#[derive(Deserialize)]
struct Pinned {
    sha256: String,
}

/// The target triple of the packages this build of orcli runs.
pub(crate) fn target() -> Result<&'static str, String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok("x86_64-unknown-linux-gnu"),
        ("macos", "aarch64") => Ok("aarch64-apple-darwin"),
        ("windows", "x86_64") => Ok("x86_64-pc-windows-msvc"),
        (os, arch) => Err(trf!(
            "no harness package is published for {os} {arch}",
            "aucun paquet harness n’est publié pour {os} {arch}"
        )),
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn sha256(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(hex(&Sha256::digest(&bytes)))
}

pub(crate) fn fetch(url: &str, to: &Path) -> Result<(), String> {
    download(url, to, &["--retry", "2"])
}

pub(crate) fn fetch_metadata(url: &str, to: &Path) -> Result<(), String> {
    download(url, to, &["--connect-timeout", "4", "--max-time", "12"])
}

fn download(url: &str, to: &Path, limits: &[&str]) -> Result<(), String> {
    let status = Command::new("curl")
        .args(["--disable", "--globoff"])
        .args(limits)
        .args([
            "-fsSL",
            "--proto",
            "=https,file",
            "--proto-redir",
            "=https",
            "-o",
        ])
        .arg(to)
        .arg("--")
        .arg(url)
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| trf!("curl not found ({e})", "curl introuvable ({e})"))?;
    match status.success() {
        true => Ok(()),
        false => Err(trf!(
            "cannot download {url}",
            "impossible de télécharger {url}"
        )),
    }
}

/// The release track. A preview is eligible only after opting in to latest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Channel {
    #[default]
    Stable,
    Latest,
}

impl Channel {
    pub(crate) const NAMES: [&'static str; 2] = ["stable", "latest"];

    pub(crate) fn of(name: &str) -> Option<Self> {
        match name {
            "stable" => Some(Self::Stable),
            "latest" => Some(Self::Latest),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Latest => "latest",
        }
    }

    pub(crate) fn admits(self, tag: &str, prerelease: bool) -> bool {
        Version::parse(tag).is_some_and(|version| {
            self == Self::Latest || (!prerelease && version.prerelease.is_none())
        })
    }
}

/// The precedence of a published version, without its optional build metadata.
#[derive(Eq, PartialEq)]
pub(crate) struct Version<'a> {
    core: (u64, u64, u64),
    prerelease: Option<&'a str>,
}

impl<'a> Version<'a> {
    pub(crate) fn parse(text: &'a str) -> Option<Self> {
        let version = text.strip_prefix('v').unwrap_or(text);
        let identifiers = |part: &str| {
            part.split('.').all(|id| {
                !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        };
        let (version, build) = version
            .split_once('+')
            .map_or((version, None), |(v, b)| (v, Some(b)));
        if build.is_some_and(|part| !identifiers(part)) {
            return None;
        }
        let (core, prerelease) = version
            .split_once('-')
            .map_or((version, None), |(v, p)| (v, Some(p)));
        let numeric = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        let leading_zero = |part: &str| part.len() > 1 && part.starts_with('0');
        if prerelease.is_some_and(|part| {
            !identifiers(part) || part.split('.').any(|id| numeric(id) && leading_zero(id))
        }) {
            return None;
        }
        let mut parts = core.split('.').map(|part| {
            (numeric(part) && !leading_zero(part))
                .then(|| part.parse::<u64>().ok())
                .flatten()
        });
        let core = (parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(Self { core, prerelease })
    }
}

impl Ord for Version<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        self.core
            .cmp(&other.core)
            .then_with(|| match (self.prerelease, other.prerelease) {
                (Some(a), Some(b)) => {
                    let key = |id: &str| {
                        let numeric = id.bytes().all(|b| b.is_ascii_digit());
                        (numeric, if numeric { id.len() } else { 0 })
                    };
                    for (x, y) in a.split('.').zip(b.split('.')) {
                        let (numeric_x, len_x) = key(x);
                        let (numeric_y, len_y) = key(y);
                        let order = numeric_y
                            .cmp(&numeric_x)
                            .then(len_x.cmp(&len_y))
                            .then(x.cmp(y));
                        if order != Ordering::Equal {
                            return order;
                        }
                    }
                    a.split('.').count().cmp(&b.split('.').count())
                }
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
            })
    }
}

impl PartialOrd for Version<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// One number for orcli, its harness and Inser: 0.0.X, then 0.1.X from 0.1.5. The series restarted
/// below old standalone releases. Never cross from one to the other implicitly.
pub(crate) fn local_build(text: &str) -> bool {
    Version::parse(text)
        .is_some_and(|version| matches!(version.core, (0, 0, 1..=999) | (0, 1, 5..=999)))
}

pub(crate) fn release_build() -> bool {
    option_env!("ORCLI_RELEASE_BUILD") == Some("1")
}

pub(crate) fn crosses_series(candidate: &str, installed: &str) -> bool {
    Version::parse(installed).is_some() && local_build(candidate) != local_build(installed)
}

pub(crate) fn compare(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    Some(Version::parse(a)?.cmp(&Version::parse(b)?))
}

/// What `SHA256SUMS` says of `name`.
pub(crate) fn listed(sums: &str, name: &str) -> Option<String> {
    let mut entries = sums.lines().filter_map(|line| {
        let (digest, file) = line.split_once(' ')?;
        (file.trim_start_matches([' ', '*']) == name).then_some(digest)
    });
    let one = entries.next()?;
    (entries.next().is_none() && one.len() == 64 && one.bytes().all(|c| c.is_ascii_hexdigit()))
        .then(|| one.to_ascii_lowercase())
}

/// Installs the newest compatible package in `home` and returns what to tell the user.
pub fn update(home: &Path) -> Result<String, String> {
    for_channel(home, Channel::Stable)
}

pub(crate) fn for_channel(home: &Path, channel: Channel) -> Result<String, String> {
    let source = std::env::var("ORCLI_HARNESS_RELEASES").unwrap_or_else(|_| RELEASES.into());
    let version = env!("CARGO_PKG_VERSION");
    if source == RELEASES && local_build(version) {
        return Err(local_update_notice());
    }
    let required = local_build(version).then_some(version);
    update_from(home, &source, target()?, channel, required)
}

pub(crate) fn local_update_notice() -> String {
    tr!(
        "Public updates are disabled for 0.1.X. Run the installer with an explicit version or rebuild from source.",
        "Les mises à jour publiques sont désactivées en 0.1.X. Relancez l’installateur avec une version explicite ou recompilez depuis les sources."
    )
    .to_owned()
}

pub(crate) fn series_refused(current: &str, candidate: &str) -> String {
    trf!(
        "version {current} belongs to another release series than {candidate}. Choose a separate ORCLI_HOME",
        "la version {current} appartient à une autre série que {candidate}. Choisissez un ORCLI_HOME distinct"
    )
}

/// Read under the installation lock. An unreadable pointer or a hand-picked folder
/// must not be mistaken for an empty profile during a shared release install.
pub(crate) fn active_version(root: &Path, candidate: &str) -> Result<String, String> {
    let path = root.join("current");
    if path.is_symlink() {
        return Err(crate::upgrade::unknown_profile());
    }
    let current = match fs::read_to_string(&path) {
        Ok(text) => text.trim().to_owned(),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if (local_build(candidate) && !local_build(&current)) || crosses_series(candidate, &current) {
        return Err(series_refused(&current, candidate));
    }
    Ok(current)
}

#[test]
fn the_local_series_is_separate_from_previous_releases() {
    assert!(local_build("v0.0.1"));
    assert!(local_build("0.0.999+aaaaaaa-local"));
    assert!(local_build("v0.1.5") && local_build("0.1.999+aaaaaaa"));
    assert!(!crosses_series("0.1.5", "0.0.3+bfab369"));
    assert!(crosses_series("0.1.5", "0.6.8+9a6a084"));
    assert!(crosses_series("0.6.8+9a6a084", "0.0.1+dev"));
    assert!(crosses_series("0.0.2", "0.2.0"));
    assert!(!crosses_series("0.0.12", "0.0.9"));
    assert!(!crosses_series("0.6.8", ""));
    for other in [
        "0.0.0", "0.0.01", "0.0.1000", "0.1.1", "0.1.4", "0.1.1000", "1.0.0",
    ] {
        assert!(!local_build(other), "{other}");
    }
}

/// The newest release of `source` whose package for `target` speaks this orcli's protocol,
/// its manifest downloaded into `work`.
struct Choice {
    tag: String,
    manifest: Manifest,
    archive_url: String,
    sums: String,
    manifest_digest: String,
}

fn choose(
    source: &str,
    target: &str,
    work: &Path,
    channel: Channel,
    required: Option<&str>,
    paired_upgrade: bool,
) -> Result<Choice, String> {
    let ours = u64::from(orcharness_rpc::PROTOCOL_VERSION);
    let list = work.join("releases.json");
    // An older explicitly selected tag need not be on the first GitHub releases page.
    let tag = required.map(|version| format!("v{version}"));
    let endpoint = tag
        .as_ref()
        .filter(|_| source == RELEASES)
        .map(|tag| tag_url(tag));
    fetch_metadata(endpoint.as_deref().unwrap_or(source), &list)?;
    let text = std::fs::read(&list).map_err(|e| e.to_string())?;
    let releases: Releases = serde_json::from_slice(&text)
        .map_err(|e| trf!("{source}: unreadable ({e})", "{source} : illisible ({e})"))?;
    let mut releases = match releases {
        Releases::Single(release) => vec![release],
        Releases::List(releases) => releases,
    };
    releases.retain(|release| {
        !release.draft
            && release.tag_name.starts_with('v')
            && (required.is_some() || !local_build(&release.tag_name))
            && tag.as_ref().is_none_or(|tag| release.tag_name == *tag)
            && channel.admits(&release.tag_name, release.prerelease)
    });
    releases.sort_by(|a, b| compare(&b.tag_name, &a.tag_name).unwrap_or(std::cmp::Ordering::Equal));

    let archive_name = format!("orcharness-kernel-{target}.tar.gz");
    let manifest_name = format!("orcharness-kernel-{target}.json");
    let asset = |release: &Release, name: &str| {
        release
            .assets
            .iter()
            .find(|asset| asset.name == name)
            .map(|asset| asset.browser_download_url.clone())
    };
    let mut newest_protocol = None;
    for release in &releases {
        let (Some(manifest_url), Some(archive_url), Some(sums_url)) = (
            asset(release, &manifest_name),
            asset(release, &archive_name),
            asset(release, "SHA256SUMS"),
        ) else {
            continue;
        };
        let path = work.join(format!("{}.json", release.tag_name));
        fetch_metadata(&manifest_url, &path)?;
        let sums_path = work.join("SHA256SUMS");
        fetch_metadata(&sums_url, &sums_path)?;
        let sums = fs::read_to_string(&sums_path).map_err(|e| e.to_string())?;
        let manifest_digest = checked_digest(&sums, &manifest_name, &path)?;
        if listed(&sums, &archive_name).is_none() {
            return Err(trf!(
                "{archive_name} needs one SHA-256 digest in SHA256SUMS",
                "{archive_name} doit avoir une seule empreinte SHA-256 dans SHA256SUMS"
            ));
        }
        let text = std::fs::read(&path).map_err(|e| e.to_string())?;
        let manifest: Manifest = serde_json::from_slice(&text)
            .map_err(|e| trf!("{manifest_url}: {e}", "{manifest_url} : {e}"))?;
        if manifest.id != "orcharness" {
            return Err(trf!(
                "{manifest_name}: expected the orcharness package id",
                "{manifest_name} : identifiant de paquet orcharness attendu"
            ));
        }
        if manifest.target != target {
            let found = &manifest.target;
            return Err(trf!(
                "{manifest_name} targets {found}, expected {target}",
                "{manifest_name} cible {found}, cible attendue : {target}"
            ));
        }
        if compare(&manifest.version, &release.tag_name) != Some(std::cmp::Ordering::Equal)
            || required.is_some_and(|version| manifest.version.split('+').next() != Some(version))
        {
            return Err(trf!(
                "{manifest_name}: the version does not match the release tag",
                "{manifest_name} : la version ne correspond pas au tag de la release"
            ));
        }
        let theirs = install::announced(&manifest.rpc_protocol, &manifest_name);
        newest_protocol.get_or_insert(theirs.clone());
        // A notification for a new pair can cross an RPC boundary. Only the new
        // CLI may install it, with its own strict protocol and executable probes.
        if theirs == Ok(ours) || (paired_upgrade && theirs.is_ok()) {
            return Ok(Choice {
                tag: release.tag_name.clone(),
                manifest,
                archive_url,
                sums,
                manifest_digest,
            });
        }
    }
    Err(match newest_protocol {
        Some(theirs) => install::protocol_refused(
            &trf!(
                "the newest harness package published for {target}",
                "le dernier paquet harness publié pour {target}"
            ),
            theirs,
        ),
        None if tag.is_some() => {
            let tag = tag.as_deref().unwrap_or_default();
            trf!(
                "no harness package is published for {target} at {tag}",
                "aucun paquet harness n’est publié pour {target} au tag {tag}"
            )
        }
        None => trf!(
            "no harness package is published for {target} in {source}",
            "aucun paquet harness n’est publié pour {target} dans {source}"
        ),
    })
}

/// The latest compatible published build for the selected channel, without an archive download.
pub(crate) fn latest(
    source: &str,
    target: &str,
    work: &Path,
    channel: Channel,
    required: Option<&str>,
    paired_upgrade: bool,
) -> Result<String, String> {
    let build = choose(source, target, work, channel, required, paired_upgrade)?
        .manifest
        .version;
    package_name(&build)?;
    Ok(build)
}

pub(crate) fn newer(home: &Path, build: &str) -> Option<String> {
    package_name(build).ok()?;
    let root = home.join("harness");
    let current = fs::read_to_string(root.join("current")).unwrap_or_default();
    let failed = root.join(format!("startup-failed-{build}")).exists();
    (current.trim() != build
        && !crosses_series(build, current.trim())
        && !older_build(build, current.trim())
        && !failed)
        .then(|| build.to_owned())
}

pub(crate) fn older_build(candidate: &str, current: &str) -> bool {
    compare(candidate, current) == Some(std::cmp::Ordering::Less)
}

/// [`update`] from the release list at `source`, for the packages of `target`.
pub(crate) fn update_from(
    home: &Path,
    source: &str,
    target: &str,
    channel: Channel,
    required: Option<&str>,
) -> Result<String, String> {
    let root = home.join("harness");
    let _lock = lock(&root)?;
    let work = staging_dir(&root, ".download.")?;
    let Choice {
        tag,
        manifest,
        archive_url,
        sums,
        manifest_digest,
    } = choose(source, target, work.path(), channel, required, false)?;
    let archive_name = format!("orcharness-kernel-{target}.tar.gz");
    let manifest_name = format!("orcharness-kernel-{target}.json");
    let build = manifest.version.clone();
    package_name(&build)?;
    let current = active_version(&root, &build)?;
    let installed = current.trim();
    let cli = crate::upgrade::check_profile(home, &build, installed, required.is_some())?;
    if let (Some(required), Some(cli)) = (required, cli) {
        if required != cli {
            return Err(trf!(
                "installed orcli {cli} requires its matching harness. Upgrade both to {required} together",
                "orcli {cli} installé exige son propre harness. Mettez les deux à jour vers {required} ensemble"
            ));
        }
    }
    if older_build(&build, installed) {
        let newer = trf!(
            "harness {installed} is newer than available release {build}",
            "le harness {installed} est plus récent que la release disponible {build}"
        );
        return if required.is_some() {
            Err(newer)
        } else {
            Ok(newer)
        };
    }
    if current.trim() == build && matches_package(&root.join(&build), &manifest, &manifest_digest) {
        return Ok(trf!(
            "harness {build} ({}) is already the active one",
            "le harness {build} ({}) est déjà celui en service",
            tag
        ));
    }
    let archive = work.path().join(&archive_name);
    fetch(&archive_url, &archive)?;
    checked_digest(&sums, &archive_name, &archive)?;

    let staging = staging_dir(&root, ".staging.")?;
    let unpacked = Command::new("tar")
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(staging.path())
        .status()
        .map_err(|e| trf!("tar not found ({e})", "tar introuvable ({e})"))?;
    if !unpacked.success() {
        return Err(trf!(
            "{archive_name}: cannot unpack",
            "{archive_name} : impossible à décompresser"
        ));
    }
    // The manifest in the archive is the one checked above, and pins every file it ships.
    if sha256(&staging.path().join("harness.json"))? != manifest_digest {
        return Err(trf!(
            "{archive_name}: its harness.json is not {manifest_name}",
            "{archive_name} : son harness.json n’est pas {manifest_name}"
        ));
    }
    verify_package(staging.path(), &manifest)?;
    activate(
        &root,
        work.path(),
        staging.path(),
        &build,
        |pointer, current| fs::rename(pointer, current).map_err(|e| e.to_string()),
    )?;
    let previous = current.trim();
    Ok(match previous.is_empty() {
        true => trf!(
            "harness {build} ({}) installed",
            "harness {build} ({}) installé",
            tag
        ),
        false => trf!(
            "harness {build} ({}) installed; the previous one, {previous}, stays in {}",
            "harness {build} ({}) installé ; le précédent, {previous}, reste dans {}",
            tag,
            root.display()
        ),
    })
}

fn checked_digest(sums: &str, name: &str, path: &Path) -> Result<String, String> {
    let actual = sha256(path)?;
    if listed(sums, name).as_deref() != Some(actual.as_str()) {
        return Err(trf!(
            "{name} does not match SHA256SUMS: nothing was changed",
            "{name} ne correspond pas à SHA256SUMS : rien n’a été changé"
        ));
    }
    Ok(actual)
}

fn verify_package(folder: &Path, manifest: &Manifest) -> Result<(), String> {
    let package = install::package(folder)?;
    if !manifest
        .files
        .keys()
        .any(|path| folder.join(path) == package.program)
    {
        let program = package.program.display();
        return Err(trf!(
            "{program} has no digest in harness.json",
            "{program} n’a pas de somme de contrôle dans harness.json"
        ));
    }
    for (path, pinned) in &manifest.files {
        let file = Path::new(path);
        if !install::stays_inside(file)
            || sha256(&folder.join(file)).as_deref() != Ok(pinned.sha256.as_str())
        {
            return Err(trf!(
                "harness file {path} does not match its harness.json: nothing was changed",
                "le fichier {path} du harness ne correspond pas à son harness.json : rien n’a été changé"
            ));
        }
    }
    crate::daemon::check_program(&package.program, crate::daemon::PROTOCOL_WAIT)
}

fn matches_package(folder: &Path, manifest: &Manifest, digest: &str) -> bool {
    !folder.is_symlink()
        && sha256(&folder.join("harness.json")).as_deref() == Ok(digest)
        && verify_package(folder, manifest).is_ok()
}

fn lock_file(root: &Path) -> Result<File, String> {
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("install.lock"))
        .map_err(|e| e.to_string())
}

pub(crate) fn lock(root: &Path) -> Result<File, String> {
    let lock = lock_file(root)?;
    lock.lock().map_err(|e| e.to_string())?;
    Ok(lock)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StartupTrial {
    root: PathBuf,
    candidate: String,
    previous: String,
}

impl StartupTrial {
    fn marker(root: &Path, candidate: &str) -> PathBuf {
        root.join(format!("startup-trial-{candidate}"))
    }

    fn read(root: &Path, current: &str) -> Option<Self> {
        package_name(current).ok()?;
        let text = fs::read_to_string(Self::marker(root, current)).ok()?;
        let (candidate, previous) = text.trim_end().split_once('\n')?;
        if candidate != current || package_name(previous).is_err() || previous == candidate {
            return None;
        }
        Some(Self {
            root: root.into(),
            candidate: candidate.into(),
            previous: previous.into(),
        })
    }

    pub(crate) fn of(harness: &install::Harness) -> Option<Self> {
        let home = install::home().ok()?;
        if install::installed(&home).as_ref().ok()? != harness {
            return None;
        }
        Self::read(&home.join("harness"), harness.version.as_deref()?)
    }

    fn reserve(&self) -> Result<Option<File>, String> {
        let lock = lock_file(&self.root)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(error) => return Err(error.to_string()),
        }
        let current = fs::read_to_string(self.root.join("current")).map_err(|e| e.to_string())?;
        Ok((Self::read(&self.root, current.trim()).as_ref() == Some(self)).then_some(lock))
    }

    pub(crate) fn confirm(&self, running: &str) {
        if running == self.candidate {
            if let Ok(Some(_lock)) = self.reserve() {
                let _ = fs::remove_file(Self::marker(&self.root, &self.candidate));
                let _ =
                    fs::remove_file(self.root.join(format!("startup-failed-{}", self.candidate)));
            }
        }
    }

    pub(crate) fn roll_back(&self) -> Result<Option<install::Harness>, String> {
        let Some(_lock) = self.reserve()? else {
            return Ok(None);
        };
        let previous = install::package(&self.root.join(&self.previous))?;
        let pointer = self.root.join("current.rollback");
        fs::write(&pointer, format!("{}\n", self.previous)).map_err(|e| e.to_string())?;
        fs::rename(&pointer, self.root.join("current")).map_err(|e| e.to_string())?;
        let _ = fs::write(
            self.root.join(format!("startup-failed-{}", self.candidate)),
            [],
        );
        let _ = fs::remove_file(Self::marker(&self.root, &self.candidate));
        Ok(Some(previous))
    }
}

pub(crate) fn package_name(build: &str) -> Result<&Path, String> {
    let name = Path::new(build);
    if !install::stays_inside(name) || name.components().count() != 1 {
        return Err(trf!(
            "invalid harness version: {build}",
            "version du harness invalide : {build}"
        ));
    }
    Ok(name)
}

/// With the install lock held, place the verified package and let the caller commit the
/// pointer. A refused switch puts back the previous directory when repairing a build.
pub(crate) fn activate(
    root: &Path,
    work: &Path,
    staging: &Path,
    build: &str,
    commit: impl FnOnce(&Path, &Path) -> Result<(), String>,
) -> Result<(), String> {
    let folder = root.join(build);
    let current = root.join("current");
    let previous = fs::read_to_string(&current).unwrap_or_default();
    let previous_trial = StartupTrial::read(root, previous.trim());
    let verified = previous_trial
        .as_ref()
        .map_or_else(|| previous.trim(), |trial| &trial.previous);
    let pointer = work.join("current.new");
    fs::write(&pointer, format!("{build}\n")).map_err(|e| e.to_string())?;
    let text = fs::read(staging.join("harness.json")).map_err(|e| e.to_string())?;
    let manifest: Manifest = serde_json::from_slice(&text).map_err(|e| e.to_string())?;
    let digest = hex(&Sha256::digest(&text));
    let matched = matches_package(&folder, &manifest, &digest);
    if folder.is_symlink()
        || (!matched
            && folder.try_exists().map_err(|e| e.to_string())?
            && (previous.trim() != build
                || sha256(&folder.join("harness.json")).as_deref() != Ok(&digest)))
    {
        return Err(crate::upgrade::unknown_profile());
    }
    if package_name(verified).is_ok() && verified != build && previous.trim() != build {
        let trial = work.join("startup-trial.new");
        fs::write(&trial, format!("{build}\n{verified}\n")).map_err(|e| e.to_string())?;
        fs::rename(trial, StartupTrial::marker(root, build)).map_err(|e| e.to_string())?;
    }
    if matched {
        commit(&pointer, &current)?;
    } else {
        let replaced = root.join(format!(".replaced.{}", std::process::id()));
        replace(staging, &folder, &replaced, || commit(&pointer, &current))?;
    }
    if let Some(trial) = previous_trial
        .as_ref()
        .filter(|trial| trial.candidate != build)
    {
        let _ = fs::remove_file(StartupTrial::marker(root, &trial.candidate));
    }

    // A manifest alone does not prove that the updater owns a sibling directory.
    // Leave manual packages and rollback targets in place, including legacy ones.
    Ok(())
}

/// All paths must share a filesystem. Moving the old entry also works for a running Windows
/// executable. If restoring it fails, leave it in place and include its path in the error.
pub(crate) fn replace(
    from: &Path,
    to: &Path,
    aside: &Path,
    commit: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let previous = match fs::symlink_metadata(to) {
        Ok(meta) => {
            if aside.is_symlink() || aside.try_exists().map_err(|e| e.to_string())? {
                return Err(crate::upgrade::unknown_profile());
            }
            fs::rename(to, aside).map_err(|e| e.to_string())?;
            Some(meta.is_dir())
        }
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e.to_string()),
    };
    let result = match fs::rename(from, to) {
        Ok(()) => commit().map_err(|error| match fs::rename(to, from) {
            Ok(()) => error,
            Err(e) => {
                let to = to.display();
                trf!(
                    "{error} (could not move {to}: {e})",
                    "{error} (impossible de déplacer {to} : {e})"
                )
            }
        }),
        Err(e) => Err(e.to_string()),
    };
    if let Some(directory) = previous {
        match result {
            Ok(()) if directory => {
                let _ = fs::remove_dir_all(aside);
            }
            Ok(()) => {
                let _ = fs::remove_file(aside);
            }
            Err(error) => {
                fs::rename(aside, to).map_err(|e| {
                    let aside = aside.display();
                    trf!(
                        "{error} (could not restore {aside}: {e})",
                        "{error} (impossible de restaurer {aside} : {e})"
                    )
                })?;
                return Err(error);
            }
        }
    }
    result
}

/// A fresh workspace on the installation filesystem. Never reuse or clean a
/// directory left by a previous process that happened to have the same PID.
pub(crate) fn staging_dir(root: &Path, prefix: &str) -> Result<tempfile::TempDir, String> {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(root)
        .map_err(|e| e.to_string())
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    pub(crate) const TARGET: &str = "x86_64-unknown-linux-gnu";

    /// A published package of `build` speaking `protocol`, in `dir/<tag>/`: archive, manifest,
    /// SHA256SUMS, as `scripts-release.ts` uploads them. Returns the release's list entry.
    pub(crate) fn publish(dir: &Path, tag: &str, build: &str, protocol: u32) -> serde_json::Value {
        publish_target(dir, tag, build, protocol, TARGET, TARGET)
    }

    fn publish_target(
        dir: &Path,
        tag: &str,
        build: &str,
        protocol: u32,
        target: &str,
        manifest_target: &str,
    ) -> serde_json::Value {
        let package = dir.join(format!("{tag}-package"));
        std::fs::create_dir_all(package.join("bin")).unwrap();
        let name = if target == "x86_64-pc-windows-msvc" {
            "bin/orcharness-kerneld.exe"
        } else {
            "bin/orcharness-kerneld"
        };
        let program = package.join(name);
        std::fs::write(
            &program,
            format!("#!/bin/sh\n[ \"$1\" = --rpc-protocol ] && {{ echo {protocol}; exit 0; }}\nexit 3\n"),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let manifest = json!({
            "format": 1, "id": "orcharness", "version": build, "target": manifest_target,
            "launch": { "protocol": 1, "program": name },
            "rpcProtocol": protocol,
            "files": { name: { "sha256": sha256(&program).unwrap(), "executable": true } },
        })
        .to_string();
        std::fs::write(package.join("harness.json"), &manifest).unwrap();
        let assets = dir.join(tag);
        std::fs::create_dir_all(&assets).unwrap();
        let archive = assets.join(format!("orcharness-kernel-{target}.tar.gz"));
        let made = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&package)
            .args(["harness.json", name])
            .status()
            .unwrap();
        assert!(made.success());
        let json = assets.join(format!("orcharness-kernel-{target}.json"));
        std::fs::write(&json, &manifest).unwrap();
        let sums = format!(
            "{}  orcharness-kernel-{target}.json\n{}  orcharness-kernel-{target}.tar.gz\n",
            sha256(&json).unwrap(),
            sha256(&archive).unwrap()
        );
        std::fs::write(assets.join("SHA256SUMS"), sums).unwrap();
        let asset = |name: &str| json!({ "name": name, "browser_download_url": format!("file://{}", assets.join(name).display()) });
        json!({
            "tag_name": tag, "draft": false, "prerelease": false,
            "assets": [
                asset(&format!("orcharness-kernel-{target}.tar.gz")),
                asset(&format!("orcharness-kernel-{target}.json")),
                asset("SHA256SUMS"),
            ],
        })
    }

    #[test]
    fn the_manifest_and_package_must_match_each_requested_target() {
        let protocol = orcharness_rpc::PROTOCOL_VERSION;
        for target in ["aarch64-apple-darwin", "x86_64-pc-windows-msvc"] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home");
            let source = list(
                dir.path(),
                &[
                    publish(dir.path(), "v9.0.0", "9.0.0+0000009", protocol),
                    publish_target(
                        dir.path(),
                        "v1.0.0",
                        "1.0.0+0000001",
                        protocol,
                        target,
                        target,
                    ),
                ],
            );
            update_from(&home, &source, target, Channel::Stable, None).unwrap();
            assert_eq!(current(&home), "1.0.0+0000001\n");
            let program = install::installed(&home).unwrap().program;
            assert!(program.is_file());
            assert_eq!(program.extension().is_some(), target.contains("windows"));

            let source = list(
                dir.path(),
                &[publish_target(
                    dir.path(),
                    "v2.0.0",
                    "2.0.0+0000002",
                    protocol,
                    target,
                    TARGET,
                )],
            );
            let error = i18n::with(i18n::Lang::En, || {
                update_from(&home, &source, target, Channel::Stable, None)
            })
            .unwrap_err();
            assert!(
                error.ends_with(&format!("targets {TARGET}, expected {target}")),
                "{error}"
            );
            assert_eq!(current(&home), "1.0.0+0000001\n");
            assert!(!home.join("harness/2.0.0+0000002").exists());
        }
    }

    pub(crate) fn list(dir: &Path, releases: &[serde_json::Value]) -> String {
        let path = dir.join("releases.json");
        std::fs::write(
            &path,
            serde_json::Value::from(releases.to_vec()).to_string(),
        )
        .unwrap();
        format!("file://{}", path.display())
    }

    #[test]
    fn shared_release_requires_its_exact_tag_target_id_and_rpc_before_activation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let version = env!("CARGO_PKG_VERSION");
        let tag = format!("v{version}");
        let build = format!("{version}+7654321");
        let rpc = orcharness_rpc::PROTOCOL_VERSION;
        let legacy = publish(root, "v0.6.8", "0.6.8+9a6a084", rpc);
        let home = root.join("home");
        let source = list(root, std::slice::from_ref(&legacy));
        let run = || {
            i18n::with(i18n::Lang::En, || {
                update_from(&home, &source, TARGET, Channel::Stable, Some(version))
            })
        };
        assert!(run().unwrap_err().contains(&tag));
        let foreign = publish_target(
            root,
            &tag,
            &build,
            rpc,
            "aarch64-apple-darwin",
            "aarch64-apple-darwin",
        );
        list(root, &[legacy.clone(), foreign]);
        assert!(run().unwrap_err().contains(TARGET));
        let stale = publish(root, &tag, "0.6.8+9a6a084", rpc);
        list(root, &[legacy.clone(), stale]);
        assert!(run()
            .unwrap_err()
            .contains("does not match the release tag"));
        let incompatible = publish(root, &tag, &build, rpc + 1);
        list(root, &[legacy.clone(), incompatible]);
        assert!(run().unwrap_err().contains("speaks RPC protocol"));
        let matching = publish(root, &tag, &build, rpc);
        list(root, &[legacy, matching.clone()]);
        let assets = root.join(&tag);
        let name = format!("orcharness-kernel-{TARGET}.json");
        let sidecar = assets.join(&name);
        let sums = assets.join("SHA256SUMS");
        let original = fs::read_to_string(&sidecar).unwrap();
        let checks = fs::read_to_string(&sums).unwrap();
        let digest = sha256(&sidecar).unwrap();
        fs::write(
            &sidecar,
            original.replace("\"id\":\"orcharness\"", "\"id\":\"other\""),
        )
        .unwrap();
        assert!(run().unwrap_err().contains("does not match SHA256SUMS"));
        fs::write(&sums, checks.replace(&digest, &sha256(&sidecar).unwrap())).unwrap();
        assert!(run()
            .unwrap_err()
            .contains("expected the orcharness package id"));
        fs::write(&sidecar, original).unwrap();
        fs::write(&sums, format!("{checks}{digest}  {name}\n")).unwrap();
        assert!(run().unwrap_err().contains("does not match SHA256SUMS"));
        assert_eq!(current(&home), "");
        assert_eq!(leftovers(&home), Vec::<String>::new());
        fs::write(&sums, checks).unwrap();
        // The public tag endpoint answers with one release instead of an array.
        fs::write(root.join("releases.json"), matching.to_string()).unwrap();
        run().unwrap();
        assert_eq!(current(&home), format!("{build}\n"));
    }

    fn installed_package(home: &Path, build: &str) {
        let folder = home.join("harness").join(build);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("harness.json"),
            json!({ "version": build, "rpcProtocol": orcharness_rpc::PROTOCOL_VERSION,
                    "launch": { "program": "bin/orcharness-kerneld" } })
            .to_string(),
        )
        .unwrap();
    }

    fn current(home: &Path) -> String {
        std::fs::read_to_string(home.join("harness/current")).unwrap_or_default()
    }

    fn leftovers(home: &Path) -> Vec<String> {
        std::fs::read_dir(home.join("harness"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with('.'))
            .collect()
    }

    #[test]
    fn standalone_updates_never_select_a_local_tag_or_replace_a_local_pointer() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let rpc = orcharness_rpc::PROTOCOL_VERSION;
        let source = list(
            dir.path(),
            &[publish(dir.path(), "v0.0.9", "0.0.9+0000009", rpc)],
        );
        let run = || update_from(&home, &source, TARGET, Channel::Stable, None);
        assert!(run().is_err());
        assert_eq!(current(&home), "");
        list(
            dir.path(),
            &[publish(dir.path(), "v0.6.8", "0.6.8+9a6a084", rpc)],
        );
        fs::write(home.join("harness/current"), "0.0.9+0000009\n").unwrap();
        assert!(run().unwrap_err().contains("ORCLI_HOME"));
        assert_eq!(current(&home), "0.0.9+0000009\n");
        fs::remove_file(home.join("harness/current")).unwrap();
        fs::create_dir_all(home.join("bin")).unwrap();
        let cli = home.join("bin/orcli");
        fs::write(&cli, "#!/bin/sh\necho 'orcli 0.0.9'\n").unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(run().unwrap_err().contains("ORCLI_HOME"));
        assert_eq!(current(&home), "");
        list(
            dir.path(),
            &[publish(dir.path(), "v0.0.10", "0.0.10+0000010", rpc)],
        );
        let error =
            update_from(&home, &source, TARGET, Channel::Stable, Some("0.0.10")).unwrap_err();
        assert!(
            error.contains("0.0.9") && error.contains("0.0.10"),
            "{error}"
        );
        assert_eq!(current(&home), "");
    }

    #[test]
    fn the_newest_release_of_our_protocol_is_installed_and_the_previous_one_kept() {
        let ours = orcharness_rpc::PROTOCOL_VERSION;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        installed_package(&home, "0.2.0+0000001");
        installed_package(&home, "0.3.0+0000002");
        std::fs::write(home.join("harness/current"), "0.3.0+0000002\n").unwrap();
        let source = list(
            dir.path(),
            &[
                publish(dir.path(), "v0.4.0", "0.4.0+0000004", ours + 1),
                publish(dir.path(), "v0.3.1", "0.3.1+0000003", ours),
                publish(dir.path(), "v0.3.0", "0.3.0+0000002", ours),
            ],
        );
        let said = update_from(&home, &source, TARGET, Channel::Stable, None).unwrap();
        assert!(
            said.contains("0.3.1+0000003") && said.contains("0.3.0+0000002"),
            "{said}"
        );
        assert_eq!(current(&home), "0.3.1+0000003\n");
        assert!(install::installed(&home)
            .unwrap()
            .program
            .ends_with("bin/orcharness-kerneld"));
        assert!(home.join("harness/0.3.0+0000002").is_dir());
        assert!(home.join("harness/0.2.0+0000001").is_dir());
        assert_eq!(leftovers(&home), Vec::<String>::new());

        let again = i18n::with(i18n::Lang::En, || {
            update_from(&home, &source, TARGET, Channel::Stable, None)
        })
        .unwrap();
        assert!(again.contains("already"), "{again}");
    }

    #[test]
    fn an_archive_that_does_not_match_its_sums_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        installed_package(&home, "0.3.0+0000002");
        std::fs::write(home.join("harness/current"), "0.3.0+0000002\n").unwrap();
        let release = publish(
            dir.path(),
            "v0.3.1",
            "0.3.1+0000003",
            orcharness_rpc::PROTOCOL_VERSION,
        );
        let archive = dir
            .path()
            .join(format!("v0.3.1/orcharness-kernel-{TARGET}.tar.gz"));
        let mut bytes = std::fs::read(&archive).unwrap();
        bytes.push(0);
        std::fs::write(&archive, bytes).unwrap();
        let source = list(dir.path(), &[release]);
        let error = i18n::with(i18n::Lang::En, || {
            update_from(&home, &source, TARGET, Channel::Stable, None)
        })
        .unwrap_err();
        assert!(error.contains("does not match SHA256SUMS"), "{error}");
        assert_eq!(current(&home), "0.3.0+0000002\n");
        assert!(!home.join("harness/0.3.1+0000003").exists());
        assert_eq!(leftovers(&home), Vec::<String>::new());
    }

    #[test]
    fn only_a_newer_protocol_published_asks_to_update_orcli() {
        let ours = orcharness_rpc::PROTOCOL_VERSION;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let source = list(
            dir.path(),
            &[publish(dir.path(), "v9.0.0", "9.0.0+0000009", ours + 1)],
        );
        let error = i18n::with(i18n::Lang::En, || {
            update_from(&home, &source, TARGET, Channel::Stable, None)
        })
        .unwrap_err();
        assert!(
            error.contains(&format!(
                "update orcli to a version of protocol {}",
                ours + 1
            )),
            "{error}"
        );
        assert_eq!(current(&home), "");
    }

    use crate::i18n;
}
