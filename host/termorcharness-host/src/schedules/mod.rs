//! RETIRED(wp6): schedules are deleted. Nothing reads `schedules.json` to start a task any
//! more; only the handlers of `harness_schedules` and `harness_schedules_save` stay, behind
//! the flag `schedules`, until WP6 removes that RPC surface and this module.
#![allow(dead_code)] // RETIRED(wp6)
mod file;
mod rule;

use crate::HarnessHost;
use termorcharness_core::flags::Flag;

pub use file::SCHEDULES_FILE;

/// Failed starts in a row after which a schedule stopped, still shown to a window.
pub const MAX_FAILURES: u32 = 3;

impl HarnessHost {
    /// RETIRED(wp6): the schedules of this machine, for a window (`harness_schedules`).
    pub fn schedules(&self) -> Result<termorcharness_rpc::modules::Schedules, String> {
        let ready = self.ready_ref()?;
        crate::modules::require(&ready.flags, Flag::Schedules, "planifications")?;
        Ok(file::view(&ready.data_dir))
    }

    /// RETIRED(wp6): replaces the schedules, checked whole first. Nothing runs them.
    pub fn save_schedules(
        &self,
        save: termorcharness_rpc::modules::SchedulesSave,
    ) -> Result<termorcharness_rpc::modules::Schedules, String> {
        let ready = self.ready_ref()?;
        crate::modules::require(&ready.flags, Flag::Schedules, "planifications")?;
        file::save(&ready.data_dir, &save.schedules)?;
        Ok(file::view(&ready.data_dir))
    }
}
