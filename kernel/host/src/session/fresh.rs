//! One explicit message on a new provider conversation, without changing
//! the task, folder, permissions, engine, account or visible history.
use super::*;
use crate::attachments::RequestIdentity;
use orcharness_kernel_core::flags::Flag;
use orcharness_kernel_core::harness::FreshContext;
use orcharness_rpc::session::FreshContextGuard;

pub(crate) fn supported(flags: &Flags) -> bool {
    !orcharness_kernel_sandbox::HOST_BUILD && flags.on(Flag::ClaudeSdk)
}

pub(crate) struct Request {
    pub guard: FreshContextGuard,
    pub identity: RequestIdentity,
    pub turn: Turn,
}

impl Request {
    pub(crate) fn admit(
        &self,
        queue: &queue::Queue,
        task_id: &str,
        bound: &providers::Bound,
    ) -> Result<(String, bool), String> {
        let guard = FreshContext {
            turn: self.guard.expected_turn,
            created: (self.guard.expected_created, self.guard.expected_created_ms),
            account: bound.account.as_str(),
            instance: bound.id.as_str(),
        };
        queue.accept(task_id, &self.turn, &self.identity, None, Some(guard))
    }

    pub(super) fn admit_open(
        &self,
        queue: &queue::Queue,
        shared: &Shared,
        task: &Task,
        engine: &LiveEngine,
    ) -> Result<Option<String>, String> {
        let mut admission = shared.admission.lock().unwrap_or_else(|p| p.into_inner());
        admission.between_turns = false;
        if admission.closing
            || admission.queued != 0
            || admission.code_mode
            || admission.ephemeral
            || task.has_rlm_jobs()
            || engine.has_workers()
            || !engine.execution_confirmed_stopped()
            || !engine.supports_fresh()
        {
            return Err("fresh context requires an idle isolated Claude SDK session".into());
        }
        let (choice, bound) = engine.running();
        if choice.id() != "claude" {
            return Err("fresh context requires the current Claude engine".into());
        }
        queue
            .harness
            .check_conversation(task)
            .map_err(|e| e.to_string())?;
        let (id, created) = self.admit(queue, &task.id, bound)?;
        if !created {
            return Ok(None);
        }
        admission.queued += 1;
        let mut view = shared.view();
        view.state = TaskState::Running;
        view.error = None;
        Ok(Some(id))
    }
}

impl Session {
    pub(crate) fn send_fresh(
        &self,
        request: Request,
    ) -> Result<Receiver<Result<(), String>>, String> {
        self.between_turns(|answer| Command::Fresh(Box::new(request), answer))
    }
}
