//! ChatGPT: `codex app-server` reports each account and its rate limits, one
//! `CODEX_HOME` per account (`orcharness_kernel_engine_codex::accounts`).
use super::{codex_windows, now_ms, AccountView, Login, RuntimeView};
use crate::engines::{codex_account_config, codex_config, AccountId, EngineChoice};
use crate::programs::Choice;
use orcharness_kernel_engine_codex::accounts as codex_accounts;
use orcharness_kernel_engine_codex::auth;
use orcharness_kernel_engine_codex::{AppServer, CodexConfig, CODEX_VERSION};
use std::path::Path;

/// Codex's program on this machine (`programs`), looked for again when none was found.
fn program(data_dir: &Path) -> Option<Choice> {
    EngineChoice::parse("codex")
        .ok()?
        .program_rechecked(data_dir)
}

/// Codex as orcharness's own login of `account` runs it: the program chosen, on the
/// account's home, without the CLI's login, which orcharness never signs in or out.
fn own(data_dir: &Path, account: &AccountId) -> Result<CodexConfig, String> {
    codex_accounts::require_own(data_dir, account.as_str()).map_err(|e| e.to_string())?;
    Ok(codex_config(data_dir, program(data_dir).as_ref())?.own_account(data_dir, account.as_str()))
}

/// Same sign-in as `orcharness-kernel login`, where the account reads above run.
pub fn login_chatgpt(
    data_dir: &Path,
    account: &AccountId,
    login: &Login,
    on_url: impl Fn(&str) + Send + 'static,
) -> Result<(), String> {
    let config = own(data_dir, account)?;
    let mut server = config.connect().map_err(|e| e.to_string())?;
    sign_in(&mut server, login, on_url)?;
    if config.credentials_store.as_deref() == Some("file") {
        let file = config.codex_home.join("auth.json");
        if !file.symlink_metadata().is_ok_and(|info| info.is_file()) {
            return Err("Codex did not persist its sign-in in the account directory".into());
        }
        orcharness_kernel_platform::restrict_file(&file).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The daemon's sign-in helper runs outside the engine profile. A local client
/// can request a loopback callback even on Linux, or use a code on any device.
fn sign_in(server: &mut AppServer, login: &Login, on_url: impl Fn(&str)) -> Result<(), String> {
    if auth::account(server)
        .map_err(|e| e.to_string())?
        .is_chatgpt()
    {
        return Ok(());
    }
    auth::login_cancellable(
        server,
        login.method.map_or(auth::DEVICE_CODE_ONLY, |method| {
            method == orcharness_rpc::accounts::LoginMethod::Device
        }),
        auth::LOGIN_TIMEOUT,
        &login.cancelled,
        |prompt| match prompt {
            auth::LoginPrompt::Browser { url } => {
                login.set_url(url);
                on_url(url);
                let _ = orcharness_kernel_platform::open_https(url);
            }
            auth::LoginPrompt::DeviceCode { url, code } => {
                login.set_device_code(url, code);
                on_url(url);
            }
        },
        || login.clear_prompt(),
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Signs out the managed ChatGPT account identified by the engine's account book.
pub fn logout_chatgpt(data_dir: &Path, account: &AccountId) -> Result<(), String> {
    let mut server = own(data_dir, account)?
        .connect()
        .map_err(|e| e.to_string())?;
    auth::logout(&mut server).map_err(|e| e.to_string())
}

/// One account as Codex reports it on that account's home; the default one as
/// before the accounts (`codex-home`, else the CLI's login).
pub fn chatgpt(data_dir: &Path, account: &AccountId) -> AccountView {
    let program = program(data_dir);
    let runtime = program
        .as_ref()
        .map_or_else(|| RuntimeView::missing(CODEX_VERSION), RuntimeView::chosen);
    let named = Some(account.to_string());
    let failed = |error: String| AccountView {
        account: named.clone(),
        runtime: runtime.clone(),
        ..AccountView::failed("chatgpt", error)
    };
    // None that orcharness runs here: the card offers to install the validated version.
    if codex_config(data_dir, program.as_ref()).is_err() {
        return AccountView {
            error: None,
            ..failed(String::new())
        };
    }
    let config = match codex_account_config(data_dir, account, program.as_ref()) {
        Ok(config) => config,
        Err(e) => return failed(e),
    };
    let mut server = match config.connect() {
        Ok(server) => server,
        Err(e) => return failed(e.to_string()),
    };
    let account = match auth::account(&mut server) {
        Ok(account) => account,
        Err(e) => return failed(e.to_string()),
    };
    if !account.is_chatgpt() {
        return AccountView {
            connected: false,
            error: None,
            ..failed(String::new())
        };
    }
    let (windows, error) = match auth::rate_limits(&mut server) {
        Ok(limits) => (codex_windows(&limits), None),
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    AccountView {
        provider: "chatgpt",
        account: named,
        connected: true,
        email: account.email,
        organization: None,
        plan: account.plan,
        windows,
        observed_at_ms: Some(now_ms()),
        live: true,
        error,
        borrowed: server.borrows_cli_login(),
        runtime,
        connections: None,
        configured: None,
        note: None,
        sign_in_command: None,
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::accounts::DeviceCode;
    use std::sync::Mutex;

    const URL: &str = "https://auth.openai.com/codex/device";

    fn fake(script: &str) -> Option<AppServer> {
        let Some(python) = orcharness_kernel_python::find_python() else {
            orcharness_kernel_sandbox::testing::skip("the fake app-server requires Python 3");
            return None;
        };
        let mut command = std::process::Command::new(python);
        command.args(["-c", script]);
        Some(AppServer::spawn(command).unwrap())
    }

    #[test]
    fn a_completed_login_requires_the_requested_chatgpt_account() {
        let Some(mut server) = fake(&FAKE.replace("signed_in = True", "signed_in = False")) else {
            return;
        };
        let login = Login::default();
        assert!(sign_in(&mut server, &login, |_| {}).is_err());
        assert!(login.device_code().is_none());
    }

    #[test]
    fn an_unrelated_completion_cannot_finish_the_chatgpt_login() {
        let Some(mut server) = fake(&FAKE.replace("signed_in = True", r#"send({"method":"account/login/completed", "params":{"loginId":None, "success":False}})
        signed_in = True"#)) else {return};
        let login = Login::default();
        sign_in(&mut server, &login, |_| {}).unwrap();
    }

    #[test]
    fn a_malformed_device_prompt_never_reaches_diagnostics() {
        let Some(mut server) = fake(&FAKE.replace("verificationUrl", "missing")) else {
            return;
        };
        let login = Login::default();
        let error = sign_in(&mut server, &login, |_| panic!("unexpected prompt")).unwrap_err();
        assert!(!error.contains("ABCD-1234") && !error.contains(URL));
    }

    /// app-server as the sign-in sees it: signed out until a login by device code
    /// completes; any other request is refused, a browser login included.
    const FAKE: &str = r#"
import json, sys
signed_in = False
def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "account/read":
        account = {"type": "chatgpt", "email": "user@example.test", "planType": "pro"} if signed_in else None
        send({"id": request["id"], "result": {"account": account, "requiresOpenaiAuth": True}})
    elif method == "account/login/start" and request["params"]["type"] == "chatgptDeviceCode":
        send({"id": request["id"], "result": {"type": "chatgptDeviceCode", "loginId": "L1",
              "verificationUrl": "https://auth.openai.com/codex/device", "userCode": "ABCD-1234"}})
        signed_in = True
        send({"method": "account/login/completed", "params": {"loginId": "L1", "success": True}})
    elif "id" in request:
        send({"id": request["id"], "error": {"code": -32601, "message": method}})
"#;

    /// On Linux the window's sign-in asks for a device code and keeps it for
    /// `harness_login_device_code`, before its URL reaches `on_url`, until ChatGPT
    /// authorizes it: then the code and the link are spent and read nothing.
    #[test]
    fn a_linux_sign_in_asks_for_a_device_code_and_keeps_it_for_the_window() {
        let Some(mut server) = fake(FAKE) else { return };
        let login = Login::default();
        let seen = Mutex::new(Vec::new());
        sign_in(&mut server, &login, |url| {
            assert_eq!(login.url().as_deref(), Some(url));
            seen.lock()
                .unwrap()
                .push((url.to_owned(), login.device_code()))
        })
        .unwrap();
        let code = DeviceCode {
            url: URL.into(),
            code: "ABCD-1234".into(),
        };
        assert_eq!(
            seen.into_inner().unwrap(),
            vec![(URL.to_owned(), Some(code.clone()))]
        );
        assert_eq!(login.device_code(), None);
        assert_eq!(login.url(), None);
    }
}
