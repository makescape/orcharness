//! The extensions as a window reads, installs and removes them (`harness_extension*`). Their
//! rules are the core's (`harness::extensions`); here are the calls, their answers, and what of
//! a request a refusal may repeat.
use crate::api::{digests, dir_path};
use crate::HarnessHost;
use orcharness_kernel_core::harness::extensions as core;
use orcharness_rpc::extensions::*;
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// `extensionsProtocol` of `harness_status`: absent while the flag is off, as from a host that
/// knows none of these methods.
pub(crate) fn capabilities(enabled: bool) -> ExtensionCapabilities {
    ExtensionCapabilities {
        extensions_protocol: enabled.then_some(1),
    }
}

fn json(value: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

fn args<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T, String> {
    T::deserialize(params).map_err(crate::rpc::invalid_params)
}

fn said(error: core::ExtensionError) -> String {
    error.to_string()
}

fn invalid(why: &str) -> String {
    said(core::ExtensionError::Invalid(why.into()))
}

pub(crate) fn rpc(host: &HarnessHost, method: &str, params: &Value) -> Result<Value, String> {
    let harness = &host.ready_ref()?.harness;
    match method {
        "harness_extensions" => {
            let all = harness.extensions().map_err(said)?;
            json(ExtensionList {
                extensions: all.into_iter().map(entry).collect(),
            })
        }
        "harness_extension_review" => {
            let call: ExtensionReviewCall = args(params)?;
            let ask = match (call.source, call.id) {
                (Some(source), None) => core::Ask::Source(asked_source(source)?),
                (None, Some(id)) => core::Ask::Installed(id),
                _ => {
                    return Err(invalid(
                        "either a source or an installed extension is expected",
                    ))
                }
            };
            json(review(harness.extension_review(ask).map_err(said)?))
        }
        "harness_extension_install" => {
            let call: ExtensionInstall = args(params)?;
            let digest = digests(vec![call.digest])?.remove(0);
            let scope = call.scope.map(asked_scope).transpose()?;
            let installed = harness.extension_install(&call.review_id, &digest, scope);
            json(entry(installed.map_err(said)?))
        }
        "harness_extension_set" => {
            let call: ExtensionSet = args(params)?;
            let scope = call.scope.map(asked_scope).transpose()?;
            let set = harness.extension_set(&call.id, call.revision, call.enabled, scope);
            json(entry(set.map_err(said)?))
        }
        "harness_extension_remove" => {
            let call: ExtensionRemove = args(params)?;
            let removed = harness
                .extension_remove(&call.id, call.revision)
                .map_err(said)?;
            json(ExtensionRemoved { removed })
        }
        _ => Err("unknown method".into()),
    }
}

/// What a refusal of these calls may repeat of the request: the address, once it holds nobody's
/// password, its parts as git and ssh name them, and the folders. The user wrote them, and reads
/// in the refusal which one is wrong.
pub(crate) fn echoed(method: &str, params: &Value) -> Vec<String> {
    let mut echoed = Vec::new();
    let mut put = |text: &str| {
        if text.len() <= 4096 {
            echoed.push(text.to_owned());
        }
    };
    if method == "harness_extension_review" {
        let source = &params["source"];
        if let Some(url) = source["url"].as_str() {
            if orcharness_kernel_core::harness::extensions::address_is_public(url) {
                let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
                let (host, path) = rest.split_once(['/', ':']).unwrap_or((rest, ""));
                put(url);
                put(url.trim_end_matches('/'));
                put(host);
                put(host.rsplit('@').next().unwrap_or(host));
                put(path);
            }
        }
        for field in ["ref", "subdir", "path"] {
            source[field].as_str().into_iter().for_each(&mut put);
        }
    }
    if matches!(
        method,
        "harness_extension_install" | "harness_extension_set"
    ) {
        let projects = params["scope"]["projects"].as_array().into_iter().flatten();
        projects.filter_map(Value::as_str).for_each(put);
    }
    echoed
}

/// `error` with its code kept when the rest had to be hidden: a client goes by it.
pub(crate) fn with_code(told: &str, hidden: String) -> String {
    match told.split_once(':') {
        Some((code, _)) if code.starts_with("extension_") && !hidden.starts_with(code) => {
            format!("{code}: {hidden}")
        }
        _ => hidden,
    }
}

fn asked_source(source: ExtensionSource) -> Result<core::Source, String> {
    Ok(match source {
        ExtensionSource::Git {
            url,
            reference,
            subdir,
        } => core::Source::Git {
            url: url.trim().to_owned(),
            reference: reference.filter(|name| !name.is_empty()),
            folder: subdir
                .map(|folder| folder.trim_matches('/').to_owned())
                .filter(|folder| !folder.is_empty()),
        },
        ExtensionSource::Folder { path } => core::Source::Folder {
            path: PathBuf::from(dir_path(&path)?),
        },
    })
}

fn asked_scope(scope: ExtensionScope) -> Result<core::Scope, String> {
    Ok(match scope {
        ExtensionScope::All => core::Scope::All,
        ExtensionScope::Projects { projects } => core::Scope::Projects(
            projects
                .iter()
                .map(|project| dir_path(project).map(PathBuf::from))
                .collect::<Result<_, _>>()?,
        ),
    })
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

fn source(source: core::Source) -> ExtensionSource {
    match source {
        core::Source::Git {
            url,
            reference,
            folder,
        } => ExtensionSource::Git {
            url,
            reference,
            subdir: folder,
        },
        core::Source::Folder { path } => ExtensionSource::Folder { path: shown(&path) },
    }
}

fn scope(scope: core::Scope) -> ExtensionScope {
    match scope {
        core::Scope::All => ExtensionScope::All,
        core::Scope::Projects(projects) => ExtensionScope::Projects {
            projects: projects.iter().map(|project| shown(project)).collect(),
        },
    }
}

fn entry(view: core::ExtensionView) -> ExtensionEntry {
    let (state, why) = match view.state {
        core::State::Active => (ExtensionState::Active, None),
        core::State::Off => (ExtensionState::Off, None),
        core::State::Removing => (ExtensionState::Removing, None),
        core::State::Suspended(core::Altered::Copy) => {
            (ExtensionState::Suspended, Some(ExtensionSuspended::Copy))
        }
        core::State::Suspended(core::Altered::Index) => {
            (ExtensionState::Suspended, Some(ExtensionSuspended::Index))
        }
    };
    ExtensionEntry {
        id: view.id,
        name: view.name,
        version: view.version,
        digest: view.digest,
        source: source(view.source),
        commit: view.commit,
        scope: scope(view.scope),
        state,
        why,
        revision: view.revision,
        installed_ms: view.installed_ms,
        updated_ms: view.updated_ms,
        contents: view.contents.map(contents),
    }
}

fn review(review: core::Review) -> ExtensionReview {
    ExtensionReview {
        review_id: review.id,
        id: review.extension,
        digest: review.digest,
        source: source(review.source),
        commit: review.commit,
        files: review.files as u32,
        bytes: review.bytes as u64,
        contents: contents(review.contents),
        taken: review.taken,
        installed: review.installed.map(|installed| ExtensionInstalled {
            revision: installed.revision,
            digest: installed.digest,
            version: installed.version,
            commit: installed.commit,
            changes: installed.changes.map(changes),
        }),
        until_ms: review.until_ms,
    }
}

fn components(components: Vec<core::Component>) -> Vec<ExtensionComponent> {
    components.into_iter().map(component).collect()
}

fn changes(changes: core::Changes) -> ExtensionChanges {
    let file = |(path, change)| ExtensionFile {
        path,
        change: match change {
            core::FileChange::Added => ExtensionFileChange::Added,
            core::FileChange::Removed => ExtensionFileChange::Removed,
            core::FileChange::Changed => ExtensionFileChange::Changed,
        },
    };
    ExtensionChanges {
        added: components(changes.added),
        removed: components(changes.removed),
        changed: components(changes.changed),
        files: changes.files.into_iter().map(file).collect(),
    }
}

fn contents(contents: core::Contents) -> ExtensionContents {
    ExtensionContents {
        format: match contents.format {
            core::Format::AgentPlugins => ExtensionFormat::AgentPlugins,
            core::Format::ClaudeCode => ExtensionFormat::ClaudeCode,
            core::Format::Folders => ExtensionFormat::Folders,
        },
        name: contents.name,
        title: contents.title,
        version: contents.version,
        description: contents.description,
        author: contents.author,
        components: components(contents.components),
        ignored: contents.ignored.into_iter().map(ignored).collect(),
        warnings: contents.warnings.into_iter().map(warning).collect(),
    }
}

fn component(component: core::Component) -> ExtensionComponent {
    ExtensionComponent {
        kind: match component.kind {
            core::Kind::Server => ExtensionKind::Server,
            core::Kind::Skill => ExtensionKind::Skill,
            core::Kind::Command => ExtensionKind::Command,
        },
        name: component.name,
        description: component.description,
        path: component.path,
        user_only: component.user_only,
        not_with_bash: component.kernel_only,
        server: component.server.map(server),
    }
}

fn server(server: core::ServerView) -> ExtensionServer {
    let unpinned = |one| match one {
        core::Unpinned::Fetched => ExtensionUnpinned::Fetched,
        core::Unpinned::Container => ExtensionUnpinned::Container,
        core::Unpinned::Remote => ExtensionUnpinned::Remote,
        core::Unpinned::Data => ExtensionUnpinned::Data,
    };
    ExtensionServer {
        transport: server.transport.into(),
        command: server.command,
        folder: server.folder,
        url: server.url,
        host: server.host,
        variables: server.variables,
        environment: server
            .environment
            .into_iter()
            .map(|(name, value)| ExtensionVariable { name, value })
            .collect(),
        headers: server.headers,
        unpinned: server.unpinned.into_iter().map(unpinned).collect(),
        signed_in: server.signed_in,
    }
}

fn ignored(ignored: core::Ignored) -> ExtensionIgnored {
    use core::Why;
    ExtensionIgnored {
        kind: ignored.kind.into(),
        path: ignored.path,
        why: match ignored.why {
            Why::Agents => ExtensionWhy::Agents,
            Why::Hooks => ExtensionWhy::Hooks,
            Why::Programs => ExtensionWhy::Programs,
            Why::Unsupported => ExtensionWhy::Unsupported,
            Why::Moved => ExtensionWhy::Moved,
            Why::Name => ExtensionWhy::Name,
            Why::Taken => ExtensionWhy::Taken,
            Why::Header => ExtensionWhy::Header,
            Why::Arguments => ExtensionWhy::Arguments,
            Why::Subfolder => ExtensionWhy::Subfolder,
            Why::UserConfig => ExtensionWhy::UserConfig,
            Why::ClientValue => ExtensionWhy::ClientValue,
            Why::Outside => ExtensionWhy::Outside,
            Why::Declaration => ExtensionWhy::Declaration,
            Why::Layout => ExtensionWhy::Layout,
        },
        reason: ignored.reason,
    }
}

fn warning(warning: core::Warning) -> ExtensionWarning {
    use core::Notice;
    ExtensionWarning {
        notice: match warning.notice {
            Notice::UnknownField => ExtensionNotice::UnknownField,
            Notice::OtherManifest => ExtensionNotice::OtherManifest,
            Notice::Dependencies => ExtensionNotice::Dependencies,
            Notice::Packages => ExtensionNotice::Packages,
            Notice::SkillName => ExtensionNotice::SkillName,
            Notice::ClientValue => ExtensionNotice::ClientValue,
            Notice::DataFolder => ExtensionNotice::DataFolder,
            Notice::Unrun => ExtensionNotice::Unrun,
        },
        path: warning.path,
        text: warning.text,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use crate::rpc::dispatch;
    use crate::HarnessHost;
    use serde_json::{json, Value};
    use std::path::{Path, PathBuf};

    struct Place {
        _dir: tempfile::TempDir,
        data: PathBuf,
        package: PathBuf,
        mark: PathBuf,
    }

    fn place(on: bool) -> Place {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let (data, package) = (root.join("data"), root.join("tools"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(
            data.join("flags.json"),
            json!({ "extensions": on }).to_string(),
        )
        .unwrap();
        let mark = root.join("ran");
        let run = format!("#!/bin/sh\ntouch '{}'\n", mark.display());
        for (path, text) in [
            (
                ".claude-plugin/plugin.json",
                r#"{"name":"acme.tools","version":"1.0"}"#,
            ),
            (
                "skills/review/SKILL.md",
                "---\nname: review\ndescription: Reviews.\n---\nLook.\n",
            ),
            ("commands/release.md", "Release $ARGUMENTS.\n"),
            (
                ".mcp.json",
                r#"{"files":{"command":"./server","env":{"KEY":"${ACME_KEY}"}}}"#,
            ),
            ("hooks/hooks.json", "{}"),
            ("server", &run),
            ("bin/acme", &run),
        ] {
            let file = package.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, text).unwrap();
            if text == run {
                let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
                std::fs::set_permissions(&file, mode).unwrap();
            }
        }
        Place {
            _dir: dir,
            data,
            package,
            mark,
        }
    }

    fn folder(path: &Path) -> Value {
        json!({ "source": { "kind": "folder", "path": path } })
    }

    fn installed(host: &HarnessHost, package: &Path, scope: Value) -> Value {
        let review = dispatch(host, "harness_extension_review", folder(package)).unwrap();
        let install =
            json!({ "reviewId": review["reviewId"], "digest": review["digest"], "scope": scope });
        dispatch(host, "harness_extension_install", install).unwrap()
    }

    /// AC-103.1 by the contract.
    #[test]
    fn a_review_tells_everything_and_starts_nothing() {
        let place = place(true);
        let host = HarnessHost::open(place.data.clone());
        let status = dispatch(&host, "harness_status", json!({})).unwrap();
        assert_eq!(status["extensionsProtocol"], 1);
        let review = dispatch(&host, "harness_extension_review", folder(&place.package)).unwrap();
        let told = |list: &str, field: &str| -> Vec<Value> {
            let list = review["contents"][list].as_array().unwrap();
            list.iter().map(|one| one[field].clone()).collect()
        };
        assert_eq!(told("components", "kind"), ["server", "skill", "command"]);
        assert_eq!(
            told("components", "name"),
            [
                "ext_acme-tools_files",
                "acme-tools-review",
                "acme-tools-release"
            ]
        );
        assert_eq!(told("ignored", "why"), ["programs", "hooks"]);
        assert!(told("ignored", "reason")
            .iter()
            .all(|reason| reason.as_str().unwrap().len() > 10));
        let server = &review["contents"]["components"][0]["server"];
        assert_eq!(server["command"], json!(["./server"]));
        assert_eq!(server["variables"], json!(["ACME_KEY"]));
        assert_eq!(
            server["environment"],
            json!([{ "name": "KEY", "value": "${ACME_KEY}" }])
        );
        assert_eq!(review["contents"]["components"][2]["userOnly"], true);
        assert_eq!(
            review["source"],
            json!({ "kind": "folder", "path": place.package })
        );
        assert!(!place.mark.exists());
    }

    #[test]
    fn an_extension_is_installed_changed_and_removed_by_the_contract() {
        let place = place(true);
        let host = HarnessHost::open(place.data.clone());
        let project = place.data.parent().unwrap().join("project");
        std::fs::create_dir(&project).unwrap();
        let one = installed(
            &host,
            &place.package,
            json!({ "kind": "projects", "projects": [project] }),
        );
        assert_eq!(
            (&one["id"], &one["state"]),
            (&json!("acme-tools"), &json!("active"))
        );
        assert_eq!(
            one["scope"],
            json!({ "kind": "projects", "projects": [project] })
        );
        let list =
            || dispatch(&host, "harness_extensions", json!({})).unwrap()["extensions"].clone();
        assert_eq!(list(), json!([one]));
        // What a menu lists, in the project and beside it.
        let names = |folder: &Path| {
            let catalog = dispatch(&host, "harness_catalog", json!({ "folder": folder })).unwrap();
            let skills = catalog["skills"].as_array().unwrap().clone();
            let own = skills
                .into_iter()
                .filter(|skill| skill["source"] == "extension");
            own.map(|skill| (skill["name"].clone(), skill["userOnly"] == true))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&project),
            [
                (json!("acme-tools-release"), true),
                (json!("acme-tools-review"), false)
            ]
        );
        assert!(names(&place.package).is_empty());

        let set = json!({ "id": "acme-tools", "revision": one["revision"], "enabled": false });
        let off = dispatch(&host, "harness_extension_set", set.clone()).unwrap();
        assert_eq!(off["state"], "off");
        let stale = dispatch(&host, "harness_extension_set", set).unwrap_err();
        assert!(stale.starts_with("extension_revision: "), "{stale}");
        let gone = place.data.join("nowhere-to-be-found-at-all");
        let scope = json!({ "id": "acme-tools", "revision": off["revision"],
            "scope": { "kind": "projects", "projects": [gone] } });
        let error = dispatch(&host, "harness_extension_set", scope).unwrap_err();
        assert!(
            error.starts_with("extension_invalid: ") && error.contains("nowhere-to-be-found"),
            "{error}"
        );

        let review = dispatch(
            &host,
            "harness_extension_review",
            json!({ "id": "acme-tools" }),
        )
        .unwrap();
        assert_eq!(review["installed"]["digest"], review["digest"]);
        assert_eq!(
            review["installed"]["changes"],
            json!({ "added": [], "removed": [], "changed": [], "files": [] })
        );
        let remove = json!({ "id": "acme-tools", "revision": off["revision"] });
        for removed in [true, false] {
            let answer = dispatch(&host, "harness_extension_remove", remove.clone()).unwrap();
            assert_eq!(answer, json!({ "removed": removed }));
        }
        assert_eq!(list(), json!([]));
        assert!(!place.mark.exists());
    }

    /// A refusal names what the user wrote, but for an address that holds a password.
    #[test]
    fn a_refusal_keeps_its_code_and_hides_no_address() {
        let place = place(true);
        let host = HarnessHost::open(place.data.clone());
        let review = |source: Value| {
            dispatch(
                &host,
                "harness_extension_review",
                json!({ "source": source }),
            )
            .unwrap_err()
        };
        let error = review(
            json!({ "kind": "git", "url": "https://127.0.0.1:9/a-team/a-long-repository-name" }),
        );
        assert!(error.starts_with("extension_unreachable: "), "{error}");
        assert!(error.contains("a-long-repository-name"), "{error}");
        let error =
            review(json!({ "kind": "git", "url": "https://user:a-secret-password@example.com/x" }));
        assert!(
            error.starts_with("extension_invalid: ") && !error.contains("a-secret"),
            "{error}"
        );
        let error = review(json!({ "kind": "folder", "path": "/nowhere/to/be/found" }));
        assert!(error.starts_with("extension_invalid: "), "{error}");
        for wrong in [
            json!({}),
            json!({ "id": "a", "source": { "kind": "folder", "path": "/" } }),
        ] {
            let error = dispatch(&host, "harness_extension_review", wrong).unwrap_err();
            assert!(error.starts_with("extension_invalid: "), "{error}");
        }
        let hidden = super::with_code("extension_refused: x", "request refused".into());
        assert_eq!(hidden, "extension_refused: request refused");
    }

    #[test]
    fn off_the_flag_refuses_every_call() {
        let place = place(false);
        let host = HarnessHost::open(place.data.clone());
        let status = dispatch(&host, "harness_status", json!({})).unwrap();
        assert!(status.get("extensionsProtocol").is_none());
        let digest = "0".repeat(64);
        for (method, params) in [
            ("harness_extensions", json!({})),
            ("harness_extension_review", folder(&place.package)),
            (
                "harness_extension_install",
                json!({ "reviewId": "a", "digest": digest }),
            ),
            (
                "harness_extension_set",
                json!({ "id": "a", "revision": 1, "enabled": true }),
            ),
            (
                "harness_extension_remove",
                json!({ "id": "a", "revision": 1 }),
            ),
        ] {
            let error = dispatch(&host, method, params).unwrap_err();
            assert!(error.starts_with("extension_off: "), "{method}: {error}");
        }
        assert!(!place.data.join("extensions").exists());
    }
}
