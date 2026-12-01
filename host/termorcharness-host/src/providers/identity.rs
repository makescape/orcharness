//! One account is never listed twice on a machine. Two instances of a driver signed in
//! to the same account (same address, case aside, and same organization; without an
//! organization on either side, the address decides, as `duplicateOf` of the console
//! compares) are the same subscription: the later one is a duplicate of the earlier
//! one in the listing order, the borrowed CLI login first, which cannot be removed.
//!
//! A borrowed login that cannot run on this machine (Claude's with the engine sandbox
//! under AppContainer and Landlock: listed unavailable, with its reason) holds no
//! account for this rule. termorcharness can neither run it nor sign it out, so counting
//! it would leave its account usable nowhere: the same account signed in as one of
//! termorcharness's own is then the only usable listing of it, and no duplicate.
//!
//! Identities come from reads already made (the account views, a sign-in), kept in
//! `<data>/provider-identities.json`: a listing never starts an engine to compare. An
//! unknown identity is no duplicate. No secret is kept there, only what the account
//! view already shows (address, organization).
use super::model::{InstanceId, InstanceView};
use crate::engines::{AccountId, EngineAccount, EngineChoice};
use crate::HarnessHost;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const FILE: &str = "provider-identities.json";

/// One read-modify-write of the file at a time, whichever thread read an account.
static WRITES: Mutex<()> = Mutex::new(());

/// Who an instance is signed in as, as its provider last said it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub email: String,
    #[serde(default)]
    pub organization: Option<String>,
    #[serde(default)]
    pub observed_at_ms: Option<i64>,
}

impl Identity {
    /// From an account view's fields; none without an address.
    pub fn of(email: Option<&str>, organization: Option<&str>) -> Option<Self> {
        let email = email.map(str::trim).filter(|e| !e.is_empty())?;
        Some(Self {
            email: email.to_owned(),
            organization: organization
                .map(str::trim)
                .filter(|o| !o.is_empty())
                .map(str::to_owned),
            observed_at_ms: Some(super::now_ms()),
        })
    }

    /// The same account: same address whatever its case, same organization (both
    /// absent included).
    pub fn same_account(&self, other: &Self) -> bool {
        self.email.to_lowercase() == other.email.to_lowercase()
            && self.organization == other.organization
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Known {
    #[serde(default)]
    instances: BTreeMap<String, Identity>,
}

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

/// The identities known on this machine, by instance id. A file that cannot be read
/// knows none: no instance is then a duplicate, which hides nothing.
pub(crate) fn known(data_dir: &Path) -> BTreeMap<String, Identity> {
    std::fs::read_to_string(path(data_dir))
        .ok()
        .and_then(|text| serde_json::from_str::<Known>(&text).ok())
        .map(|known| known.instances)
        .unwrap_or_default()
}

/// Keeps what `id` is signed in as now; `None` forgets it (signed out, removed). Best
/// effort: a failure only says it, a listing then flags nothing for it.
pub(crate) fn remember(data_dir: &Path, id: &InstanceId, identity: Option<Identity>) {
    if let Err(error) = write(data_dir, id, identity) {
        eprintln!("[termorcharness] identité de l’instance {id} non enregistrée : {error}");
    }
}

fn write(data_dir: &Path, id: &InstanceId, identity: Option<Identity>) -> std::io::Result<()> {
    let _one = WRITES.lock().unwrap_or_else(|p| p.into_inner());
    let mut all = known(data_dir);
    let changed = match identity {
        Some(identity) => {
            let same = all
                .get(id.as_str())
                .is_some_and(|known| known.same_account(&identity));
            all.insert(id.to_string(), identity);
            !same
        }
        None => all.remove(id.as_str()).is_some(),
    };
    if !changed {
        return Ok(());
    }
    let text = serde_json::to_string_pretty(&Known { instances: all })?;
    let temp = data_dir.join(format!(".{FILE}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = termorcharness_platform::private_file(
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
        )
        .open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temp, path(data_dir))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

/// For each instance of `order` (driver, id, in listing order) whose identity is known
/// and already listed earlier for the same driver: the first one listed with it.
pub(crate) fn duplicates(
    order: &[(String, InstanceId)],
    known: &BTreeMap<String, Identity>,
) -> BTreeMap<String, InstanceId> {
    let mut found = BTreeMap::new();
    for (at, (driver, id)) in order.iter().enumerate() {
        let Some(identity) = known.get(id.as_str()) else {
            continue;
        };
        let first = order[..at].iter().find(|(other_driver, other)| {
            other_driver == driver
                && known
                    .get(other.as_str())
                    .is_some_and(|other| other.same_account(identity))
        });
        if let Some((_, first)) = first {
            found.insert(id.to_string(), first.clone());
        }
    }
    found
}

/// A borrowed login that cannot run here: it holds no account for the rule (module doc).
fn out_of_reach(view: &InstanceView) -> bool {
    view.borrowed && matches!(view.availability, super::Availability::Unavailable(_))
}

/// Sets `duplicate_of` on the views, in their order.
pub(super) fn flag_views(data_dir: &Path, views: &mut [InstanceView]) {
    let order: Vec<(String, InstanceId)> = views
        .iter()
        .filter(|view| !out_of_reach(view))
        .map(|view| (view.driver.clone(), view.id.clone()))
        .collect();
    let found = duplicates(&order, &known(data_dir));
    for view in views {
        view.duplicate_of = found.get(view.id.as_str()).cloned();
    }
}

/// An account of an engine's list, and the instance it duplicates when it is signed in
/// to an account listed before it (`duplicateOf`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedAccount {
    #[serde(flatten)]
    pub account: EngineAccount,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<InstanceId>,
}

/// The accounts of `engine` as listed, each flagged when it duplicates an earlier one.
/// A borrowed login listed with the reason it cannot run (`error`) is left out of the
/// comparison, as in [`flag_views`].
pub(crate) fn flag_accounts(
    data_dir: &Path,
    engine: EngineChoice,
    accounts: Vec<EngineAccount>,
) -> Vec<ListedAccount> {
    let ids: Vec<Option<InstanceId>> = accounts
        .iter()
        .map(|a| {
            AccountId::parse(&a.id)
                .ok()
                .map(|id| super::instance_of(engine, &id))
        })
        .collect();
    let order: Vec<(String, InstanceId)> = accounts
        .iter()
        .zip(&ids)
        .filter(|(account, _)| !(account.borrowed && account.error.is_some()))
        .filter_map(|(_, id)| id.clone())
        .map(|id| (engine.id().to_owned(), id))
        .collect();
    let found = duplicates(&order, &known(data_dir));
    accounts
        .into_iter()
        .zip(ids)
        .map(|(account, id)| ListedAccount {
            duplicate_of: id.and_then(|id| found.get(id.as_str()).cloned()),
            account,
        })
        .collect()
}

/// How the refusal names an instance: its label, else what the window calls it.
fn name_of(view: &InstanceView) -> String {
    match &view.label {
        Some(label) => label.clone(),
        None if view.borrowed => "Compte du CLI".into(),
        None if view.default => "Principal".into(),
        None => view.id.to_string(),
    }
}

impl HarnessHost {
    /// Keeps what an account view of `engine` says its account is signed in as: its
    /// address and organization when connected, nothing once it is signed out.
    pub(crate) fn remember_account(
        &self,
        engine: EngineChoice,
        account: &AccountId,
        connected: bool,
        email: Option<&str>,
        organization: Option<&str>,
    ) {
        let Ok(ready) = self.ready_ref() else { return };
        let id = super::instance_of(engine, account);
        match (connected, Identity::of(email, organization)) {
            (true, Some(identity)) => remember(&ready.data_dir, &id, Some(identity)),
            (false, _) => remember(&ready.data_dir, &id, None),
            // Connected without an address read: what was known stays.
            (true, None) => {}
        }
    }

    /// At the end of a sign-in of `account` (a managed one: the borrowed login is
    /// refused before): when it is signed in to an account another instance of the
    /// same driver already is, it is signed out again (`sign_out`), never the other,
    /// and the refusal names that one. A borrowed login that cannot run here is not
    /// such an instance: its account is signed in here to be usable at all. `read` says who an account is signed in as now;
    /// it serves for the signed-in one, and for the borrowed login when its identity
    /// is not known yet.
    pub(crate) fn settle_sign_in(
        &self,
        engine: EngineChoice,
        account: &AccountId,
        read: impl Fn(&AccountId) -> Option<Identity>,
        sign_out: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let data_dir = &ready.data_dir;
        let id = super::instance_of(engine, account);
        let Some(identity) = read(account) else {
            return Ok(());
        };
        remember(data_dir, &id, Some(identity.clone()));
        let views = self.provider_instances()?;
        let mut known = known(data_dir);
        let earlier = views.iter().filter(|view| {
            view.driver == engine.id()
                && view.id != id
                && view.auth == super::AuthMethod::Subscription
                && !out_of_reach(view)
        });
        for view in earlier {
            if view.borrowed && !known.contains_key(view.id.as_str()) {
                let cli =
                    AccountId::parse(super::model::BORROWED_SUFFIX).map_err(|e| e.to_string())?;
                if let Some(cli_identity) = read(&cli) {
                    remember(data_dir, &view.id, Some(cli_identity.clone()));
                    known.insert(view.id.to_string(), cli_identity);
                }
            }
            let same = known
                .get(view.id.as_str())
                .is_some_and(|other| other.same_account(&identity));
            if same {
                let signed_out = sign_out();
                remember(data_dir, &id, None);
                let name = name_of(view);
                return Err(match signed_out {
                    Ok(()) => format!(
                        "Ce compte est déjà connecté ici comme « {name} » : un même compte n’est jamais listé deux fois"
                    ),
                    Err(error) => format!(
                        "Ce compte est déjà connecté ici comme « {name} » : un même compte n’est jamais listé deux fois, mais la déconnexion de celui-ci a échoué ({error})"
                    ),
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::Availability;
    use std::cell::Cell;

    fn who(email: &str, organization: Option<&str>) -> Identity {
        Identity::of(Some(email), organization).unwrap()
    }

    fn id(value: &str) -> InstanceId {
        InstanceId::parse(value).unwrap()
    }

    fn claude() -> EngineChoice {
        EngineChoice::parse("claude").unwrap()
    }

    /// A host whose engines start without their profile: the CLI's login runs there on
    /// every platform, as it does on macOS with the profile.
    fn host_without_engine_sandbox(data_dir: &Path) -> HarnessHost {
        use termorcharness_core::flags::{write_file, Flag};
        write_file(data_dir, Flag::EngineSandbox, Some(false)).unwrap();
        HarnessHost::open(data_dir.to_path_buf())
    }

    /// Why this host's engine sandbox cannot run Claude's CLI login, if it cannot.
    fn cli_refusal(host: &HarnessHost) -> Option<&'static str> {
        let flags = &host.ready_ref().unwrap().flags;
        let engine_sandbox = termorcharness_core::engine::engine_sandboxed(flags);
        (claude().instances().borrowed_refusal)(engine_sandbox)
    }

    fn account(id: &str, error: Option<&str>) -> EngineAccount {
        EngineAccount {
            id: id.into(),
            label: None,
            created_at_ms: None,
            error: error.map(Into::into),
            borrowed: id == "cli",
        }
    }

    #[test]
    fn the_later_of_two_instances_on_one_account_is_its_duplicate() {
        let order: Vec<(String, InstanceId)> = [
            ("claude", "claude-cli"),
            ("claude", "claude"),
            ("claude", "claude-travail-1"),
            ("codex", "codex-cli"),
            ("codex", "codex"),
        ]
        .iter()
        .map(|(d, i)| ((*d).to_owned(), id(i)))
        .collect();
        let known = BTreeMap::from([
            ("claude-cli".to_owned(), who("Kev@Example.com", None)),
            ("claude".to_owned(), who("kev@example.com", None)),
            // Same address, another organization: another subscription.
            (
                "claude-travail-1".to_owned(),
                who("kev@example.com", Some("Acme")),
            ),
            // Same address on another driver: never compared.
            ("codex".to_owned(), who("kev@example.com", None)),
        ]);
        let found = duplicates(&order, &known);
        assert_eq!(found.get("claude"), Some(&id("claude-cli")));
        assert_eq!(found.len(), 1, "{found:?}");
    }

    #[test]
    fn the_listing_flags_the_managed_duplicate_never_the_borrowed_login() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_without_engine_sandbox(dir.path());
        remember(
            dir.path(),
            &id("claude-cli"),
            Some(who("kev@example.com", None)),
        );
        remember(
            dir.path(),
            &id("claude"),
            Some(who("KEV@example.com", None)),
        );
        let views = host.provider_instances().unwrap();
        let of = |i: &str| {
            views
                .iter()
                .find(|v| v.id.as_str() == i)
                .unwrap()
                .duplicate_of
                .clone()
        };
        assert_eq!(of("claude"), Some(id("claude-cli")));
        assert_eq!(of("claude-cli"), None);
        let shown = serde_json::to_value(&views).unwrap();
        let principal = shown
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == "claude")
            .unwrap();
        assert_eq!(principal["duplicateOf"], "claude-cli");
        let cli = shown
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == "claude-cli")
            .unwrap();
        assert!(cli.get("duplicateOf").is_none());
        // The account list says the same.
        let listed = flag_accounts(
            dir.path(),
            claude(),
            vec![account("cli", None), account("default", None)],
        );
        assert_eq!(listed[1].duplicate_of, Some(id("claude-cli")));
        assert_eq!(listed[0].duplicate_of, None);
        let shown = serde_json::to_value(&listed).unwrap();
        assert_eq!(shown[1]["duplicateOf"], "claude-cli");
        assert_eq!(shown[1]["id"], "default");
        // Signed out: no longer a duplicate.
        host.remember_account(claude(), &AccountId::default(), false, None, None);
        let views = host.provider_instances().unwrap();
        assert!(views.iter().all(|v| v.duplicate_of.is_none()));
    }

    /// A login that expired reads as signed out without an error: the CLI's, and the
    /// default account that borrows it, stay the same account, listed once.
    #[test]
    fn an_expired_login_stays_the_same_account_until_a_sign_out() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let codex = EngineChoice::parse("codex").unwrap();
        remember(
            dir.path(),
            &id("codex-cli"),
            Some(who("kev@example.com", None)),
        );
        remember(dir.path(), &id("codex"), Some(who("kev@example.com", None)));
        let expired = crate::accounts::AccountView {
            error: None,
            ..crate::accounts::AccountView::failed("chatgpt", String::new())
        };
        let (cli, default) = (AccountId::parse("cli").unwrap(), AccountId::default());
        host.remember_read(codex, &cli, &expired);
        host.remember_read(codex, &default, &expired);
        let duplicate = |host: &HarnessHost| {
            host.provider_instances()
                .unwrap()
                .into_iter()
                .find(|v| v.id.as_str() == "codex")
                .unwrap()
                .duplicate_of
        };
        assert_eq!(duplicate(&host), Some(id("codex-cli")));
        // A sign-out forgets it.
        host.remember_account(codex, &default, false, None, None);
        assert_eq!(duplicate(&host), None);
    }

    /// The dead end this rule had: the CLI's login listed unavailable (it cannot run in
    /// the engine's sandbox) still made the same account, signed in as one of
    /// termorcharness's own, its duplicate, hidden wherever an instance is chosen. Whatever
    /// the platform: the views are made here.
    #[test]
    fn a_borrowed_login_out_of_reach_makes_no_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        for instance in ["claude-cli", "claude", "claude-travail-1"] {
            remember(
                dir.path(),
                &id(instance),
                Some(who("kev@example.com", None)),
            );
        }
        let view = |instance: &str, availability: Availability| InstanceView {
            id: id(instance),
            driver: "claude".into(),
            label: None,
            auth: super::super::AuthMethod::Subscription,
            borrowed: instance == "claude-cli",
            default: instance == "claude",
            availability,
            created_at_ms: None,
            legacy_account: None,
            duplicate_of: None,
            endpoint: None,
            base_url: None,
        };
        let flagged = |cli: Availability, default: Availability| {
            let mut views = vec![
                view("claude-cli", cli),
                view("claude", default),
                view("claude-travail-1", Availability::Ready),
            ];
            flag_views(dir.path(), &mut views);
            views
                .into_iter()
                .map(|v| v.duplicate_of.map(|d| d.to_string()))
                .collect::<Vec<_>>()
        };
        let unavailable = || Availability::Unavailable("hors du sandbox".into());
        // Out of reach: the default instance is the account's one usable listing, and
        // the rule goes on between termorcharness's own instances.
        assert_eq!(
            flagged(unavailable(), Availability::Ready),
            [None, None, Some("claude".to_owned())]
        );
        // Within reach, the rule as before.
        assert_eq!(
            flagged(Availability::Ready, Availability::Ready),
            [
                None,
                Some("claude-cli".to_owned()),
                Some("claude-cli".to_owned())
            ]
        );
        // Only the borrowed login: an instance of termorcharness's own that is unavailable
        // can be signed out or removed, so it still holds its account.
        assert_eq!(
            flagged(unavailable(), unavailable()),
            [None, None, Some("claude".to_owned())]
        );

        // The account list says the same, from the reason its CLI entry carries.
        let listed = |cli_error: Option<&str>| {
            flag_accounts(
                dir.path(),
                claude(),
                vec![account("cli", cli_error), account("default", None)],
            )
            .into_iter()
            .map(|a| a.duplicate_of)
            .collect::<Vec<_>>()
        };
        assert_eq!(listed(Some("hors du sandbox")), [None, None]);
        assert_eq!(listed(None), [None, Some(id("claude-cli"))]);
    }

    /// On a real host where the engine sandbox cannot run the CLI's login (Windows and
    /// Linux, `engine.sandbox` on): that login is listed unavailable with its reason, and
    /// signing its account in as one of termorcharness's own is kept, the only way to run it.
    #[test]
    fn the_account_of_a_cli_login_out_of_reach_signs_in_as_termorcharness_s_own() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let Some(reason) = cli_refusal(&host) else {
            if cfg!(windows) {
                panic!("AppContainer always refuses the CLI's login");
            }
            termorcharness_sandbox::testing::skip(
                "le sandbox du moteur lance le login du CLI sur cette machine",
            );
            return;
        };
        let views = host.provider_instances().unwrap();
        let cli = views
            .iter()
            .find(|v| v.id.as_str() == "claude-cli")
            .unwrap();
        assert_eq!(cli.availability, Availability::Unavailable(reason.into()));
        // Codex's borrowed login runs in its sandbox: nothing changes for it.
        let codex = views.iter().find(|v| v.id.as_str() == "codex-cli").unwrap();
        assert_eq!(codex.availability, Availability::Ready);

        let default = AccountId::default();
        let read = |_: &AccountId| Some(who("kev@example.com", None));
        host.settle_sign_in(claude(), &default, read, || panic!("rien à déconnecter"))
            .unwrap();
        let known = known(dir.path());
        assert!(known["claude"].same_account(&who("kev@example.com", None)));
        // Listed once as usable: the default instance, no duplicate of the CLI's login.
        remember(
            dir.path(),
            &id("claude-cli"),
            Some(who("kev@example.com", None)),
        );
        let views = host.provider_instances().unwrap();
        let usable: Vec<&str> = views
            .iter()
            .filter(|v| v.driver == "claude" && v.availability == Availability::Ready)
            .map(|v| v.id.as_str())
            .collect();
        assert_eq!(usable, ["claude"]);
        assert!(views.iter().all(|v| v.duplicate_of.is_none()));

        // A second sign-in to the same account is still a duplicate, of the default one.
        let work = host.create_engine_account(claude(), "Travail").unwrap();
        let work = AccountId::parse(&work.id).unwrap();
        let signed_out = Cell::new(false);
        let error = host
            .settle_sign_in(claude(), &work, read, || {
                signed_out.set(true);
                Ok(())
            })
            .unwrap_err();
        assert!(
            error.contains("« Principal »") && error.contains("jamais listé deux fois"),
            "{error}"
        );
        assert!(signed_out.get());
    }

    #[test]
    fn a_sign_in_to_an_account_already_here_is_signed_out_again() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_without_engine_sandbox(dir.path());
        let account = host.create_engine_account(claude(), "Travail").unwrap();
        let account = AccountId::parse(&account.id).unwrap();
        let cli = AccountId::parse("cli").unwrap();
        // The borrowed login's identity is unknown yet: read once, at this sign-in.
        let reads = Cell::new(0);
        let read = |a: &AccountId| {
            reads.set(reads.get() + 1);
            Some(who(
                if a.is_cli() {
                    "kev@example.com"
                } else {
                    "Kev@example.com"
                },
                None,
            ))
        };
        let signed_out = Cell::new(Vec::<String>::new());
        let error = host
            .settle_sign_in(claude(), &account, read, || {
                let mut out = signed_out.take();
                out.push(account.to_string());
                signed_out.set(out);
                Ok(())
            })
            .unwrap_err();
        assert!(
            error.contains("« Compte du CLI »") && error.contains("jamais listé deux fois"),
            "{error}"
        );
        // The new one only, never the borrowed login.
        assert_eq!(signed_out.take(), [account.to_string()]);
        assert_eq!(reads.get(), 2);
        let known = known(dir.path());
        assert!(known.contains_key("claude-cli"));
        assert!(!known.contains_key(super::super::instance_of(claude(), &account).as_str()));
        assert!(!cli.is_default());

        // Another organization: another subscription, kept signed in.
        let other = |_: &AccountId| Some(who("kev@example.com", Some("Acme")));
        host.settle_sign_in(claude(), &account, other, || panic!("rien à déconnecter"))
            .unwrap();
        // Unknown: nothing to compare.
        host.settle_sign_in(
            claude(),
            &account,
            |_| None,
            || panic!("rien à déconnecter"),
        )
        .unwrap();
    }
}
