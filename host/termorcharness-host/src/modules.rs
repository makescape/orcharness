//! The experimental modules as a window reaches them (phase 2 of the module roadmap):
//! the flags that turn them on, and each module's settings file read and replaced whole.
//! The rule of a module stays in its own directory ([`crate::fallback`],
//! [`crate::schedules`], [`crate::secret_identities`], [`crate::providers`],
//! `termorcharness-core`'s `publish` and `rebase`); here are only the calls by the names of the
//! console, the check of the flag before anything is read, and how a settings file is
//! written: whole or not at all, a file that did not read kept beside it.
//!
//! A module whose flag is off answers nothing but why: no file is read for it, as
//! before these calls existed.
use crate::HarnessHost;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use termorcharness_core::flags::{self, Flag, Flags, FLAGS, FLAGS_ENV};
use termorcharness_rpc::modules::{FlagSet, FlagView};

/// The flags a window may set. `engine.sandbox` stays a choice made on the machine itself.
const SETTABLE: &[Flag] = &[
    Flag::QuotaFallback,
    Flag::QuotaWait,
    Flag::SecretsBroker,
    Flag::ProvidersDeclarative,
    Flag::Schedules,
    Flag::ChangesPublish,
    Flag::ChangesRebase,
    Flag::PlanCombine,
    Flag::ClaudeAutoClassifier,
    Flag::WebAccess,
];

/// Refused unless `flag` was on when this harness opened: said with what to do.
pub(crate) fn require(flags: &Flags, flag: Flag, what: &str) -> Result<(), String> {
    if flags.on(flag) {
        return Ok(());
    }
    let name = flag.name();
    Err(format!(
        "{what} : fonction expérimentale coupée sur cette machine. Active le flag {name} \
         (Réglages → Développement, ou termorcharness flags set {name} on), puis relance termorcharness"
    ))
}

/// A settings file written whole or not at all, private to the user: a reader never
/// sees half of it.
pub(crate) fn write_whole(file: &Path, body: &[u8]) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{} non enregistré : {e}", file.display());
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    let partial = partial_of(file);
    let written = (|| {
        let mut out = termorcharness_platform::private_file(
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
        )
        .open(&partial)?;
        out.write_all(body)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&partial, file)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written.map_err(failed)
}

fn partial_of(file: &Path) -> PathBuf {
    let mut name = file.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    file.with_file_name(name)
}

/// Replaces `file` with `body`. When what is there now did not read (`readable` false),
/// it is first kept beside as `<name>.illisible`, so replacing a file someone wrote by
/// hand never loses it; that copy failing stops the replacement.
pub(crate) fn replace(file: &Path, body: &[u8], readable: bool) -> Result<(), String> {
    if !readable && file.exists() {
        let mut name = file.file_name().unwrap_or_default().to_os_string();
        name.push(".illisible");
        let aside = file.with_file_name(name);
        std::fs::rename(file, &aside).map_err(|e| {
            format!(
                "{} est illisible et n’a pas pu être mis de côté ({e}) : rien n’est remplacé",
                file.display()
            )
        })?;
    }
    write_whole(file, body)
}

fn args<T: DeserializeOwned>(params: Value) -> Result<T, String> {
    serde_json::from_value(params).map_err(|e| format!("paramètres invalides : {e}"))
}

fn json(value: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

fn word(value: impl Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

impl HarnessHost {
    /// Every flag: as this harness applies it, and as the next one will.
    pub fn flags(&self) -> Result<Vec<FlagView>, String> {
        let ready = self.ready_ref()?;
        let env = std::env::var(FLAGS_ENV).ok();
        // What a restart would apply; a file that no longer reads changes nothing.
        let next = Flags::load(&ready.data_dir, env.as_deref(), &[]).ok();
        Ok(FLAGS
            .iter()
            .map(|spec| {
                let on = ready.flags.on(spec.flag);
                FlagView {
                    name: spec.name.to_owned(),
                    summary: spec.summary.to_owned(),
                    stage: word(spec.stage),
                    on,
                    source: word(ready.flags.source(spec.flag)),
                    next: next.as_ref().map_or(on, |flags| flags.on(spec.flag)),
                    settable: SETTABLE.contains(&spec.flag),
                }
            })
            .collect())
    }

    /// Keeps a module's flag in `flags.json` (`None`: back to its default). Applied when
    /// the harness next opens, as every flag is; the environment still wins over the file.
    pub fn set_flag(&self, set: FlagSet) -> Result<Vec<FlagView>, String> {
        let flag = Flag::parse(&set.name).map_err(|e| e.to_string())?;
        if !SETTABLE.contains(&flag) {
            return Err(format!(
                "le flag {} ne se règle pas depuis la fenêtre : il se choisit sur la machine \
                 (flags.json, {FLAGS_ENV} ou --flag)",
                flag.name()
            ));
        }
        let data_dir = self.ready_ref()?.data_dir.clone();
        flags::write_file(&data_dir, flag, set.on).map_err(|e| e.to_string())?;
        self.flags()
    }
}

/// The calls of the modules, by the names of the console.
pub(crate) fn rpc(host: &HarnessHost, method: &str, params: Value) -> Result<Value, String> {
    match method {
        "harness_flags" => json(host.flags()?),
        "harness_flag_set" => json(host.set_flag(args(params)?)?),
        "harness_quota_fallbacks" => json(host.quota_fallbacks()?),
        "harness_quota_fallbacks_save" => json(host.save_quota_fallbacks(args(params)?)?),
        "harness_schedules" => json(host.schedules()?),
        "harness_schedules_save" => json(host.save_schedules(args(params)?)?),
        "harness_secret_identities" => json(host.secret_identities()?),
        "harness_secret_identities_save" => json(host.save_secret_identities(args(params)?)?),
        "harness_secret_value_set" => json(host.set_secret_value(args(params)?)?),
        "harness_secret_value_remove" => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Call {
                name: String,
            }
            let call: Call = args(params)?;
            json(host.remove_secret_value(&call.name)?)
        }
        "harness_provider_endpoint_add" => json(host.add_provider_endpoint(args(params)?)?),
        "harness_publish_changes" => {
            let call: termorcharness_rpc::modules::PublishCall = args(params)?;
            let request = termorcharness_core::harness::PublishRequest {
                branch: call.branch,
                message: call.message,
                title: call.title,
                allow_tainted: call.allow_tainted,
            };
            json(host.publish_changes(&crate::api::task_id(&call.task_id)?, &request)?)
        }
        "harness_rebase_task" => {
            let call: termorcharness_rpc::modules::RebaseCall = args(params)?;
            json(host.rebase_task(&crate::api::task_id(&call.task_id)?, call.with_conflicts)?)
        }
        other => Err(format!("méthode inconnue : {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A host of a fresh data directory with `flags` on in its `flags.json`.
    fn host_with(flags: &[&str]) -> (tempfile::TempDir, HarnessHost) {
        let dir = tempfile::tempdir().unwrap();
        let on: serde_json::Map<String, Value> = flags
            .iter()
            .map(|f| ((*f).to_owned(), json!(true)))
            .collect();
        std::fs::write(dir.path().join("flags.json"), Value::Object(on).to_string()).unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        (dir, host)
    }

    fn call(host: &HarnessHost, method: &str, params: Value) -> Result<Value, String> {
        crate::rpc::dispatch(host, method, params)
    }

    #[test]
    fn every_module_call_is_refused_while_its_flag_is_off_and_reads_no_file() {
        let (dir, host) = host_with(&[]);
        // Files that would be refused if they were read: the flag is said instead.
        for file in [
            "engine-fallbacks.json",
            "schedules.json",
            "secret-identities.json",
        ] {
            std::fs::write(dir.path().join(file), "{ not json").unwrap();
        }
        let cases = [
            ("harness_quota_fallbacks", json!({}), "quota.fallback"),
            (
                "harness_quota_fallbacks_save",
                json!({ "fallbacks": {} }),
                "quota.fallback",
            ),
            ("harness_schedules", json!({}), "schedules"),
            (
                "harness_schedules_save",
                json!({ "schedules": [] }),
                "schedules",
            ),
            ("harness_secret_identities", json!({}), "secrets.broker"),
            (
                "harness_secret_identities_save",
                json!({ "identities": [] }),
                "secrets.broker",
            ),
            (
                "harness_secret_value_set",
                json!({ "name": "gh", "value": "tok-12345678" }),
                "secrets.broker",
            ),
            (
                "harness_secret_value_remove",
                json!({ "name": "gh" }),
                "secrets.broker",
            ),
            (
                "harness_provider_endpoint_add",
                json!({ "label": "Groq", "baseUrl": "https://api.groq.com/openai/v1", "apiKey": "k-12345678" }),
                "providers.declarative",
            ),
        ];
        for (method, params, flag) in cases {
            let refused = call(&host, method, params).unwrap_err();
            assert!(refused.contains(flag), "{method}: {refused}");
        }
        // Nothing was replaced, set aside or created.
        for file in [
            "engine-fallbacks.json",
            "schedules.json",
            "secret-identities.json",
        ] {
            assert_eq!(std::fs::read(dir.path().join(file)).unwrap(), b"{ not json");
            assert!(!dir.path().join(format!("{file}.illisible")).exists());
        }
        assert!(!dir.path().join("providers.json").exists());
    }

    #[test]
    fn the_fallback_policy_is_read_and_replaced_whole() {
        let (dir, host) = host_with(&["quota.fallback"]);
        let read = call(&host, "harness_quota_fallbacks", json!({})).unwrap();
        assert_eq!(read["state"], "absent");
        assert_eq!(read["maxFallbacks"], 8);
        let saved = call(
            &host,
            "harness_quota_fallbacks_save",
            json!({ "fallbacks": { "claude": ["claude-travail-1", "codex"], "codex": [] } }),
        )
        .unwrap();
        assert_eq!(saved["state"], "ready");
        assert_eq!(
            saved["fallbacks"]["claude"],
            json!(["claude-travail-1", "codex"])
        );
        // What the next dispatch reads is what was saved, an explicit refusal included.
        let file = dir.path().join("engine-fallbacks.json");
        let kept = std::fs::read(&file).unwrap();
        // An instance listing itself: refused whole, the file untouched.
        let refused = call(
            &host,
            "harness_quota_fallbacks_save",
            json!({ "fallbacks": { "claude": ["claude"] } }),
        )
        .unwrap_err();
        assert!(refused.contains("lui-même"), "{refused}");
        assert_eq!(std::fs::read(&file).unwrap(), kept);
        // A file broken by hand is said refused, then kept beside its replacement.
        std::fs::write(&file, "{ not json").unwrap();
        let read = call(&host, "harness_quota_fallbacks", json!({})).unwrap();
        assert_eq!(read["state"], "refused");
        assert!(read["reason"].as_str().unwrap().contains("illisible"));
        call(
            &host,
            "harness_quota_fallbacks_save",
            json!({ "fallbacks": {} }),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("engine-fallbacks.json.illisible")).unwrap(),
            b"{ not json"
        );
    }

    fn schedule(id: &str, mode: &str) -> Value {
        // Absolute on the system under test: a project path is refused otherwise.
        let project = if cfg!(windows) {
            r"C:\tmp\project"
        } else {
            "/tmp/project"
        };
        json!({
            "id": id, "enabled": true, "rule": { "times": ["02:30"], "days": ["mon"] },
            "project": project, "prompt": "Review", "engine": "codex", "mode": mode,
        })
    }

    #[test]
    fn schedules_are_read_and_replaced_whole_never_wider_than_auto() {
        let (dir, host) = host_with(&["schedules"]);
        let read = call(&host, "harness_schedules", json!({})).unwrap();
        assert_eq!(read["state"], "absent");
        assert_eq!(
            (
                &read["maxSchedules"],
                &read["minEveryMinutes"],
                &read["maxFailures"]
            ),
            (&json!(32), &json!(15), &json!(3))
        );
        let saved = call(
            &host,
            "harness_schedules_save",
            json!({ "schedules": [schedule("nightly", "auto")] }),
        )
        .unwrap();
        assert_eq!(saved["state"], "ready");
        assert_eq!(saved["schedules"][0]["entry"]["id"], "nightly");
        assert_eq!(
            saved["schedules"][0]["entry"]["rule"]["times"],
            json!(["02:30"])
        );
        // Not seen by the loop yet: no run is invented.
        assert_eq!(saved["schedules"][0]["run"], Value::Null);
        let file = dir.path().join("schedules.json");
        let kept = std::fs::read(&file).unwrap();
        // Full access is refused when the file is read: it is never written either.
        let refused = call(
            &host,
            "harness_schedules_save",
            json!({ "schedules": [schedule("nightly", "full")] }),
        )
        .unwrap_err();
        assert!(
            refused.contains("full") || refused.contains("mode"),
            "{refused}"
        );
        // A field the file does not know never reaches it.
        let mut extra = schedule("other", "ask");
        extra["webhook"] = json!("https://example.com");
        assert!(call(
            &host,
            "harness_schedules_save",
            json!({ "schedules": [extra] })
        )
        .is_err());
        assert_eq!(std::fs::read(&file).unwrap(), kept);
    }

    #[test]
    fn identities_are_declared_and_their_values_kept_without_ever_being_read_back() {
        let (dir, host) = host_with(&["secrets.broker"]);
        assert_eq!(
            call(&host, "harness_secret_identities", json!({})).unwrap()["state"],
            "absent"
        );
        let declare = |names: &[&str]| {
            let identities: Vec<Value> = names
                .iter()
                .map(|name| {
                    json!({ "name": name, "hosts": ["api.github.com"],
                            "header": "Authorization: Bearer {secret}" })
                })
                .collect();
            call(
                &host,
                "harness_secret_identities_save",
                json!({ "identities": identities }),
            )
        };
        let saved = declare(&["gh", "corp"]).unwrap();
        assert_eq!(saved["state"], "ready");
        assert_eq!(saved["vault"], "file");
        assert_eq!(
            saved["identities"][0]["entry"]["header"],
            "Authorization: Bearer {secret}"
        );
        assert_eq!(saved["identities"][0]["stored"], false);
        // A value for a declared identity only; the answer never carries it.
        const VALUE: &str = "tok-0123456789abcdef";
        let stored = call(
            &host,
            "harness_secret_value_set",
            json!({ "name": "gh", "value": VALUE }),
        )
        .unwrap();
        assert_eq!(stored["identities"][0]["stored"], true);
        assert!(!stored.to_string().contains(VALUE));
        let undeclared = call(
            &host,
            "harness_secret_value_set",
            json!({ "name": "nope", "value": VALUE }),
        )
        .unwrap_err();
        assert!(undeclared.contains("non déclarée") && !undeclared.contains(VALUE));
        // A header the broker refuses is never written.
        let refused = call(
            &host,
            "harness_secret_identities_save",
            json!({ "identities": [{ "name": "gh", "hosts": ["api.github.com"], "header": "Host: {secret}" }] }),
        );
        assert!(refused.is_err());
        // An identity that is no longer declared loses its value with its declaration.
        let after = declare(&["corp"]).unwrap();
        assert_eq!(after["identities"].as_array().unwrap().len(), 1);
        let again = declare(&["gh", "corp"]).unwrap();
        assert_eq!(again["identities"][0]["stored"], false, "{again}");
        // Taken out on request too.
        call(
            &host,
            "harness_secret_value_set",
            json!({ "name": "corp", "value": VALUE }),
        )
        .unwrap();
        let removed = call(
            &host,
            "harness_secret_value_remove",
            json!({ "name": "corp" }),
        )
        .unwrap();
        assert_eq!(removed["identities"][1]["stored"], false);
        // Nothing of the value outside the vault's own files.
        let identities =
            std::fs::read_to_string(dir.path().join("secret-identities.json")).unwrap();
        assert!(!identities.contains(VALUE));
    }

    #[test]
    fn an_endpoint_is_added_only_as_an_entry_its_driver_takes() {
        let (dir, host) = host_with(&["providers.declarative"]);
        let add = |base_url: &str, models: Value| {
            call(
                &host,
                "harness_provider_endpoint_add",
                json!({ "label": "Groq", "baseUrl": base_url, "models": models, "apiKey": "gsk-0123456789" }),
            )
        };
        // Plain HTTP, or no model at all: refused before a home or a key exists.
        let refused = add("http://api.groq.com/openai/v1", Value::Null).unwrap_err();
        assert!(refused.contains("https://"), "{refused}");
        assert!(add("https://api.groq.com/openai/v1", json!([])).is_err());
        assert!(!dir.path().join("providers.json").exists());
        assert!(!dir.path().join("instances").exists());
        assert!(!dir.path().join("secrets").exists());

        let added = add(
            "https://api.groq.com/openai/v1",
            json!([{ "id": "llama-3.3-70b-versatile", "contextTokens": 131072 }]),
        )
        .unwrap();
        assert_eq!(added["id"], "openai-compatible-groq");
        assert_eq!(added["driver"], "openai-compatible");
        assert_eq!(added["baseUrl"], "https://api.groq.com/openai/v1");
        assert_eq!(added["availability"]["state"], "ready", "{added}");
        assert!(!added.to_string().contains("gsk-0123456789"));
        let book = std::fs::read_to_string(dir.path().join("providers.json")).unwrap();
        assert!(book.contains("\"protocol\": \"openai-chat\""), "{book}");
        assert!(!book.contains("gsk-0123456789"));
        // Without models the endpoint is asked for them at each use.
        let discovered = call(
            &host,
            "harness_provider_endpoint_add",
            json!({ "label": "Autre", "baseUrl": "https://example.com/v1", "apiKey": "key-0123456789" }),
        )
        .unwrap();
        assert_eq!(discovered["id"], "openai-compatible-autre");
        let book = std::fs::read_to_string(dir.path().join("providers.json")).unwrap();
        assert!(book.contains("\"discover\""), "{book}");
    }

    #[test]
    fn publishing_and_rebasing_name_their_flag_when_it_is_off() {
        let (_dir, host) = host_with(&[]);
        let refused =
            |method: &str, task: &str| call(&host, method, json!({ "taskId": task })).unwrap_err();
        let published = refused("harness_publish_changes", "desk-module-1");
        assert!(published.contains("changes.publish"), "{published}");
        let rebased = refused("harness_rebase_task", "desk-module-1");
        assert!(rebased.contains("changes.rebase"), "{rebased}");
        // A task id is checked at the boundary like every other call's.
        let invalid = refused("harness_publish_changes", "../x");
        assert!(!invalid.contains("changes.publish"), "{invalid}");
    }

    #[test]
    fn a_file_is_replaced_whole_and_an_unreadable_one_is_kept_beside() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("deep/settings.json");
        write_whole(&file, b"{\"a\":1}").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"{\"a\":1}");
        // Readable: replaced, nothing kept beside.
        replace(&file, b"{\"a\":2}", true).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"{\"a\":2}");
        let aside = dir.path().join("deep/settings.json.illisible");
        assert!(!aside.exists());
        // Written by hand and broken: kept before it is replaced.
        std::fs::write(&file, b"{ not json").unwrap();
        replace(&file, b"{\"a\":3}", false).unwrap();
        assert_eq!(std::fs::read(&aside).unwrap(), b"{ not json");
        assert_eq!(std::fs::read(&file).unwrap(), b"{\"a\":3}");
        // No partial file is left behind.
        let left: Vec<_> = std::fs::read_dir(dir.path().join("deep"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_module_whose_flag_is_off_says_which_flag_to_turn_on() {
        let dir = tempfile::tempdir().unwrap();
        let off = Flags::load(dir.path(), None, &[]).unwrap();
        let refused = require(&off, Flag::Schedules, "planifications").unwrap_err();
        assert!(refused.contains("flag schedules"), "{refused}");
        let on = Flags::load(dir.path(), Some("schedules=on"), &[]).unwrap();
        assert!(require(&on, Flag::Schedules, "planifications").is_ok());
    }

    #[test]
    fn the_window_sets_listed_flags_for_the_next_harness() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let listed = host.flags().unwrap();
        let of = |views: &[FlagView], name: &str| {
            views.iter().find(|f| f.name == name).cloned().unwrap()
        };
        assert!(!of(&listed, "engine.sandbox").settable);
        for (name, default, stage) in [
            ("schedules", false, "experimental"),
            ("web.access", true, "beta"),
        ] {
            let before = of(&listed, name);
            assert!(before.settable && before.on == default && before.next == default);
            assert_eq!(before.stage, stage);
            // The setting is applied by the next harness.
            let after = host
                .set_flag(FlagSet {
                    name: name.into(),
                    on: Some(!default),
                })
                .unwrap();
            let pending = of(&after, name);
            assert_eq!((pending.on, pending.next), (default, !default));
        }
        let reopened = HarnessHost::open(dir.path().to_path_buf());
        let listed = reopened.flags().unwrap();
        for (name, on) in [("schedules", true), ("web.access", false)] {
            let active = of(&listed, name);
            assert!(
                active.on == on && active.next == on && active.source == "file",
                "{active:?}"
            );
        }
        // The engine sandbox stays a machine setting.
        let refused = host
            .set_flag(FlagSet {
                name: "engine.sandbox".into(),
                on: Some(false),
            })
            .unwrap_err();
        assert!(
            refused.contains("ne se règle pas depuis la fenêtre"),
            "{refused}"
        );
        assert!(of(&host.flags().unwrap(), "engine.sandbox").next);
    }

    #[test]
    fn the_window_can_turn_on_the_claude_auto_classifier_on_restart() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let classifier = |host: &HarnessHost| {
            host.flags()
                .unwrap()
                .into_iter()
                .find(|view| view.name == "claude.auto_classifier")
                .unwrap()
        };
        let before = classifier(&host);
        assert!(before.settable && !before.on && !before.next);
        host.set_flag(FlagSet {
            name: before.name,
            on: Some(true),
        })
        .unwrap();
        let pending = classifier(&host);
        assert!(!pending.on && pending.next);
        let reopened = classifier(&HarnessHost::open(dir.path().to_path_buf()));
        assert!(reopened.on && reopened.next);
        assert_eq!(reopened.source, "file");
    }
}
