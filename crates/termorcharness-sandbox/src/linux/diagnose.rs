//! The wording of a refusal once a check has already failed: it never
//! decides one. A refusal says three things, in this order: what failed, as
//! the launcher saw it (the step and its errno); what was read, each fact with
//! its source and never as a conclusion; and the remedies those facts make
//! relevant, each introduced by its fact, from the narrowest to the broadest
//! ([`Breadth`], sorted by construction). Every input is a small file under
//! /proc or /sys, kept as text so that the tests replay recorded machines. A
//! read never waits and never takes more than [`READ_LIMIT`] bytes: where a
//! container put something else at one of these paths (a FIFO, a device), the
//! fact is "illisible" and the refusal still comes at once. A regular file on
//! a stalled filesystem (FUSE, network) can still make `open` or `read` wait,
//! so the whole reading runs on a thread of its own and is given
//! [`READ_TIMEOUT`]: past it the refusal goes out with what failed and the
//! mention that nothing could be read (the launcher after `unshare`, inside its
//! PID namespace where no thread can start, reads in place: [`Machine::read_here`]).
//! What that does not cover: the thread
//! left behind stays until its read returns (in the host, one at most, the
//! status being cached), and a thread held in I/O the kernel cannot interrupt
//! delays the exit of the launcher, whose normal path reads and writes
//! `/proc/self` without a bound anyway (`ns::enter`).

use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// More than any of the files read holds (`/proc/self/status` is under 2 KiB).
const READ_LIMIT: u64 = 16 * 1024;

/// How long the refusal waits for the diagnosis: procfs and sysfs answer in
/// microseconds, so this only ends a reading that would never return.
const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// The text of a regular file, without waiting: `O_NONBLOCK` opens a FIFO with
/// no writer at once, and anything but a regular file is left unread.
fn read_small(path: &str) -> Option<String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.file_type().is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(READ_LIMIT).read_to_string(&mut text).ok()?;
    Some(text)
}

/// The files the diagnosis reads; `None` when absent or unreadable.
#[derive(Debug, Default, Clone)]
pub(crate) struct Machine {
    /// `/proc/sys/kernel/osrelease`.
    pub release: Option<String>,
    /// `/sys/kernel/security/lsm`: the security modules active since boot.
    pub lsm: Option<String>,
    /// `/proc/sys/kernel/unprivileged_userns_clone` (Debian's patch).
    pub userns_clone: Option<String>,
    /// `/proc/sys/user/max_user_namespaces`.
    pub max_userns: Option<String>,
    /// `/proc/sys/kernel/apparmor_restrict_unprivileged_userns` (Ubuntu 23.10 and later).
    pub apparmor_restrict: Option<String>,
    /// `/proc/self/status`, for its `Seccomp:` line.
    pub status: Option<String>,
    /// The container marker seen: `/.dockerenv` (Docker) or `/run/.containerenv` (Podman).
    pub container: Option<&'static str>,
    /// This executable (`/proc/self/exe`), the launcher an AppArmor profile would name.
    pub exe: Option<String>,
    /// `/sys/kernel/security/apparmor` is there: a profile can be loaded from this machine
    /// (not from a container, nor without securityfs).
    pub apparmor_fs: bool,
    /// The AppArmor script found near this executable, for a command that works as shown.
    pub apparmor_script: Option<Script>,
    /// The reading did not end within [`READ_TIMEOUT`]: nothing above was read.
    pub timed_out: bool,
}

const CONTAINER_MARKERS: [&str; 2] = ["/.dockerenv", "/run/.containerenv"];

/// `scripts/linux-apparmor-profile.sh`, where this executable can find it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Script {
    /// A checkout built this executable: the script of `root`, for its `--dev` profile.
    Checkout { script: String, root: String },
    /// Shipped beside the executable or at the root of its package.
    Beside(String),
}

const SCRIPT: &str = "linux-apparmor-profile.sh";

impl Script {
    /// From `exe` up: its folder and its package (`<package>/bin/<exe>`) for a shipped
    /// script, then the checkout whose `target/<profile>` (or `target/<profile>/deps`) holds it.
    fn find(exe: &Path) -> Option<Self> {
        let text = |path: &Path| path.display().to_string();
        let above = || exe.ancestors().skip(1);
        if let Some(script) = above()
            .take(2)
            .map(|dir| dir.join(SCRIPT))
            .find(|path| path.is_file())
        {
            return Some(Self::Beside(text(&script)));
        }
        above().take(4).find_map(|root| {
            let script = root.join("scripts").join(SCRIPT);
            (script.is_file() && root.join("Cargo.toml").is_file()).then(|| Self::Checkout {
                script: text(&script),
                root: text(root),
            })
        })
    }
}

/// `text` as one word for a POSIX shell, whatever it holds (an apostrophe included).
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

impl Machine {
    /// [`Self::read_now`] within [`READ_TIMEOUT`], on a thread left behind if it
    /// never returns: the caller gets its refusal either way.
    pub(crate) fn read() -> Self {
        Self::read_within(READ_TIMEOUT, Self::read_now)
    }

    /// [`Self::read_now`] in this thread, unbounded: only for the launcher once it has
    /// entered its PID namespace (`unshare(CLONE_NEWPID)`), where no thread can start
    /// (`EINVAL`) and where the refusals at `setgroups` and `uid_map` (the AppArmor
    /// restriction's included) come from. Its normal path reads `/proc/self` unbounded too.
    pub(crate) fn read_here() -> Self {
        Self::read_now()
    }

    fn read_within(
        timeout: std::time::Duration,
        read: impl FnOnce() -> Self + Send + 'static,
    ) -> Self {
        let unread = Self {
            timed_out: true,
            ..Self::default()
        };
        let (done, wait) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("sandbox-diagnosis".into())
            .spawn(move || {
                let _ = done.send(read());
            });
        match spawned {
            Ok(_) => wait.recv_timeout(timeout).unwrap_or(unread),
            Err(_) => unread,
        }
    }

    fn read_now() -> Self {
        let read = read_small;
        let exe = std::env::current_exe().ok();
        Self {
            release: read("/proc/sys/kernel/osrelease"),
            lsm: read("/sys/kernel/security/lsm"),
            userns_clone: read("/proc/sys/kernel/unprivileged_userns_clone"),
            max_userns: read("/proc/sys/user/max_user_namespaces"),
            apparmor_restrict: read("/proc/sys/kernel/apparmor_restrict_unprivileged_userns"),
            status: read("/proc/self/status"),
            container: CONTAINER_MARKERS
                .into_iter()
                .find(|marker| Path::new(marker).exists()),
            exe: exe.as_ref().map(|path| path.display().to_string()),
            apparmor_fs: Path::new("/sys/kernel/security/apparmor").is_dir(),
            apparmor_script: exe.as_deref().and_then(Script::find),
            timed_out: false,
        }
    }

    /// The launcher to name in a remedy: this executable when it could be read.
    pub(crate) fn launcher(&self) -> &str {
        self.exe.as_deref().unwrap_or("termorcharness")
    }

    fn release(&self) -> Option<&str> {
        self.release.as_deref().map(str::trim)
    }

    /// `major.minor` of the release, `6.8.0-45-generic` giving `(6, 8)`.
    fn version(&self) -> Option<(u32, u32)> {
        let mut parts = self.release()?.split(['.', '-']);
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        Some((major, minor))
    }

    /// WSL1 reports a fake kernel ending in `-Microsoft`; WSL2 a real one
    /// with `microsoft-standard` in lower case.
    fn wsl1(&self) -> bool {
        self.release().is_some_and(|r| r.contains("-Microsoft"))
    }

    fn wsl2(&self) -> bool {
        !self.wsl1()
            && self
                .release()
                .is_some_and(|r| r.to_ascii_lowercase().contains("microsoft"))
    }

    /// The `Seccomp:` mode of this process (2: a filter is active).
    fn seccomp(&self) -> Option<&str> {
        self.status
            .as_deref()?
            .lines()
            .find_map(|line| line.strip_prefix("Seccomp:").map(str::trim))
    }

    fn filtered(&self) -> bool {
        self.seccomp() == Some("2")
    }

    /// The modules of the active list, `None` when it could not be read.
    fn lsm_list(&self) -> Option<Vec<&str>> {
        let lsm = self.lsm.as_deref()?.trim();
        Some(
            lsm.split(',')
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .collect(),
        )
    }

    fn sysctl(value: &Option<String>) -> Option<&str> {
        value.as_deref().map(str::trim)
    }

    /// What was read, as facts with their source, never as conclusions. A
    /// sysctl absent from this kernel is left out.
    fn facts(&self) -> String {
        if self.timed_out {
            return format!(
                "rien : la lecture de /proc et /sys n'a pas répondu en {} s",
                READ_TIMEOUT.as_secs()
            );
        }
        let unreadable = "illisible";
        let mut facts = vec![
            format!(
                "noyau (osrelease) : {}",
                self.release().unwrap_or(unreadable)
            ),
            format!(
                "lsm (/sys/kernel/security/lsm) : {}",
                self.lsm_list()
                    .map_or(unreadable.to_owned(), |list| list.join(","))
            ),
        ];
        for (name, value) in [
            ("kernel.unprivileged_userns_clone", &self.userns_clone),
            ("user.max_user_namespaces", &self.max_userns),
            (
                "kernel.apparmor_restrict_unprivileged_userns",
                &self.apparmor_restrict,
            ),
        ] {
            if let Some(value) = Self::sysctl(value) {
                facts.push(format!("{name} = {value}"));
            }
        }
        facts.push(format!(
            "Seccomp (/proc/self/status) : {}",
            self.seccomp().unwrap_or(unreadable)
        ));
        if let Some(marker) = self.container {
            facts.push(format!("marqueur de conteneur : {marker}"));
        }
        if self.wsl1() {
            facts.push("WSL1 (osrelease finit par -Microsoft)".to_owned());
        } else if self.wsl2() {
            facts.push("WSL2 (osrelease contient microsoft)".to_owned());
        }
        facts.join(" ; ")
    }
}

/// How much a remedy changes, the order remedies are given in: first what is
/// scoped to this program, then a machine-wide setting that enables a feature,
/// then a newer kernel, last what turns a protection off whole: for this
/// container only, then for the whole machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Breadth {
    Program,
    MachineSetting,
    Kernel,
    ProtectionOffHere,
    ProtectionOffMachine,
}

struct Remedy {
    breadth: Breadth,
    /// Opens with the fact that makes it relevant.
    text: String,
}

fn remedy(breadth: Breadth, text: impl Into<String>) -> Remedy {
    Remedy {
        breadth,
        text: text.into(),
    }
}

/// The launcher's system calls a seccomp profile must allow for the namespaces:
/// `unshare` with these flags, then `mount` (tmpfs, binds, read-only remounts, /proc).
const NAMESPACE_CALLS: &str = "unshare (CLONE_NEWUSER, CLONE_NEWNS, CLONE_NEWPID) et mount";
/// The three Landlock system calls.
const LANDLOCK_CALLS: &str = "landlock_create_ruleset, landlock_add_rule et landlock_restrict_self";

/// The mount API by descriptor the launcher binds the worktree's `.git` with.
const MOUNT_API_CALLS: &str = "open_tree, mount_setattr et move_mount";

/// A seccomp filter is active: allowing the named calls, scoped to this
/// program; in a container, the whole-profile switch last.
fn seccomp_remedies(machine: &Machine, calls: &str, remedies: &mut Vec<Remedy>) {
    if !machine.filtered() {
        return;
    }
    let scoped = if machine.container.is_some() {
        "un profil dérivé de celui du conteneur, --security-opt seccomp=<profil.json>"
    } else {
        "sous systemd, RestrictNamespaces= et SystemCallFilter= du service"
    };
    remedies.push(remedy(
        Breadth::Program,
        format!("un filtre seccomp est actif (Seccomp: 2) : s'il refuse {calls}, les autoriser ({scoped})"),
    ));
    if machine.container.is_some() {
        remedies.push(remedy(
            Breadth::ProtectionOffHere,
            "un filtre seccomp est actif dans ce conteneur : en dernier recours seulement, \
             --security-opt seccomp=unconfined (la recette de nos tests), jamais --privileged",
        ));
    }
}

/// A newer kernel, only when the ABI found is below the one needed or the
/// release read is older than 6.7.
fn kernel_remedy(machine: &Machine, abi_too_low: Option<i32>, remedies: &mut Vec<Remedy>) {
    let old = machine.version().filter(|version| *version < (6, 7));
    let because = match (abi_too_low, old) {
        (Some(abi), _) => format!("Landlock ABI {abi}"),
        (None, Some((major, minor))) => format!("noyau {major}.{minor}, antérieur à 6.7"),
        (None, None) => return,
    };
    let how = if machine.wsl2() {
        "un noyau WSL2 6.7 ou plus récent (une version de WSL qui le livre, ou `kernel=` dans \
         .wslconfig)"
    } else {
        "un noyau 6.7 ou plus récent"
    };
    remedies.push(remedy(Breadth::Kernel, format!("{because} : {how}")));
}

/// `failed. Lu : facts. À faire, du plus ciblé au plus large : remedies.`
fn render(failed: String, machine: &Machine, mut remedies: Vec<Remedy>) -> String {
    // Stable: remedies of the same breadth keep the order they were found in.
    remedies.sort_by_key(|remedy| remedy.breadth);
    let advice = if remedies.is_empty() {
        "Aucune de ces lectures n'explique cet échec".to_owned()
    } else {
        let list: Vec<String> = remedies
            .iter()
            .enumerate()
            .map(|(index, remedy)| format!("{}) {}", index + 1, remedy.text))
            .collect();
        format!(
            "À faire, du plus ciblé au plus large : {}",
            list.join(" ; ")
        )
    };
    format!("{failed}. Lu : {}. {advice}", machine.facts())
}

const WSL1: &str = "WSL1 : passer la distribution en WSL2 (`wsl --set-version <distribution> 2`), \
    WSL1 n'ayant ni Landlock ni espaces de noms";

/// The refusal for the kernel's answer to the Landlock version query, or
/// `None` when it is enough. `machine` is read only for a refusal.
pub(crate) fn landlock_refusal(
    abi: &io::Result<i32>,
    min_abi: i32,
    machine: impl FnOnce() -> Machine,
) -> Option<String> {
    if matches!(abi, Ok(abi) if *abi >= min_abi) {
        return None;
    }
    let machine = machine();
    let mut remedies = Vec::new();
    let failed = match abi {
        Ok(abi) => format!(
            "Linux : Landlock ABI {abi}, il faut l'ABI {min_abi} pour couper le TCP du kernel et \
             limiter celui des moteurs"
        ),
        Err(error) => format!("Linux : requête de version Landlock : {error}"),
    };
    if machine.wsl1() {
        remedies.push(remedy(Breadth::Kernel, WSL1));
    }
    if abi.is_err() {
        let wsl = if machine.wsl2() {
            " ; sous WSL2, `kernelCommandLine` dans .wslconfig"
        } else {
            ""
        };
        let enable = format!(
            "l'activer (`landlock` dans `lsm=` de la ligne de commande du noyau{wsl}) s'il est \
             compilé dans ce noyau (CONFIG_SECURITY_LANDLOCK, /boot/config-<version>), sinon un \
             noyau qui l'a"
        );
        match machine.lsm_list() {
            Some(list) if !list.contains(&"landlock") => remedies.push(remedy(
                Breadth::MachineSetting,
                format!("Landlock n'est pas dans la liste active : {enable}"),
            )),
            // Listed: active, nothing to enable.
            Some(_) => {}
            None => remedies.push(remedy(
                Breadth::MachineSetting,
                format!(
                    "liste lsm illisible : y chercher `landlock` (sur l'hôte pour un conteneur) ; \
                     s'il manque, {enable}"
                ),
            )),
        }
        seccomp_remedies(&machine, LANDLOCK_CALLS, &mut remedies);
    }
    let too_low = abi.as_ref().ok().copied();
    kernel_remedy(&machine, too_low, &mut remedies);
    Some(render(failed, &machine, remedies))
}

/// The step of [`super::ns::enter`] that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Unshare,
    Setgroups,
    UidMap,
    GidMap,
    PrivateMounts,
}

impl Step {
    fn what(self) -> &'static str {
        match self {
            Step::Unshare => "espace de noms utilisateur refusé",
            Step::Setgroups => "/proc/self/setgroups",
            Step::UidMap => "/proc/self/uid_map",
            Step::GidMap => "/proc/self/gid_map",
            Step::PrivateMounts => "espace de noms de montage",
        }
    }
}

/// Ends a refusal that the AppArmor user namespace restriction explains on its own:
/// a stable marker for a client (termorcli's `doctor`) that names the AppArmor remedy,
/// never inferred from the rest of the text.
pub(crate) const APPARMOR_USERNS_MARKER: &str = "[apparmor-userns]";

/// The refusal of a user namespace. A remedy is listed only when the failed
/// step is one it can explain. `launcher` is the executable an AppArmor
/// profile would have to name.
pub(crate) fn userns_refusal(
    step: Step,
    error: &io::Error,
    machine: &Machine,
    launcher: &str,
) -> String {
    let mut remedies = Vec::new();
    if machine.wsl1() {
        remedies.push(remedy(Breadth::Kernel, WSL1));
    }
    // These sysctls refuse the creation itself, never a later step.
    if step == Step::Unshare {
        if Machine::sysctl(&machine.userns_clone) == Some("0") {
            remedies.push(remedy(
                Breadth::MachineSetting,
                "kernel.unprivileged_userns_clone = 0 : `sudo sysctl -w \
                 kernel.unprivileged_userns_clone=1`, gardé dans /etc/sysctl.d",
            ));
        }
        if Machine::sysctl(&machine.max_userns) == Some("0") {
            remedies.push(remedy(
                Breadth::MachineSetting,
                "user.max_user_namespaces = 0 : une valeur positive (`sudo sysctl -w \
                 user.max_user_namespaces=15000`), gardée dans /etc/sysctl.d",
            ));
        }
    }
    // The restriction may refuse the creation or leave a namespace without rights.
    if Machine::sysctl(&machine.apparmor_restrict) == Some("1") {
        remedies.push(remedy(
            Breadth::Program,
            apparmor_profile(machine, launcher),
        ));
        // Turns the restriction off for every program of the machine: last of all.
        remedies.push(remedy(
            Breadth::ProtectionOffMachine,
            "kernel.apparmor_restrict_unprivileged_userns = 1 : en dernier recours, ce sysctl à 0, \
             ce qui lève la restriction pour toute la machine",
        ));
    }
    // A filter can refuse unshare or mount, not the writes to /proc/self.
    if matches!(step, Step::Unshare | Step::PrivateMounts) {
        seccomp_remedies(machine, NAMESPACE_CALLS, &mut remedies);
    }
    let mut text = render(format!("{} : {error}", step.what()), machine, remedies);
    // Under the restriction, an unconfined program gets a namespace without rights:
    // writing its maps is refused (EPERM), which no seccomp filter does.
    if Machine::sysctl(&machine.apparmor_restrict) == Some("1")
        && matches!(step, Step::Setgroups | Step::UidMap | Step::GidMap)
        && matches!(error.raw_os_error(), Some(libc::EPERM | libc::EACCES))
    {
        text.push(' ');
        text.push_str(APPARMOR_USERNS_MARKER);
    }
    text
}

/// The AppArmor remedy for `launcher`: a command only where it can work as shown.
fn apparmor_profile(machine: &Machine, launcher: &str) -> String {
    const OPENING: &str = "kernel.apparmor_restrict_unprivileged_userns = 1 : ";
    if machine.container.is_some() || !machine.apparmor_fs {
        return format!(
            "{OPENING}AppArmor n'est pas visible ici (conteneur ou securityfs absent) : aucun \
             profil ne peut être chargé depuis cette machine. Ce remède vaut pour un harness \
             lancé sur l'hôte seulement (docs/agents/linux.md de termorcharness)"
        );
    }
    match &machine.apparmor_script {
        Some(Script::Checkout { script, root }) => format!(
            "{OPENING}sur une machine de développement seulement, un profil AppArmor qui accorde \
             `userns,` aux binaires compilés de ce dépôt (des dossiers que ton compte peut \
             modifier : la restriction est affaiblie pour eux), chargé avec sudo : `{} --dev {}`",
            quoted(script),
            quoted(root)
        ),
        Some(Script::Beside(script)) => format!(
            "{OPENING}un profil AppArmor qui accorde `userns,` au lanceur {launcher} seul, s'il \
             appartient à root dans des dossiers de root, chargé avec sudo : `{} --path {}`",
            quoted(script),
            quoted(launcher)
        ),
        None => format!(
            "{OPENING}un profil AppArmor qui accorde `userns,` au lanceur {launcher} seul, \
             installé dans un dossier de root : celui que charge l'installateur de l'application \
             (termorcli : scripts/install.sh), sinon scripts/linux-apparmor-profile.sh du dépôt \
             termorcharness (--path)"
        ),
    }
}

/// The refusal of the bind by descriptor (`ns::bind`), tried once by the probe on a
/// folder of its own: without it no `.git` could be held, so no kernel would start
/// in a worktree that has one.
pub(crate) fn mount_api_refusal(error: &io::Error, machine: &Machine) -> String {
    let mut remedies = Vec::new();
    seccomp_remedies(machine, MOUNT_API_CALLS, &mut remedies);
    kernel_remedy(machine, None, &mut remedies);
    render(
        format!(
            "montage par descripteur ({MOUNT_API_CALLS}), qui protège le .git du worktree : {error}"
        ),
        machine,
        remedies,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAUNCHER: &str = "/opt/termorcharness/termorcharness";

    /// A machine as its files say, with the `Seccomp:` mode given.
    fn machine(release: &str, seccomp: u8) -> Machine {
        Machine {
            release: Some(format!("{release}\n")),
            status: Some(format!(
                "Name:\ttermorcharness\nNoNewPrivs:\t0\nSeccomp:\t{seccomp}\nSeccomp_filters:\t{}\n",
                u8::from(seccomp == 2)
            )),
            ..Machine::default()
        }
    }

    fn errno(code: i32) -> io::Error {
        io::Error::from_raw_os_error(code)
    }

    fn landlock(abi: io::Result<i32>, machine: Machine) -> String {
        landlock_refusal(&abi, 4, || machine).unwrap_or_default()
    }

    fn userns(step: Step, code: i32, machine: &Machine) -> String {
        userns_refusal(step, &errno(code), machine, LAUNCHER)
    }

    /// The remedies of a refusal, in order, cut at their numbers `1) `, `2) `…
    fn remedies(text: &str) -> Vec<String> {
        let Some((_, mut rest)) = text.split_once("À faire, du plus ciblé au plus large : 1) ")
        else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let mut next = 2;
        while let Some((remedy, tail)) = rest.split_once(&format!(" ; {next}) ")) {
            found.push(remedy.to_owned());
            rest = tail;
            next += 1;
        }
        found.push(rest.to_owned());
        found
    }

    /// Each remedy opens with one of `openings`, in that order.
    #[track_caller]
    fn assert_remedies(text: &str, openings: &[&str]) {
        let found = remedies(text);
        assert_eq!(found.len(), openings.len(), "{text}");
        for (remedy, opening) in found.iter().zip(openings) {
            assert!(remedy.starts_with(opening), "{opening:?} expected:\n{text}");
        }
    }

    #[test]
    fn enough_landlock_reads_nothing() {
        let unread = || -> Machine { panic!("read for nothing") };
        assert!(landlock_refusal(&Ok(4), 4, unread).is_none());
        assert!(landlock_refusal(&Ok(10), 4, unread).is_none());
    }

    /// A reading that never returns leaves the refusal with nothing read, at the
    /// timeout; one that returns in time is kept.
    #[test]
    fn a_reading_that_never_returns_does_not_hold_the_refusal() {
        let started = std::time::Instant::now();
        let stuck = Machine::read_within(std::time::Duration::from_millis(50), || {
            std::thread::sleep(std::time::Duration::from_secs(30));
            Machine::default()
        });
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(stuck.timed_out);
        assert!(
            stuck.facts().starts_with("rien : la lecture"),
            "{}",
            stuck.facts()
        );
        let text = userns(Step::Unshare, libc::EPERM, &stuck);
        assert!(
            text.starts_with("espace de noms utilisateur refusé : "),
            "{text}"
        );
        let read = Machine::read_within(std::time::Duration::from_secs(5), || machine("6.8.0", 0));
        assert!(!read.timed_out);
        assert_eq!(read.release(), Some("6.8.0"));
        assert!(!Machine::read().timed_out);
    }

    /// The launcher's case: after `unshare(CLONE_NEWPID)` no thread can start (the
    /// bounded reading gives nothing there), and `read_here`, which `ns::enter` uses
    /// after that step, still reads the machine.
    #[test]
    fn a_launcher_inside_its_pid_namespace_still_reads_the_machine() {
        // SAFETY: the child only calls unshare, reads files and exits with _exit.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork");
        if pid == 0 {
            let code = unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWPID) };
            let code = match code {
                0 if !Machine::read().timed_out => 2,
                0 if Machine::read_here().timed_out => 1,
                0 => 0,
                _ => 77,
            };
            unsafe { libc::_exit(code) };
        }
        let mut status = 0;
        // SAFETY: waits for the child forked above.
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(waited, pid, "waitpid: {}", io::Error::last_os_error());
        assert!(
            libc::WIFEXITED(status),
            "the child did not exit normally (status {status:#x})"
        );
        match libc::WEXITSTATUS(status) {
            77 => crate::testing::skip("unshare(CLONE_NEWUSER | CLONE_NEWPID) refusé ici"),
            2 => panic!("a thread started inside the PID namespace: read_here is not needed"),
            code => assert_eq!(code, 0, "read_here read nothing inside the PID namespace"),
        }
    }

    /// A FIFO, a directory or a device where a kernel file is expected is left
    /// unread at once; a long file is cut at the limit.
    #[test]
    fn a_read_never_waits_and_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("fifo");
        let path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        // No writer: a blocking open would wait for one.
        assert_eq!(read_small(fifo.to_str().unwrap()), None);
        assert_eq!(read_small(dir.path().to_str().unwrap()), None);
        assert_eq!(read_small("/dev/zero"), None);
        assert_eq!(read_small("/nonexistent/termorcharness"), None);
        let long = dir.path().join("long");
        std::fs::write(&long, "a".repeat(READ_LIMIT as usize + 100)).unwrap();
        assert_eq!(
            read_small(long.to_str().unwrap()).map(|text| text.len()),
            Some(READ_LIMIT as usize)
        );
        assert!(read_small("/proc/sys/kernel/osrelease").is_some());
    }

    /// A container whose seccomp profile returns ENOSYS for the mount API: what
    /// failed names the three calls, then a profile allowing them, the whole-profile
    /// switch last. Without a filter or an old kernel, no reading explains it.
    #[test]
    fn a_mount_api_refused_by_seccomp_names_its_three_calls_first() {
        let mut docker = machine("6.12.0", 2);
        docker.container = Some("/.dockerenv");
        let text = mount_api_refusal(&errno(libc::ENOSYS), &docker);
        assert!(
            text.starts_with(
                "montage par descripteur (open_tree, mount_setattr et move_mount), qui protège le \
                 .git du worktree : "
            ),
            "{text}"
        );
        assert!(text.contains("Seccomp (/proc/self/status) : 2"), "{text}");
        assert_remedies(
            &text,
            &[
                "un filtre seccomp est actif (Seccomp: 2) : s'il refuse open_tree, mount_setattr et \
                 move_mount, les autoriser (un profil dérivé",
                "un filtre seccomp est actif dans ce conteneur : en dernier recours",
            ],
        );
        let plain = mount_api_refusal(&errno(libc::ENOSYS), &machine("6.12.0", 0));
        assert!(
            plain.ends_with("Aucune de ces lectures n'explique cet échec"),
            "{plain}"
        );
        let old = mount_api_refusal(&errno(libc::ENOSYS), &machine("5.4.0", 0));
        assert_remedies(&old, &["noyau 5.4, antérieur à 6.7"]);
    }

    #[test]
    fn the_breadth_order_holds_by_construction() {
        assert!(Breadth::Program < Breadth::MachineSetting);
        assert!(Breadth::MachineSetting < Breadth::Kernel);
        assert!(Breadth::Kernel < Breadth::ProtectionOffHere);
        assert!(Breadth::ProtectionOffHere < Breadth::ProtectionOffMachine);
    }

    #[test]
    fn debian_12_reads_an_old_kernel_and_is_told_a_newer_one() {
        let mut debian = machine("6.1.0-28-amd64", 0);
        debian.lsm = Some("lockdown,capability,landlock,yama,apparmor\n".into());
        debian.userns_clone = Some("1\n".into());
        let text = landlock(Ok(2), debian);
        assert!(
            text.starts_with("Linux : Landlock ABI 2, il faut l'ABI 4"),
            "{text}"
        );
        assert!(
            text.contains("noyau (osrelease) : 6.1.0-28-amd64"),
            "{text}"
        );
        assert!(
            text.contains("kernel.unprivileged_userns_clone = 1"),
            "{text}"
        );
        assert!(text.contains("Seccomp (/proc/self/status) : 0"), "{text}");
        assert_remedies(&text, &["Landlock ABI 2 : un noyau 6.7 ou plus récent"]);
    }

    #[test]
    fn rhel_9_without_landlock_in_its_list_is_told_to_enable_it_or_change_kernel() {
        let mut rhel = machine("5.14.0-427.13.1.el9_4.x86_64", 0);
        rhel.lsm = Some("lockdown,capability,yama,selinux,bpf\n".into());
        let text = landlock(Err(errno(libc::ENOSYS)), rhel);
        assert!(
            text.starts_with("Linux : requête de version Landlock : "),
            "{text}"
        );
        assert!(
            text.contains("lsm (/sys/kernel/security/lsm) : lockdown,capability,yama,selinux,bpf"),
            "{text}"
        );
        assert!(!text.contains("sans Landlock"), "{text}");
        assert_remedies(
            &text,
            &[
                "Landlock n'est pas dans la liste active : l'activer",
                "noyau 5.14, antérieur à 6.7",
            ],
        );
    }

    #[test]
    fn ubuntu_22_04_ga_is_told_a_newer_kernel() {
        let mut jammy = machine("5.15.0-91-generic", 0);
        jammy.lsm = Some("lockdown,capability,landlock,yama,apparmor\n".into());
        let text = landlock(Ok(1), jammy);
        assert_remedies(&text, &["Landlock ABI 1 : un noyau 6.7"]);
    }

    #[test]
    fn wsl_is_read_and_told_its_own_remedy() {
        let wsl1 = landlock(
            Err(errno(libc::EINVAL)),
            machine("4.4.0-19041-Microsoft", 0),
        );
        assert!(
            wsl1.contains("WSL1 (osrelease finit par -Microsoft)"),
            "{wsl1}"
        );
        assert_remedies(
            &wsl1,
            &[
                "liste lsm illisible",
                "WSL1 : passer la distribution",
                "noyau 4.4",
            ],
        );
        let wsl2 = landlock(Ok(3), machine("6.6.87.2-microsoft-standard-WSL2", 0));
        assert!(
            wsl2.contains("WSL2 (osrelease contient microsoft)"),
            "{wsl2}"
        );
        assert_remedies(&wsl2, &["Landlock ABI 3 : un noyau WSL2 6.7"]);
        // A recent WSL2 with Landlock off: how to enable it, no newer kernel.
        let mut recent = machine("6.18.3.1-microsoft-standard-WSL2", 0);
        recent.lsm = Some("capability,yama\n".into());
        let off = landlock(Err(errno(libc::EOPNOTSUPP)), recent);
        assert!(off.contains("kernelCommandLine"), "{off}");
        assert_remedies(&off, &["Landlock n'est pas dans la liste active"]);
        let refused = userns(
            Step::Unshare,
            libc::EINVAL,
            &machine("4.4.0-22621-Microsoft", 0),
        );
        assert_remedies(&refused, &["WSL1 : passer la distribution"]);
    }

    /// Review case: a list without landlock under a filter gives both remedies,
    /// the filter's first, and never "kernel without Landlock".
    #[test]
    fn a_list_without_landlock_under_a_filter_keeps_the_filter_remedy() {
        let mut docker = machine("6.8.0-45-generic", 2);
        docker.container = Some("/.dockerenv");
        docker.lsm = Some("lockdown,capability,yama,apparmor\n".into());
        let text = landlock(Err(errno(libc::ENOSYS)), docker.clone());
        assert!(
            text.contains("marqueur de conteneur : /.dockerenv"),
            "{text}"
        );
        assert_remedies(
            &text,
            &[
                "un filtre seccomp est actif (Seccomp: 2) : s'il refuse landlock_create_ruleset",
                "Landlock n'est pas dans la liste active",
                "un filtre seccomp est actif dans ce conteneur : en dernier recours seulement",
            ],
        );
        // Listed: nothing to enable, the filter is left.
        docker.lsm = Some("lockdown,capability,landlock,yama,apparmor\n".into());
        let listed = landlock(Err(errno(libc::ENOSYS)), docker.clone());
        assert_remedies(
            &listed,
            &[
                "un filtre seccomp est actif (Seccomp: 2)",
                "un filtre seccomp est actif dans ce conteneur",
            ],
        );
        // Unreadable (securityfs not mounted): where to look.
        docker.lsm = None;
        let unread = landlock(Err(errno(libc::ENOSYS)), docker);
        assert!(
            unread.contains("lsm (/sys/kernel/security/lsm) : illisible"),
            "{unread}"
        );
        assert_remedies(
            &unread,
            &[
                "un filtre seccomp est actif (Seccomp: 2)",
                "liste lsm illisible",
                "un filtre seccomp est actif dans ce conteneur",
            ],
        );
    }

    /// Review case: a systemd filter outside a container, ENOSYS: the unit's
    /// setting, never the container switch.
    #[test]
    fn a_systemd_filter_outside_a_container_is_told_its_unit_setting() {
        let mut service = machine("6.12.0-amd64", 2);
        service.lsm = Some("lockdown,capability,landlock,yama,apparmor\n".into());
        let text = landlock(Err(errno(libc::ENOSYS)), service);
        assert!(!text.contains("seccomp=unconfined"), "{text}");
        assert!(!text.contains("marqueur de conteneur"), "{text}");
        assert_remedies(&text, &["un filtre seccomp est actif (Seccomp: 2)"]);
        assert!(text.contains("SystemCallFilter="), "{text}");
    }

    /// Review case: a privileged launcher passes unshare despite the sysctl
    /// and fails writing uid_map: the sysctl explains nothing there.
    #[test]
    fn a_sysctl_that_refuses_creation_is_not_given_for_a_later_step() {
        let mut debian = machine("6.12.12-amd64", 0);
        debian.userns_clone = Some("0\n".into());
        let later = userns(Step::UidMap, libc::EPERM, &debian);
        assert!(later.starts_with("/proc/self/uid_map : "), "{later}");
        assert!(
            later.contains("kernel.unprivileged_userns_clone = 0"),
            "{later}"
        );
        assert!(
            later.ends_with("Aucune de ces lectures n'explique cet échec"),
            "{later}"
        );
        let creation = userns(Step::Unshare, libc::EPERM, &debian);
        assert_remedies(
            &creation,
            &["kernel.unprivileged_userns_clone = 0 : `sudo sysctl -w"],
        );
        let mut limited = machine("6.12.0-55.el10.x86_64", 0);
        limited.max_userns = Some("0\n".into());
        let max = userns(Step::Unshare, libc::ENOSPC, &limited);
        assert_remedies(&max, &["user.max_user_namespaces = 0"]);
    }

    /// Several apply together: the program-scoped remedies (AppArmor profile,
    /// seccomp profile) first, then what turns a protection off: the
    /// container's seccomp profile, and last the restriction of the whole machine.
    #[test]
    fn a_filtered_container_with_the_apparmor_restriction_orders_by_breadth() {
        let mut both = machine("6.8.0-45-generic", 2);
        both.container = Some("/.dockerenv");
        both.userns_clone = Some("1\n".into());
        both.apparmor_restrict = Some("1\n".into());
        let text = userns(Step::Unshare, libc::EPERM, &both);
        assert!(
            text.starts_with("espace de noms utilisateur refusé : "),
            "{text}"
        );
        assert_remedies(
            &text,
            &[
                "kernel.apparmor_restrict_unprivileged_userns = 1 : AppArmor n'est pas visible ici (conteneur ou securityfs absent) : aucun profil ne peut être chargé depuis cette machine. Ce remède vaut pour un harness lancé sur l'hôte seulement",
                "un filtre seccomp est actif (Seccomp: 2) : s'il refuse unshare (CLONE_NEWUSER, CLONE_NEWNS, CLONE_NEWPID) et mount",
                "un filtre seccomp est actif dans ce conteneur : en dernier recours seulement",
                "kernel.apparmor_restrict_unprivileged_userns = 1 : en dernier recours, ce sysctl à 0",
            ],
        );
        // A refused unshare may come from the seccomp filter: no marker for a client.
        assert!(!text.contains(APPARMOR_USERNS_MARKER), "{text}");
        // Ubuntu 24.04 outside a container, failing at uid_map: AppArmor only.
        let mut noble = both.clone();
        noble.container = None;
        noble.apparmor_fs = true;
        noble.status = machine("", 0).status;
        let text = userns(Step::UidMap, libc::EPERM, &noble);
        assert_remedies(
            &text,
            &[
                "kernel.apparmor_restrict_unprivileged_userns = 1 : un profil",
                "kernel.apparmor_restrict_unprivileged_userns = 1 : en dernier recours",
            ],
        );
        // Refused at the maps under the restriction: the AppArmor case, marked for a client.
        assert!(text.ends_with(APPARMOR_USERNS_MARKER), "{text}");
        assert!(userns(Step::Setgroups, libc::EPERM, &noble).ends_with(APPARMOR_USERNS_MARKER));
        // Neither another error at that step nor the same refusal without the restriction.
        assert!(!userns(Step::UidMap, libc::EINVAL, &noble).contains(APPARMOR_USERNS_MARKER));
        let mut open = noble.clone();
        open.apparmor_restrict = Some("0\n".into());
        assert!(!userns(Step::UidMap, libc::EPERM, &open).contains(APPARMOR_USERNS_MARKER));
    }

    /// The AppArmor command names the script by an absolute path, quoted for any path,
    /// and only where it can work: never from a container, `--dev` for a checkout.
    #[test]
    fn the_apparmor_remedy_gives_a_command_that_works_as_shown() {
        let mut noble = machine("6.8.0-45-generic", 0);
        noble.apparmor_restrict = Some("1\n".into());
        noble.apparmor_fs = true;
        let first = |machine: &Machine, launcher: &str| {
            remedies(&userns_refusal(
                Step::UidMap,
                &errno(libc::EPERM),
                machine,
                launcher,
            ))[0]
                .clone()
        };
        let launcher = "/usr/local/lib/l'app/bin/termorcharnessd";
        noble.apparmor_script = Some(Script::Beside(
            "/usr/local/lib/l'app/linux-apparmor-profile.sh".into(),
        ));
        assert!(
            first(&noble, launcher).ends_with(
                "`'/usr/local/lib/l'\\''app/linux-apparmor-profile.sh' --path \
                 '/usr/local/lib/l'\\''app/bin/termorcharnessd'`"
            ),
            "{}",
            first(&noble, launcher)
        );
        noble.apparmor_script = Some(Script::Checkout {
            script: "/home/u/src/termorcharness/scripts/linux-apparmor-profile.sh".into(),
            root: "/home/u/src/termorcharness".into(),
        });
        let dev = first(
            &noble,
            "/home/u/src/termorcharness/target/debug/termorcharnessd",
        );
        assert!(
            dev.contains("sur une machine de développement seulement"),
            "{dev}"
        );
        assert!(
            dev.ends_with(
                "`'/home/u/src/termorcharness/scripts/linux-apparmor-profile.sh' --dev \
                 '/home/u/src/termorcharness'`"
            ),
            "{dev}"
        );
        // No script found: no command, the installer or the repository's script named.
        noble.apparmor_script = None;
        let none = first(&noble, LAUNCHER);
        assert!(!none.contains("`'"), "{none}");
        assert!(none.contains("termorcli : scripts/install.sh"), "{none}");
        // The sysctl is readable but AppArmor is not (securityfs hidden): no command at all.
        noble.apparmor_fs = false;
        noble.apparmor_script = Some(Script::Beside("/opt/x/linux-apparmor-profile.sh".into()));
        assert!(first(&noble, LAUNCHER)
            .contains("aucun profil ne peut être chargé depuis cette machine"));
    }

    #[test]
    fn the_script_is_found_beside_the_executable_or_in_its_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        std::fs::create_dir_all(root.join("target/debug/deps")).unwrap();
        std::fs::write(root.join("scripts").join(SCRIPT), "").unwrap();
        std::fs::write(root.join("Cargo.toml"), "").unwrap();
        let checkout = Some(Script::Checkout {
            script: root.join("scripts").join(SCRIPT).display().to_string(),
            root: root.display().to_string(),
        });
        assert_eq!(
            Script::find(&root.join("target/debug/termorcharnessd")),
            checkout
        );
        assert_eq!(
            Script::find(&root.join("target/debug/deps/test-1a2b")),
            checkout
        );
        let package = root.join("package");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join(SCRIPT), "").unwrap();
        assert_eq!(
            Script::find(&package.join("bin/termorcharnessd")),
            Some(Script::Beside(package.join(SCRIPT).display().to_string()))
        );
        assert_eq!(
            Script::find(Path::new("/nowhere/bin/termorcharnessd")),
            None
        );
    }

    #[test]
    fn an_unrelated_filter_is_one_remedy_among_the_facts() {
        let mut docker = machine("6.12.0-amd64", 2);
        docker.container = Some("/run/.containerenv");
        docker.userns_clone = Some("1\n".into());
        docker.max_userns = Some("63000\n".into());
        docker.apparmor_restrict = Some("0\n".into());
        let text = userns(Step::Unshare, libc::EPERM, &docker);
        assert!(!text.contains("cause"), "{text}");
        assert!(text.contains("user.max_user_namespaces = 63000"), "{text}");
        assert_remedies(
            &text,
            &[
                "un filtre seccomp est actif (Seccomp: 2) : s'il refuse",
                "un filtre seccomp est actif dans ce conteneur",
            ],
        );
        // A filter does not refuse the writes to /proc/self.
        let gid = userns(Step::GidMap, libc::EPERM, &docker);
        assert!(
            gid.ends_with("Aucune de ces lectures n'explique cet échec"),
            "{gid}"
        );
        // Nothing read at all.
        let bare = userns(Step::Unshare, libc::EPERM, &Machine::default());
        assert!(bare.contains("noyau (osrelease) : illisible"), "{bare}");
        assert!(
            bare.ends_with("Aucune de ces lectures n'explique cet échec"),
            "{bare}"
        );
    }
}
