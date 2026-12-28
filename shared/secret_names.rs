//! What makes a file secret by its name alone. Compiled into the Kernel, where naming one taints
//! a task (`taint.rs`), and into Orcharness Bash: neither host writes one in a folder of the
//! user's, nor keeps a copy of it.

/// `.env.example` and its kind describe variables, they hold none.
pub const ENV_TEMPLATES: &[&str] = &["example", "sample", "template", "dist", "defaults"];
/// Secret stores known by their name alone.
pub const DOT_NAMES: &[&str] = &[
    ".npmrc",
    ".pypirc",
    ".netrc",
    ".git-credentials",
    ".pgpass",
    ".htpasswd",
    ".dockercfg",
    "credentials.json",
];
/// Names that are also common words in code: secret only as part of a path
/// (`~/.aws/credentials`, `.ssh/id_rsa`).
pub const PATH_NAMES: &[&str] = &[
    "credentials",
    "_netrc",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
];
/// Key and certificate stores.
pub const EXTENSIONS: &[&str] = &["pem", "p12", "pfx", "jks", "keystore"];
/// Paths of the home that hold secrets whatever their files are called: folders, or
/// a file of tokens. A toolchain is refused under them (`harness::config::toolchain`),
/// an image shown from one of the folders taints, and a sandboxed kernel that reads
/// the home (Linux, issue #179) can read none of them (`harness::task::build_task`).
pub const SECRET_STORES: [&str; 24] = [
    // SSH keys, and the hosts they reach.
    ".ssh",
    // Cloud and cluster credentials.
    ".aws",
    ".kube",
    // Private keys and the agent's sockets.
    ".gnupg",
    // Registry logins (`config.json`).
    ".docker",
    // The GitHub CLI's token.
    ".config/gh",
    // The macOS keychains.
    "Library/Keychains",
    // The GNOME keyring's files (the Secret Service's store).
    ".local/share/keyrings",
    // Logins of the engines a user signs in to outside orcharness: Claude Code
    // (`orcharness-kernel-engine-claude`, `accounts.rs`), Codex (`orcharness-kernel-engine-codex`,
    // `auth.rs`), OpenCode and Grok.
    ".claude/.credentials.json",
    ".codex/auth.json",
    ".local/share/opencode/auth.json",
    ".grok/auth.json",
    // Browser profiles: cookies, saved passwords and session tokens of every site.
    ".mozilla",
    ".config/google-chrome",
    ".config/chromium",
    ".config/BraveSoftware",
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/Firefox",
    // Passwords that git, curl and psql send for the user.
    ".netrc",
    ".git-credentials",
    ".pgpass",
    // An MCP server's token, and a folder of the user's `.env` files of tokens.
    ".config/opentrack",
    ".config/secrets",
    // The former CLI config can contain login settings.
    ".termorcli",
];

/// The longest path a source or a card names.
pub const MAX_PATH: usize = 200;

/// Whether `path` (`a/b/.env`, `C:\x\id_rsa`) is a file marked secret.
pub fn is_secret_path(path: &str) -> bool {
    let path = path.trim_end_matches(['/', '\\']);
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    secret_name(name, true)
}

/// The same for one name; `in_path`: it is a component of a path, not a word of some text.
pub fn secret_name(name: &str, in_path: bool) -> bool {
    let name = name.to_ascii_lowercase();
    if name == ".env" {
        return true;
    }
    if let Some(suffix) = name.strip_prefix(".env.") {
        return !suffix.is_empty() && !ENV_TEMPLATES.contains(&suffix);
    }
    if DOT_NAMES.contains(&name.as_str()) || (in_path && PATH_NAMES.contains(&name.as_str())) {
        return true;
    }
    match name.rsplit_once('.') {
        Some((stem, extension)) => !stem.is_empty() && EXTENSIONS.contains(&extension),
        None => false,
    }
}

/// `path` as a source names it, when it is a file marked secret or lies in a
/// secret store (`.ssh/screen.png`, `C:\Users\me\.aws\shot.png`).
pub fn secret_location(path: &str) -> Option<String> {
    let parts: Vec<String> = path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != ".")
        .map(str::to_ascii_lowercase)
        .collect();
    let folders = &parts[..parts.len().saturating_sub(1)];
    let in_store = SECRET_STORES.iter().any(|store| {
        let store: Vec<String> = store.split('/').map(str::to_ascii_lowercase).collect();
        folders
            .windows(store.len())
            .any(|window| window == store.as_slice())
    });
    (in_store || is_secret_path(path)).then(|| path.chars().take(MAX_PATH).collect())
}
