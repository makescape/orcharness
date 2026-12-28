//! Raw protocol regressions for signal inheritance, independent of any sandbox.
//! These tests do not select or weaken a production sandbox backend.
#![cfg(unix)]
use std::process::Command;

fn protocol_case(name: &str) {
    let python = orcharness_kernel_python::find_python()
        .expect("Python 3 required for interrupt regressions");
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/interrupt_protocol.py");
    let output = Command::new(python)
        .args(["-I", "-B", script, &format!("InterruptProtocol.{name}")])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    eprintln!("{}", String::from_utf8_lossy(&output.stdout));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Ran 1 test"));
}

#[test]
fn inherited_ignored_sigint_interrupts_a_busy_cell() {
    protocol_case("test_ignored_at_launch_interrupts_busy_cell");
}

#[test]
fn inherited_ignored_sigint_wakes_sleep_twice_and_keeps_state() {
    protocol_case("test_ignored_at_launch_wakes_sleep_twice_and_keeps_state");
}

#[test]
fn a_signal_mask_inherited_at_launch_blocks_nothing_in_the_kernel() {
    protocol_case("test_blocked_at_launch_still_wakes_sleep_and_blocks_nothing");
}

#[test]
fn default_sigint_still_wakes_sleep() {
    protocol_case("test_default_at_launch_still_wakes_sleep");
}

#[test]
fn a_loop_in_an_imported_module_is_interrupted_and_keeps_state() {
    protocol_case("test_a_loop_in_an_imported_module_is_interrupted_and_keeps_state");
}

#[test]
fn one_interrupt_raises_once() {
    protocol_case("test_one_interrupt_raises_once");
}

#[test]
fn an_interrupt_between_receiving_and_starting_a_cell_skips_only_that_cell() {
    protocol_case("test_interrupt_while_queued");
}

#[test]
fn a_late_interrupt_cannot_reach_the_next_cell() {
    protocol_case("test_late_interrupt");
}

#[test]
fn a_cell_raising_sigint_still_gets_keyboard_interrupt() {
    protocol_case("test_a_cell_raising_sigint_still_gets_keyboard_interrupt");
}

#[test]
fn a_cell_can_still_ignore_sigint() {
    protocol_case("test_a_cell_can_still_ignore_sigint");
}
