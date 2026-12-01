//! What « Réglages » does for an engine outside its sessions: install its program (Codex, or
//! an ACP agent's release), and for an ACP agent whose entry says how (OpenCode) the
//! connections of its providers. A provider signs in from a terminal of the user's,
//! where its key is typed in the agent's own prompt and never crosses termorcharness; termorcharness
//! only lists the connections (`harness_account`) and removes one.
//!
//! On an SSH machine the same calls run there (`rpc`), but no terminal opens on it: the
//! machine writes its login script and returns its path, and the window opens a terminal
//! on the PC that runs it through the user's own `ssh -t` (`connection_login_terminal`).
use crate::engines::EngineChoice;
use crate::HarnessHost;
use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;
use termorcharness_engine_acp::AcpConfig;

pub use termorcharness_rpc::accounts::TerminalLogin;

impl HarnessHost {
    /// Installs the pinned program of `engine` and returns once it is over. One
    /// installation at a time on a machine; `cancel_install` stops it.
    pub fn install_engine(
        &self,
        engine: EngineChoice,
        on_progress: impl Fn(u64, Option<u64>),
    ) -> Result<(), String> {
        let engine = engine.runtime();
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        if ready.installing.swap(true, Ordering::SeqCst) {
            return Err("installation déjà en cours".into());
        }
        ready.install_cancelled.store(false, Ordering::SeqCst);
        let result = engine.install(&ready.data_dir, &ready.install_cancelled, &on_progress);
        if let Ok(program) = &result {
            self.prune_runtime(engine, program);
        }
        ready.installing.store(false, Ordering::SeqCst);
        result.map(|_| ())
    }

    /// Once a copy is installed, the older ones and abandoned `.part` of the engine go
    /// (decided the 08/11/2026). A session of this process only ever runs the copy just
    /// installed, the validated version; still, none is removed while a session of the
    /// engine is open, nor while a turn could start a sub-agent on it: the next
    /// installation removes them then. A failure is said, never the installation's.
    fn prune_runtime(&self, engine: EngineChoice, program: &Path) {
        let Ok(ready) = self.ready_ref() else {
            return;
        };
        if let Err(busy) = self.refuse_removal_while_used(engine) {
            eprintln!(
                "[termorcharness] anciennes copies de {} gardées : {busy}",
                engine.name()
            );
            return;
        }
        for failed in crate::programs::prune(&ready.data_dir, engine.id(), program) {
            eprintln!("[termorcharness] {failed}");
        }
    }

    /// Writes the login script of an ACP agent and opens it in a terminal.
    pub fn engine_login_terminal(&self, engine: EngineChoice) -> Result<TerminalLogin, String> {
        self.engine_login_terminal_with(engine, termorcharness_platform::terminal::open_script)
    }

    /// Writes the login script of an ACP agent without opening anything: on an SSH machine,
    /// whose terminal is the PC's, the window runs `script` through `ssh -t`.
    pub fn engine_login_script(&self, engine: EngineChoice) -> Result<TerminalLogin, String> {
        self.engine_login_terminal_with(engine, |_| Ok(None))
    }

    /// The same, with `open` for the terminal: the tests never open a window.
    pub(crate) fn engine_login_terminal_with(
        &self,
        engine: EngineChoice,
        open: impl FnOnce(&Path) -> io::Result<Option<String>>,
    ) -> Result<TerminalLogin, String> {
        let ready = self.ready_ref()?;
        let agent = engine.agent_setup()?;
        let script = AcpConfig::new(agent, &ready.data_dir)
            .login_script()
            .map_err(|e| format!("script de connexion non écrit : {e}"))?;
        let (terminal, error) = match open(&script.path) {
            Ok(terminal) => (terminal, None),
            Err(e) => (None, Some(format!("terminal non ouvert : {e}"))),
        };
        let path = script
            .path
            .to_str()
            .ok_or("chemin du script de connexion non UTF-8")?
            .to_owned();
        Ok(TerminalLogin {
            terminal,
            command: script.command,
            error,
            script: path,
        })
    }

    /// Removes one connection of an ACP agent's provider, as its own list names it. A
    /// session of the agent already at work keeps what its process loaded.
    pub fn engine_sign_out(
        &self,
        engine: EngineChoice,
        provider: &str,
        credential: &str,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let agent = engine.agent_setup()?;
        AcpConfig::new(agent, &ready.data_dir).sign_out(provider, credential)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// OpenCode, a kernel engine driven over ACP, signs its providers in from its own
    /// terminal, in its folder of the data directory.
    #[test]
    fn opencode_signs_in_from_its_own_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let engine = EngineChoice::parse("opencode").unwrap();
        let login = host
            .engine_login_terminal_with(engine, |script| {
                assert!(script.is_file(), "{}", script.display());
                Ok(None)
            })
            .unwrap();
        assert!(login.error.is_none(), "{:?}", login.error);
        assert!(
            Path::new(&login.script).starts_with(dir.path().join("acp/opencode")),
            "{}",
            login.script
        );
    }

    #[test]
    fn only_an_agent_with_a_setup_signs_in_from_a_terminal_or_out() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        for engine in ["codex", "claude"] {
            let engine = EngineChoice::parse(engine).unwrap();
            let refused = host
                .engine_login_terminal_with(engine, |_| panic!("aucun terminal"))
                .unwrap_err();
            assert!(refused.contains("ne se règle pas"), "{refused}");
            assert!(host.engine_sign_out(engine, "a", "b").is_err());
        }
        let claude = EngineChoice::parse("claude").unwrap();
        let refused = host.install_engine(claude, |_, _| {}).unwrap_err();
        assert!(refused.contains("ne s’installe pas"), "{refused}");
    }
}
