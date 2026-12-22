//! A closed kernel leaves no AppContainer profile. Alone in its test binary:
//! it watches a directory that every other kernel of the machine writes to.
#![cfg(windows)]
use orcharness_kernel::kernel::{self, KernelConfig, KernelSupervisor};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

fn profiles() -> HashSet<PathBuf> {
    let packages = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("Packages");
    std::fs::read_dir(packages)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("orcharness.kernel."))
        })
        .collect()
}

#[test]
fn a_clean_shutdown_releases_the_appcontainer_profile() {
    let Some(python) = kernel::find_python() else {
        eprintln!("skipped: no Python 3 found");
        return;
    };
    use orcharness_kernel::sandbox::testing;
    let data = tempfile::Builder::new()
        .prefix(&testing::sandbox_test_prefix())
        .tempdir_in(testing::sandbox_temp_root())
        .unwrap();
    let worktree = data.path().join("worktrees").join("t");
    std::fs::create_dir_all(&worktree).unwrap();
    let mut kernel = KernelSupervisor::new(KernelConfig {
        python,
        python_env: None,
        task_id: "t".into(),
        worktree,
        runtime_dir: data.path().join("runtime"),
        scratch_dir: data.path().join("scratch"),
        denied_roots: vec![],
        extra_directories: Vec::new(),
        readable_roots: vec![],
        home: None,
        write_denied: vec![],
        git_protected: false,
        windows_guard: false,
        linux_absent_guard: None,
        tool_dirs: vec![],
        sandboxed: true,
        read_only: false,
        confined_in_container: false,
        exec_timeout: Duration::from_secs(30),
        interrupt_grace: Duration::from_millis(500),
        startup_timeout: Duration::from_secs(30),
        limits: kernel::KernelLimits::NONE,
        helpers: Vec::new(),
        retained_outputs: None,
        network: None,
        package_cache: None,
        login_path: true,
        git_identity: None,
        audit: None,
    });

    let before = profiles();
    kernel.ensure_started().unwrap().unwrap();
    let created: Vec<PathBuf> = profiles().difference(&before).cloned().collect();
    assert!(!created.is_empty(), "the kernel's profile was not created");

    kernel.shutdown();
    let left = profiles();
    assert!(
        created.iter().all(|path| !left.contains(path)),
        "profile still there: {created:?}"
    );
}
