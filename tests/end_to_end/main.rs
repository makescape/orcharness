//! Real kernel, real sandbox, real git. Skipped (with a message) when the
//! platform has no sandbox backend or no Python 3 is installed.

mod bench;
mod budget;
mod checkpoints;
mod declared_agents;
mod explicit_messages;
mod goal;
mod image_taint;
mod images;
mod journal;
mod kernel;
mod kernel_limits;
mod live_deltas;
#[cfg(feature = "orchestration")]
mod mail;
mod modes_agents;
mod native_memory;
mod permissions;
#[cfg(feature = "orchestration")]
mod plan_combine;
#[cfg(feature = "orchestration")]
mod plans;
mod publish_rebase;
mod python_env;
mod refusals;
mod rlm;
mod rules;
#[cfg(feature = "orchestration")]
mod runtime;
mod search_mcp;
mod secret_values;
mod secret_written;
mod skills;
mod stop;
#[cfg(feature = "orchestration")]
mod stop_mail;
mod sub_agent_limit;
mod support;
#[cfg(feature = "orchestration")]
mod systems;
mod taint;
mod tool_call_limit;
mod web_access;
#[cfg(feature = "orchestration")]
mod worker_projects;
#[cfg(feature = "orchestration")]
mod workers;
