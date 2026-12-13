//! The sub-agents running in a turn, by turn and tool call, so that `harness_interrupt_agent`
//! can stop one of them without stopping the turn.
use super::{Harness, HarnessError, TurnControl};
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

struct RunningAgent {
    tool_id: String,
    flag: Arc<AtomicBool>,
}

type Key = (u32, String);

#[derive(Clone, Default)]
pub(super) struct ActiveAgents(Arc<Mutex<HashMap<Key, RunningAgent>>>);

pub(super) struct Registration {
    agents: ActiveAgents,
    key: Key,
    pub flag: Arc<AtomicBool>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.agents.running().remove(&self.key);
    }
}

impl ActiveAgents {
    fn running(&self) -> MutexGuard<'_, HashMap<Key, RunningAgent>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(super) fn register(&self, turn: u32, id: &str, tool_id: &str) -> Registration {
        let key = (turn, id.to_owned());
        let flag = Arc::new(AtomicBool::new(false));
        self.running().insert(
            key.clone(),
            RunningAgent {
                tool_id: tool_id.into(),
                flag: flag.clone(),
            },
        );
        Registration {
            agents: self.clone(),
            key,
            flag,
        }
    }
}

impl Harness {
    /// Requests interruption of the matching live sub-agent and reports whether it was found.
    pub fn interrupt_agent(
        &self,
        task_id: &str,
        control: &TurnControl,
        turn: u32,
        id: &str,
    ) -> Result<bool, HarnessError> {
        let active = control.agents.running();
        let Some(agent) = active.get(&(turn, id.into())) else {
            return Ok(false);
        };
        if !agent.flag.load(Ordering::SeqCst) {
            self.record(
                task_id,
                Some(turn),
                "agent.interrupt_requested",
                json!({
                    "agentId": id, "toolId": agent.tool_id, "by": "user",
                }),
            )?;
            agent.flag.store(true, Ordering::SeqCst);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{HarnessConfig, NullSink};
    use crate::permissions::{Decision, StaticApprover};

    #[test]
    fn only_the_selected_live_agent_is_interrupted() {
        let data = tempfile::tempdir().unwrap();
        let harness = Harness::open(
            HarnessConfig::new(data.path()),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let turn = TurnControl::default();
        let chosen = turn.agents.register(3, "delegate-1", "delegate");
        let sibling = turn.agents.register(3, "delegate-2", "delegate");
        assert!(!harness
            .interrupt_agent("task", &turn, 2, "delegate-1")
            .unwrap());
        assert!(harness
            .interrupt_agent("task", &turn, 3, "delegate-1")
            .unwrap());
        assert!(chosen.flag.load(Ordering::SeqCst));
        assert!(!sibling.flag.load(Ordering::SeqCst));
        assert!(!turn.blocks_admission());
        drop(chosen);
        assert!(!harness
            .interrupt_agent("task", &turn, 3, "delegate-1")
            .unwrap());
        let events = harness.journal().task_events("task").unwrap();
        assert_eq!(events[0].kind, "agent.interrupt_requested");
        assert_eq!(events[0].payload["agentId"], "delegate-1");
    }
}
