//! Real kernel, real sandbox, real git. Skipped (with a message) when the
//! platform has no sandbox backend or no Python 3 is installed.

mod bench;
mod budget;
mod checkpoints;
mod declared_agents;
mod image_taint;
mod images;
mod journal;
mod kernel;
mod kernel_limits;
mod modes_agents;
mod permissions;
mod plans;
mod python_env;
mod rules;
mod runtime;
mod search_mcp;
mod secret_values;
mod secret_written;
mod skills;
mod support;
mod taint;
mod workers;
