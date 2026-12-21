//! A machine that had a deleted feature's flag set still opens its host: the retired
//! names of `flags.json` and of `ORCHARNESS_KERNEL_FLAGS` are left out, never an error.
//! A binary of its own, as it sets the variable for its whole process. The flags load
//! before the harness opens: a machine without a sandbox answers why, never a flag.
use orcharness_kernel_core::flags::FLAGS_ENV;
use orcharness_kernel_host::HarnessHost;
use serde_json::json;

#[test]
fn retired_flags_in_the_file_and_the_variable_still_let_the_host_open() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("flags.json"),
        json!({ "plan.auto-advance": true, "quota.wait": false }).to_string(),
    )
    .unwrap();
    std::env::set_var(FLAGS_ENV, "review.loop=on,kernel.rlm_state,search.grep=on");
    let host = HarnessHost::open(dir.path().to_path_buf());
    let status = orcharness_kernel_host::rpc::dispatch(&host, "harness_status", json!({})).unwrap();
    let reason = status["reason"].as_str().unwrap_or_default();
    assert!(!reason.contains("flag"), "{status}");
    if status["available"] != true {
        // No sandbox on this machine: the host stopped after its flags, on that alone.
        assert!(reason.contains("sandbox"), "{status}");
        return;
    }
    let flags = orcharness_kernel_host::rpc::dispatch(&host, "harness_flags", json!({})).unwrap();
    let names: Vec<&str> = flags
        .as_array()
        .unwrap()
        .iter()
        .map(|flag| flag["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"search.grep"));
    for retired in [
        "plan.auto-advance",
        "quota.wait",
        "review.loop",
        "kernel.rlm_state",
    ] {
        assert!(!names.contains(&retired), "{retired}");
    }
}
