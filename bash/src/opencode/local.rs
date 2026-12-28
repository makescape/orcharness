//! An opt-in, loopback-only model in the user's OpenCode data directory. No OpenCode
//! configuration document is imported. The login remains in OpenCode's own database.
use crate::os::preview::Dir;
use serde_json::{Value, json};
use std::path::Path;

const FILE: &str = "orcharness-local.json";
pub(super) const PROVIDER: &str = "orcharness-local";
const INVALID: &str = "Check OpenCode's data directory (owner-only writes) and private \
    orcharness-local.json (mode 0600, port, model, context and output).";

pub(super) struct Local {
    pub port: u16,
    model: String,
    context: u64,
    output: u64,
}

impl Local {
    pub fn id(&self) -> String {
        format!("{PROVIDER}/{}", self.model)
    }

    pub fn add_to(&self, settings: &mut Value) {
        settings["model"] = self.id().into();
        settings["providers"][PROVIDER] = json!({
            "name": "Orcharness Local",
            "package": "aisdk:@ai-sdk/openai-compatible",
            "settings": {"baseURL": format!("http://127.0.0.1:{}/v1", self.port)},
            "models": {(self.model.as_str()): {
                "name": self.model,
                "capabilities": {"tools":true,"input":["text"],"output":["text"]},
                "limit": {"context":self.context,"output":self.output},
            }},
        });
    }
}

pub(super) fn select(local: Option<&Local>, requested: &str) -> Result<Option<String>, String> {
    if let Some(local) = local
        && (requested.is_empty() || requested == local.id())
    {
        return Ok(Some(local.id()));
    }
    if requested.starts_with("orcharness-local/") {
        return Err("The requested local OpenCode model is not configured.".into());
    }
    Ok(None)
}

pub(super) fn load(data: &Path) -> Result<Option<Local>, String> {
    let dir = data.join("opencode");
    match dir.join(FILE).symlink_metadata() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(INVALID.into()),
        Ok(_) => {}
    }
    let bytes = Dir::root(&dir)
        .and_then(|d| d.private_settings(FILE, 4096))
        .map_err(|_| INVALID)?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    let port = v["port"].as_u64().ok_or(INVALID)?;
    let model = v["model"].as_str().ok_or(INVALID)?;
    let context = v["context"].as_u64().ok_or(INVALID)?;
    let output = v["output"].as_u64().ok_or(INVALID)?;
    if v.as_object().is_none_or(|o| o.len() != 4)
        || !(1024..=65535).contains(&port)
        || !(1024..=1_048_576).contains(&context)
        || !(1..context).contains(&output)
        || !model
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || model.len() > 128
        || !model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b':'))
    {
        return Err(INVALID.into());
    }
    Ok(Some(Local {
        port: port as u16,
        model: model.to_owned(),
        context,
        output,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};

    fn setup() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonicalize().unwrap();
        fs::create_dir(data.join("opencode")).unwrap();
        (dir, data)
    }

    fn put(data: &Path, text: &str) {
        let file = data.join("opencode").join(FILE);
        let mut f = crate::os::private(fs::OpenOptions::new().write(true).create_new(true))
            .open(&file)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    const PROFILE: &str = r#"{"port":19279,"model":"qwen3-06b","context":8192,"output":512}"#;

    #[test]
    fn only_a_declared_local_provider_in_the_login_folder() {
        let (_dir, data) = setup();
        fs::write(data.join("opencode/opencode.json"), PROFILE).unwrap();
        assert!(load(&data).unwrap().is_none());
        put(&data, PROFILE);
        let local = load(&data).unwrap().expect("explicit local profile");
        let mut settings = json!({"permissions":[{"resource":"*","effect":"deny"}]});
        local.add_to(&mut settings);
        assert_eq!(settings["model"], "orcharness-local/qwen3-06b");
        assert_eq!(
            settings["providers"]["orcharness-local"]["settings"],
            json!({"baseURL":"http://127.0.0.1:19279/v1"})
        );
        assert_eq!(settings["permissions"][0]["effect"], "deny");
        assert!(settings.get("plugins").is_none());
        assert_eq!(local.port, 19279);
        assert_eq!(select(Some(&local), "").unwrap(), Some(local.id()));
        assert_eq!(select(Some(&local), &local.id()).unwrap(), Some(local.id()));
        assert!(select(Some(&local), "other/model").unwrap().is_none());
        assert!(select(Some(&local), "orcharness-local/unlisted").is_err());
        assert!(select(None, &local.id()).is_err());
        assert!(select(None, "").unwrap().is_none());
    }

    #[test]
    fn refuse_secrets_plugins_urls_and_invalid_limits() {
        for bad in [
            PROFILE.replace("19279", "65536"),
            PROFILE.replace("19279", "80"),
            PROFILE.replace("8192", "512"),
            PROFILE.replace("512", "0"),
            PROFILE.replace("qwen3-06b", "other/model"),
            PROFILE.replace("qwen3-06b", "{env:SECRET}"),
            PROFILE.replace('}', r#","apiKey":"private"}"#),
            PROFILE.replace('}', r#","plugins":["untrusted"]}"#),
            PROFILE.replace('}', r#","baseURL":"https://example.invalid"}"#),
            " ".repeat(4097) + PROFILE,
        ] {
            let (_dir, data) = setup();
            put(&data, &bad);
            assert!(load(&data).is_err());
        }
    }

    #[test]
    fn refuse_replaced_or_shared_local_settings() {
        let (_dir, data) = setup();
        let path = data.join("opencode").join(FILE);
        put(&data, PROFILE);
        let alias = data.join("second");
        fs::hard_link(&path, &alias).unwrap();
        assert!(load(&data).is_err());
        fs::remove_file(&path).unwrap();
        crate::os::link(&alias, &path).unwrap();
        assert!(load(&data).is_err());
    }
}
