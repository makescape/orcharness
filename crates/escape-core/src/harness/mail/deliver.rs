use super::{Harness, HarnessError, Task};
use crate::taint::TaintSource;

impl Harness {
    /// Read the coordinator's durable CURRENT mode on the worker's own thread.
    /// This boundary only narrows: later coordinator changes never widen a worker.
    pub(in crate::harness) fn enforce_mail_ceiling(
        &self,
        task: &mut Task,
    ) -> Result<(), HarnessError> {
        use crate::permissions::PermissionMode;
        if !self.mail_enabled() {
            return Ok(());
        }
        let Some(coordinator) = &task.coordinator else {
            return Ok(());
        };
        let events = self.journal.task_events(coordinator)?;
        let ceiling = super::super::resume::journaled_mode(&events);
        let rank = |mode| match mode {
            PermissionMode::Plan => 0,
            PermissionMode::Ask => 1,
            PermissionMode::Auto => 2,
            PermissionMode::Full => 3,
        };
        if rank(task.mode) > rank(ceiling) {
            self.set_mode(task, ceiling)?;
        }
        Ok(())
    }

    /// The recipient's thread owns its taint. Restore it before any engine action,
    /// including native tools; the journal is never used as a lossy mail recap.
    pub(in crate::harness) fn deliver_mail(
        &self,
        task: &mut Task,
        consigne: &str,
    ) -> Result<(String, Vec<String>), HarnessError> {
        let messages = self.pending_mail(&task.id)?;
        if !messages.is_empty() {
            self.enforce_mail_ceiling(task)?;
        }
        let mut prompt = String::new();
        let mut ids = Vec::new();
        for message in messages {
            if message.tainted {
                let source = if task.coordinator.as_deref() == Some(message.from.as_str()) {
                    TaintSource::Coordinator {
                        task: message.from.clone(),
                    }
                } else {
                    TaintSource::Worker {
                        task: message.from.clone(),
                    }
                };
                self.taint(&task.id, task.turn, &mut task.taint, source, &message.id)?;
                for source in &message.sources {
                    self.taint(
                        &task.id,
                        task.turn,
                        &mut task.taint,
                        source.clone(),
                        &message.id,
                    )?;
                }
            }
            prompt.push_str(super::heading(&message.kind));
            prompt.push_str(&format!(
                "[{} from {}]\n{}\n\n",
                message.id, message.from, message.text
            ));
            ids.push(message.id);
        }
        prompt.push_str(consigne);
        Ok((prompt, ids))
    }
}
