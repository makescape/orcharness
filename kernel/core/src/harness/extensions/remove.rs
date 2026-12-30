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
        self.mcp.cut(&scope_of(id), STOPPING);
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

    /// Erases the sign-in of one service of the extension `id`, if it has one.
    pub(super) fn erase_extension_login(
        &self,
        id: &str,
        (name, address): &(String, String),
    ) -> Result<(), ExtensionError> {
        let Some(store) = &self.config.mcp_credentials else {
            return Ok(());
        };
        let names = crate::harness::mcp_servers::variable_names(address);
        let mut url = address.clone();
        for (variable, value) in self.config.mcp_variables.lookup(&names) {
            url = url.replace(&format!("${{{variable}}}"), &value);
        }
        // An address that does not read was never signed in to.
        let Ok(mut spec) = ServerSpec::remote(name, TransportKind::StreamableHttp, &url) else {
            return Ok(());
        };
        spec.credential_scope = scope_of(id);
        orcharness_kernel_mcp::logout(&**store, &spec)
            .map(drop)
            .map_err(|error| failed(crate::harness::shown::text(&error)))
    }
}
