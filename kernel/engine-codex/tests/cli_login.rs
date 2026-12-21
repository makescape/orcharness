//! Live check of the borrowed login: needs a ChatGPT login of the Codex CLI.
//! `cargo test -p orcharness-kernel-engine-codex --test cli_login -- --ignored`
use orcharness_kernel_engine_codex::{auth, CodexConfig, EngineSandbox};

#[test]
#[ignore = "reads the ChatGPT account of the CLI"]
fn a_sandboxed_app_server_uses_the_login_of_the_cli_without_keeping_it() {
    let root = orcharness_kernel_platform::default_data_dir();
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(root).unwrap();
    let mut config = CodexConfig::isolated(dir.path()).with_cli_login();
    config.sandbox = Some(EngineSandbox::default());

    let mut server = config.connect().unwrap();

    assert!(server.borrows_cli_login());
    assert!(auth::account(&mut server).unwrap().is_chatgpt());
    assert!(auth::rate_limits(&mut server).is_ok());
    assert!(!config.codex_home.join("auth.json").exists());
}
