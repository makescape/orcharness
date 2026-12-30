//! Real kernel, real sandbox, real git. Skipped (with a message) when the
//! platform has no sandbox backend or no Python 3 is installed.

mod bench;
mod budget;
mod checkpoints;
mod declared_agents;
#[cfg(unix)]
#[path = "../support/executable.rs"]
mod executable_fixture;
mod explicit_messages;
mod goal;
mod image_taint;
mod images;
mod jobs;
mod journal;
mod kernel;
mod kernel_limits;
mod live_deltas;
mod modes_agents;
#[cfg(target_os = "macos")]
mod network;
mod offline;
#[cfg(unix)]
mod org_policy;
mod own_files;
mod permissions;
#[cfg(feature = "orchestration")]
mod plans;
mod problem_report;
mod publish_rebase;
mod python_env;
mod refusals;
#[cfg(unix)]
mod roots;
mod rules;
#[cfg(feature = "orchestration")]
mod runtime;
mod search_mcp;
mod secret_values;
mod secret_written;
mod skills;
mod stop;
mod sub_agent_limit;
mod sub_agent_web;
mod support;
#[cfg(feature = "orchestration")]
mod systems;
mod taint;
mod tool_call_limit;
mod web_access;
#[cfg(feature = "orchestration")]
mod workers;
