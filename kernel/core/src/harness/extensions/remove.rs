//! An extension removed: marked first, so that a stopped process goes on with it at its next
//! launch, then its servers stopped, its sign-ins, its copies and its data erased, then its
//! entry. What a server wrote elsewhere on the machine is not known here.
use super::index::{erase, step, COPIES};
use super::{failed, scope_of, ExtensionError, State};
use crate::harness::Harness;
use orcharness_kernel_mcp::{ServerSpec, TransportKind};
use std::time::Duration;

/// How long the servers have to stop: the whole sequence of one, and a margin.
const STOPPING: Duration = Duration::from_secs(6);

impl Harness {
    /// Removes `id`, read at `revision`: whether it was there. A session keeps its turn: its
    /// calls to these servers fail, and its next message no longer has the rest.
    pub fn extension_remove(&self, id: &str, revision: u64) -> Result<bool, ExtensionError> {
        self.extensions_on()?;
        let Some(mut index) = self.extension_index()? else {
            return Ok(false);
        };
        let Some(entry) = index.find(id) else {
            return Ok(false);
        };
        if entry.state != State::Removing {
            if entry.revision != revision {
                return Err(ExtensionError::Revision);
            }
            let mut entry = entry.clone();
            entry.state = State::Removing;
            entry.updated = super::now_ms();
            index.put(entry);
            index.write()?;
        }
        drop(index);
        step("removing");
        self.finish_removal(id)?;
        Ok(true)
    }

    /// Everything of `id`, whose entry says its removal has begun. Asked again after a failure or
    /// a stop, it goes on where it was.
    pub(super) fn finish_removal(&self, id: &str) -> Result<(), ExtensionError> {
        // Nothing starts one any more: the entry is no longer active.
        let servers = self.mcp.cut(&scope_of(id), STOPPING);
        self.stop_extension_hooks(id, None)?;
        if !servers {
            return Err(ExtensionError::Failed(
                "a server of this extension was told to stop and still runs. Nothing of it was \
                 erased, and it does not start again. Try again"
                    .into(),
            ));
        }
        step("stopped");
        let Some(mut index) = self.extension_index()? else {
            return Ok(());
        };
        let Some(entry) = index
            .find(id)
            .filter(|entry| entry.state == State::Removing)
        else {
            return Ok(());
        };
        for service in &entry.services {
            self.erase_extension_login(id, service)?;
        }
        step("signed-out");
        erase(&index.root.join(COPIES).join(id)).map_err(failed)?;
        step("copies-erased");
        erase(&self.extension_data(id)).map_err(failed)?;
        step("data-erased");
        self.forget_reviews_of(&index.root, id);
        index.entries.retain(|entry| entry.id != id);
        index.write()
    }

    /// What names the sign-in of one service of the extension `id`; none for an address that does
    /// not read, which was never signed in to.
    fn extension_login(&self, id: &str, (name, address): &(String, String)) -> Option<ServerSpec> {
        let names = crate::harness::mcp_servers::variable_names(address);
        let mut url = address.clone();
        for (variable, value) in self.config.mcp_variables.lookup(&names) {
            url = url.replace(&format!("${{{variable}}}"), &value);
        }
        let mut spec = ServerSpec::remote(name, TransportKind::StreamableHttp, &url).ok()?;
        spec.credential_scope = scope_of(id);
        Some(spec)
    }

    /// Whether one service of the extension `id` has a sign-in kept; none when that is not known.
    pub(super) fn extension_signed_in(&self, id: &str, service: &(String, String)) -> Option<bool> {
        let store = self.config.mcp_credentials.as_ref()?;
        match self.extension_login(id, service) {
            Some(spec) => orcharness_kernel_mcp::signed_in(&**store, &spec).ok(),
            None => Some(false),
        }
    }

    /// Erases the sign-in of one service of the extension `id`, if it has one.
    pub(super) fn erase_extension_login(
        &self,
        id: &str,
        service: &(String, String),
    ) -> Result<(), ExtensionError> {
        let Some(store) = &self.config.mcp_credentials else {
            return Ok(());
        };
        let Some(spec) = self.extension_login(id, service) else {
            return Ok(());
        };
        orcharness_kernel_mcp::logout(&**store, &spec)
            .map(drop)
            .map_err(|error| failed(crate::harness::shown::text(&error)))
    }
}
