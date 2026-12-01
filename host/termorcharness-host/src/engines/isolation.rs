//! Where the model of a session acts ([`Isolation`]): the single owner of that answer.
//!
//! A registry entry is either kernel-isolated (the model acts only through `run_code`)
//! or native (its own tools, outside the kernel: OpenCode's native driver). The task's
//! view, the window's engine list and the journal all read it here, and a connected
//! engine whose tools are not where its entry says is refused before any turn: no
//! session acting natively ever presents itself as kernel-isolated.
use super::{EngineChoice, Entry, DECLARATIVE, ENGINES, ENGINE_IDS};
use std::sync::LazyLock;
pub use termorcharness_rpc::session::Isolation;

/// The ids of the kernel-isolated entries: what a kernel-isolated session may start. An entry
/// behind a gate is never delegated to, whatever its flag.
static KERNEL_ENGINE_IDS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    ENGINES
        .iter()
        .filter(|entry| entry.isolation() == Isolation::Kernel && entry.gate.is_none())
        .map(|entry| entry.id)
        .collect()
});

/// What a native session may start: every engine but the native ACP agents on trial and the
/// entries behind a gate, which no session delegates to yet
/// (`docs/agents/acp-native-agents.md`, milestone 1).
static NATIVE_SESSION_ENGINE_IDS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    ENGINES
        .iter()
        .filter(|entry| !(entry.native && entry.trial) && entry.gate.is_none())
        .map(|entry| entry.id)
        .collect()
});

/// What a session on a declarative instance may start (`providers.declarative`, on
/// since it started): every kernel engine, and its own driver on its own instance, as
/// an OpenRouter session starts OpenRouter's. No other session is offered that driver.
static DECLARATIVE_SESSION_ENGINE_IDS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    let mut ids = KERNEL_ENGINE_IDS.clone();
    ids.push(DECLARATIVE.id);
    ids
});

impl Entry {
    pub(super) fn isolation(&self) -> Isolation {
        if self.native {
            Isolation::Native
        } else {
            Isolation::Kernel
        }
    }
}

impl EngineChoice {
    /// Where the model of a session on this engine acts.
    pub fn isolation(self) -> Isolation {
        self.0.isolation()
    }

    /// The engines a session on this one may start through `delegate`, `spawn_task` and
    /// `plan_tasks`. A kernel-isolated session never starts a native one: its tools
    /// would act outside the kernel (reading beyond the task's folder) and its report
    /// or result would come back into the isolated session. A native session keeps
    /// every engine of the registry.
    pub(crate) fn agent_engines(self) -> &'static [&'static str] {
        if self.id() == DECLARATIVE.id {
            return DECLARATIVE_SESSION_ENGINE_IDS.as_slice();
        }
        match self.isolation() {
            Isolation::Kernel => KERNEL_ENGINE_IDS.as_slice(),
            Isolation::Native => NATIVE_SESSION_ENGINE_IDS.as_slice(),
        }
    }

    /// The engines of the registry [`Self::agent_engines`] leaves out, which `delegate`
    /// and `spawn_task` refuse by name, saying why.
    pub(crate) fn withheld_engines(self) -> Vec<String> {
        let offered = self.agent_engines();
        ENGINE_IDS
            .iter()
            .filter(|id| !offered.contains(id))
            .map(|id| (*id).to_owned())
            .collect()
    }

    /// The isolation of a connected engine, checked against what it does: one that
    /// executes its own tools (`Engine::uses_native_tools`) is native, whatever its
    /// entry says. A mismatch refuses the session rather than mislabel it.
    pub(crate) fn confirm_isolation(self, native_tools: bool) -> Result<Isolation, String> {
        let declared = self.isolation();
        let actual = if native_tools {
            Isolation::Native
        } else {
            Isolation::Kernel
        };
        if declared == actual {
            Ok(declared)
        } else {
            Err(format!(
                "moteur {} refusé : ses outils ne sont pas là où le registre l’annonce \
                 ({declared:?} annoncé, {actual:?} constaté)",
                self.name()
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engines::ENGINE_IDS;

    #[test]
    fn only_the_native_drivers_act_outside_the_kernel() {
        for id in ENGINE_IDS.iter() {
            let engine = EngineChoice::parse(id).unwrap();
            let expected = if ["opencode", "agy"].contains(id) {
                Isolation::Native
            } else {
                Isolation::Kernel
            };
            assert_eq!(engine.isolation(), expected, "{id}");
        }
        assert_eq!(
            serde_json::to_value([Isolation::Kernel, Isolation::Native]).unwrap(),
            serde_json::json!(["kernel", "native"])
        );
    }

    /// Fail closed: an engine acting natively is never labelled kernel-isolated, and
    /// the other way round.
    #[test]
    fn an_engine_whose_tools_contradict_its_entry_is_refused() {
        let codex = EngineChoice::parse("codex").unwrap();
        let opencode = EngineChoice::parse("opencode").unwrap();
        assert_eq!(codex.confirm_isolation(false), Ok(Isolation::Kernel));
        assert_eq!(opencode.confirm_isolation(true), Ok(Isolation::Native));
        let refused = codex.confirm_isolation(true).unwrap_err();
        assert!(
            refused.contains("Codex") && refused.contains("Native"),
            "{refused}"
        );
        assert!(opencode.confirm_isolation(false).is_err());
    }

    /// A native tool that may carry data off the machine is a taint exit like
    /// `mcp.call`: in a tainted task its card is asked alone, never covered by a grant,
    /// and a refusal stays one. A native action that stays on the machine is not one,
    /// and an action this driver does not know counts as leaving.
    #[test]
    fn a_native_permission_that_may_leave_the_machine_is_a_taint_exit() {
        use termorcharness_core::permissions::{Evaluation, Rule};
        use termorcharness_core::taint::{guard, TaintSource};
        let tainted = [TaintSource::File {
            path: ".env".into(),
        }];
        let asked = |exit: bool, sources: &[TaintSource]| {
            let granted = Evaluation {
                rule: Rule::Ask,
                reason: None,
                groupable: true,
            };
            guard(exit, granted, sources)
        };
        for action in [
            "shell",
            "bash",
            "execute",
            "webfetch",
            "websearch",
            "browser",
            "subagent",
            "doom_loop",
            "github_create_issue",
            "unknown",
        ] {
            assert!(crate::opencode_native::can_leave(action), "{action}");
            assert!(!asked(true, &tainted).groupable, "{action}");
            assert!(asked(true, &[]).groupable, "untainted: {action}");
        }
        for action in [
            "read",
            "glob",
            "grep",
            "list",
            "edit",
            "write",
            "external_directory",
        ] {
            assert!(!crate::opencode_native::can_leave(action), "{action}");
            assert!(asked(false, &tainted).groupable, "{action}");
        }
        // A native tool is never one of the kernel's exits, which keep their own list.
        let shell = termorcharness_core::permissions::PermissionRequest {
            kind: termorcharness_core::permissions::RequestKind::Tool,
            name: "opencode.shell".into(),
            input: serde_json::json!({ "resources": ["*"] }),
        };
        assert!(!termorcharness_core::taint::is_exit(&shell));
    }
}
