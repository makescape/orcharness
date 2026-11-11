//! Task-bound native questions and interruption. No cross-machine session handles.
use super::server::Server;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex, Weak,
    },
};
struct Link {
    session: String,
    server: Weak<Server>,
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    inbox: Option<String>,
    forms: HashMap<String, Value>,
}
static LINKS: LazyLock<Mutex<HashMap<String, Link>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
fn key(data: &Path, task: &str) -> String {
    format!("{}|{task}", data.display())
}
pub fn bind(
    data: &Path,
    task: &str,
    session: &str,
    server: &Arc<Server>,
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    if let Ok(mut links) = LINKS.lock() {
        links.insert(
            key(data, task),
            Link {
                session: session.into(),
                server: Arc::downgrade(server),
                active,
                stop,
                inbox: None,
                forms: HashMap::new(),
            },
        );
    }
}
pub fn unbind(data: &Path, task: &str, session: &str) {
    if let Ok(mut links) = LINKS.lock() {
        let k = key(data, task);
        if links.get(&k).is_some_and(|l| l.session == session) {
            links.remove(&k);
        }
    }
}
pub fn created(data: &Path, task: &str, form: Value) -> Result<(), String> {
    let id = form["id"]
        .as_str()
        .filter(|s| valid_id(s, "frm_"))
        .ok_or("question OpenCode sans identifiant valide")?
        .to_owned();
    if !form["fields"].is_array() {
        return Err("question OpenCode sans champs".into());
    }
    let mut links = LINKS
        .lock()
        .map_err(|_| "questions OpenCode verrouillées")?;
    let link = links
        .get_mut(&key(data, task))
        .ok_or("session native absente")?;
    if form["sessionID"].as_str() != Some(&link.session) {
        return Err("question d’une autre session OpenCode".into());
    }
    link.forms.insert(id, form);
    Ok(())
}
pub fn admitted(data: &Path, task: &str, id: &str) {
    if let Ok(mut links) = LINKS.lock() {
        if let Some(link) = links.get_mut(&key(data, task)) {
            link.inbox = Some(id.into());
        }
    }
}
pub fn settled(data: &Path, task: &str, id: &str) {
    if let Ok(mut links) = LINKS.lock() {
        if let Some(link) = links.get_mut(&key(data, task)) {
            link.forms.remove(id);
        }
    }
}
pub fn valid_id(id: &str, prefix: &str) -> bool {
    id.starts_with(prefix)
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
pub use escape_rpc::opencode::Questions;
impl crate::HarnessHost {
    pub fn opencode_questions(&self, task: &str) -> Result<Questions, String> {
        let data = &self.ready_ref()?.data_dir;
        let links = LINKS
            .lock()
            .map_err(|_| "questions OpenCode verrouillées")?;
        Ok(Questions {
            forms: links
                .get(&key(data, task))
                .filter(|l| l.active.load(Ordering::Acquire))
                .map(|l| l.forms.values().cloned().collect())
                .unwrap_or_default(),
        })
    }
    pub fn opencode_question_reply(
        &self,
        task: &str,
        id: &str,
        answer: Option<Value>,
    ) -> Result<(), String> {
        if !valid_id(id, "frm_") {
            return Err("identifiant de question invalide".into());
        }
        let ready = self.ready_ref()?;
        let (server, session) = {
            let links = LINKS
                .lock()
                .map_err(|_| "questions OpenCode verrouillées")?;
            let link = links
                .get(&key(&ready.data_dir, task))
                .filter(|l| l.active.load(Ordering::Acquire) && l.forms.contains_key(id))
                .ok_or("question terminée ou session inactive")?;
            (
                link.server.upgrade().ok_or("serveur OpenCode fermé")?,
                link.session.clone(),
            )
        };
        let path = format!("/api/session/{session}/form/{id}");
        match &answer {
            Some(value) if value.is_object() => {
                server.call(
                    reqwest::Method::POST,
                    &format!("{path}/reply"),
                    Some(json!({"answer":value})),
                )?;
            }
            Some(_) => return Err("réponse structurée attendue".into()),
            None => {
                server.call(reqwest::Method::DELETE, &path, None)?;
            }
        }
        settled(&ready.data_dir, task, id);
        ready
            .harness
            .record_engine_fact(
                task,
                "opencode",
                "form_answered",
                json!({"formId":id,"answer":answer}),
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}
pub fn interrupt(data: &Path, task: &str) -> Result<bool, String> {
    let target = {
        let links = LINKS.lock().map_err(|_| "sessions natives verrouillées")?;
        links
            .get(&key(data, task))
            .filter(|l| l.active.load(Ordering::Acquire))
            .and_then(|l| {
                l.server
                    .upgrade()
                    .map(|s| (s, l.session.clone(), l.inbox.clone(), l.stop.clone()))
            })
    };
    if let Some((server, session, inbox, stop)) = target {
        if let Some(id) = inbox {
            server.call(
                reqwest::Method::DELETE,
                &format!("/api/session/{session}/inbox/{id}"),
                None,
            )?;
        }
        server.call(
            reqwest::Method::POST,
            &format!("/api/session/{session}/interrupt"),
            Some(json!({})),
        )?;
        stop.store(true, Ordering::Release);
        Ok(true)
    } else {
        Ok(false)
    }
}
