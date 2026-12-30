//! The skills the user did not write (`extensionsProtocol`, `docs/agents/extensions.md`): those of
//! the project and those of the extensions. The Kernel beside this harness says which of them the
//! user agreed to, file by file with its digest; this daemon copies those files, and no other, in
//! the session's private data for the turn. Without its answer a session has the user's own skills
//! alone: a repository somebody cloned never brings instructions by itself.
//!
//! `/skill:name text`, for any skill, gives the model its text in the message. A command and a
//! skill kept to the user are not in the index, and reach the model that way only.

use super::*;
use crate::skills::{self as staged, Foreign};

/// How long a turn waits for them before it leaves without them.
const WAIT: Duration = Duration::from_secs(5);
/// The project declares skills, and nobody said that the user trusts them.
const UNTRUSTED: &str = "skills.untrusted";
/// An extension something else changed on the disk, as the Kernel journals its own.
const SUSPENDED: &str = "extension.suspended";
/// Of a text put in the message, as the Kernel cuts one.
const TEXT_LIMIT: usize = 256 * 1024;

impl Daemon {
    /// What the Kernel says of the skills of a session in `folder` (none without a project); why
    /// not, when no client reaches it or it is an older one.
    fn ask_skills(
        &self,
        id: &str,
        folder: Option<&Path>,
        gone: &mut dyn FnMut() -> bool,
    ) -> Answer {
        let mut request = json!({"op": "skills", "session": id});
        if let Some(folder) = folder {
            request["folder"] = json!(folder);
        }
        let deadline = Instant::now() + WAIT;
        self.ask_mcp(request, &mut || gone() || Instant::now() > deadline)
    }

    /// Puts beside the user's skills those the Kernel answers for the turn about to run, then
    /// opens `/skill:name` in its message. Nothing of it stops a turn: the thread says what it
    /// goes without.
    pub(super) fn offer_skills(
        &self,
        id: &str,
        turn: usize,
        run: &mut super::Turn,
        stopping: &AtomicBool,
    ) {
        let (project, offline) = {
            let state = self.state.lock().unwrap();
            let session = &state.sessions[id];
            let project = !session.origin.as_os_str().is_empty();
            (project.then(|| session.folder.clone()), session.offline)
        };
        let answered = self.ask_skills(id, project.as_deref(), &mut || {
            stopping.load(Ordering::Acquire)
        });
        if stopping.load(Ordering::Acquire) {
            return;
        }
        let given = answered.as_ref().map(staged::given).unwrap_or_default();
        let prompt = fs::read_to_string(&run.prompt_file).unwrap_or_default();
        let (called, words) = asked_skill(&prompt).unzip();
        let mut left: Vec<&Foreign> = Vec::new();
        // Whether the skill called is one of an extension, whose text asks for the words itself.
        let mut asks = false;
        for skill in &given {
            // Offline, the project's own skills are not the user's word.
            if offline && skill.extension.is_none() {
                continue;
            }
            if skill.command || (skill.user_only && called != Some(skill.name.as_str())) {
                left.push(skill);
                continue;
            }
            match staged::add(skill, &run.skills) {
                Ok(true) => {
                    run.foreign.push(run.skills.join(&skill.name));
                    if called == Some(skill.name.as_str()) {
                        asks = skill.extension.is_some();
                    }
                }
                // The user's own of that name wins.
                Ok(false) => {}
                Err(_) => self.say_changed(id, turn, skill),
            }
        }
        let suspended = answered
            .as_ref()
            .ok()
            .and_then(|said| said["suspended"].as_array());
        for one in suspended.into_iter().flatten() {
            self.say_suspended(id, turn, one);
        }
        if let Some(folder) = project.filter(|_| !offline) {
            let why = match &answered {
                Ok(said) if said["untrusted"] == true => Some("untrusted"),
                Ok(_) => None,
                Err(_) => Some("no_answer"),
            };
            if let Some(why) = why.filter(|_| staged::declares(&folder)) {
                self.say_untrusted(id, turn, why);
            }
        }
        let (Some(called), Some(words)) = (called, words) else {
            return;
        };
        // A command is called by its name as a skill is: one the user or the project has is theirs.
        let free = |name: &str| staged::taken(name, &run.skills).is_ok_and(|own| own.is_none());
        let command = left
            .iter()
            .find(|skill| skill.command && skill.name == called);
        let command = command
            .filter(|command| free(&command.name))
            .map(|command| {
                staged::command(command).inspect_err(|_| self.say_changed(id, turn, command))
            });
        let opened = match command {
            Some(text) => text.ok().map(|text| {
                let (text, filled) = crate::skill_arguments::fill(&text, words, TEXT_LIMIT);
                let head = format!("<command name=\"{called}\">\nThe user runs this command.\n\n");
                (format!("{head}{}\n</command>", cut(text.trim())), filled)
            }),
            None => staged::text(&run.skills, called).map(|(folder, text)| {
                let (text, filled) = match asks {
                    true => crate::skill_arguments::fill(&text, words, TEXT_LIMIT),
                    false => (text, false),
                };
                let path = folder.display();
                let head = format!(
                    "<skill name=\"{called}\" path=\"{path}\">\nThe user asked for this skill. Paths in it are relative to its folder, `{path}`.\n\n"
                );
                (format!("{head}{}\n</skill>", cut(text.trim())), filled)
            }),
        };
        // A name nobody has goes as it was written.
        let Some((block, filled)) = opened else {
            return;
        };
        let message = match filled || words.is_empty() {
            true => block,
            false => format!("{block}\n\n{words}"),
        };
        if os::private(OpenOptions::new().write(true).truncate(true))
            .open(&run.prompt_file)
            .and_then(|mut file| file.write_all(message.as_bytes()))
            .is_err()
        {
            run.admission_error = Some("Bash could not write the message of this turn".into());
        }
    }

    /// The skills a session in `folder` would have beside the user's, whose names are `taken`, for a
    /// menu.
    pub(super) fn listed_skills(
        &self,
        folder: Option<&Path>,
        taken: &HashSet<String>,
    ) -> Vec<Value> {
        let answered = self.ask_skills("catalog", folder, &mut || {
            self.ending.load(Ordering::Acquire)
        });
        let given = answered.as_ref().map(staged::given).unwrap_or_default();
        let project = given.iter().filter(|skill| skill.extension.is_none());
        let project: HashSet<String> = project.map(|skill| skill.name.clone()).collect();
        let free = given.into_iter().filter(|skill| {
            skill.extension.is_none()
                || !(taken.contains(&skill.name) || project.contains(&skill.name))
        });
        free.map(|skill| {
            let mut listed = json!({"name": skill.name, "description": skill.description,
                "source": if skill.extension.is_some() { "extension" } else { "project" }});
            if skill.user_only {
                listed["userOnly"] = json!(true);
            }
            listed
        })
        .collect()
    }

    fn say_untrusted(&self, id: &str, turn: usize, why: &str) {
        let text = match why {
            "untrusted" => {
                "This project's skills are not loaded: you have not trusted what it declares."
            }
            _ => "This project's skills are not loaded: no Kernel said whether you trust them.",
        };
        self.say_once(id, turn, UNTRUSTED, json!({"reason": why}), text);
    }

    fn say_suspended(&self, id: &str, turn: usize, one: &Value) {
        let name = one["name"].as_str().unwrap_or_default();
        let text = format!("Extension {name} changed on the disk: not loaded.");
        let said = json!({"id": one["id"], "name": name, "why": one["why"]});
        self.say_once(id, turn, SUSPENDED, said, &text);
    }

    /// A file of `skill` was not the one the user agreed to when it was copied.
    fn say_changed(&self, id: &str, turn: usize, skill: &Foreign) {
        match &skill.extension {
            Some(extension) => {
                let one = json!({"id": extension, "name": extension, "why": "copy"});
                self.say_suspended(id, turn, &one);
            }
            None => self.say_untrusted(id, turn, "untrusted"),
        }
    }

    /// [`Daemon::tell`], unless the thread was last told the same.
    fn say_once(&self, id: &str, turn: usize, kind: &str, said: Value, text: &str) {
        let told = {
            let state = self.state.lock().unwrap();
            let events = state
                .sessions
                .get(id)
                .map(|session| session.turn_events.as_slice());
            let same =
                |event: &&Value| event["kind"] == kind && event["payload"]["id"] == said["id"];
            let last = events.unwrap_or_default().iter().rfind(same);
            last.is_some_and(|event| event["payload"] == said)
        };
        if !told {
            self.tell(id, turn, kind, said, text);
        }
    }
}

/// The skill `/skill:name words` asks for, and the words.
fn asked_skill(prompt: &str) -> Option<(&str, &str)> {
    let asked = prompt.strip_prefix("/skill:")?;
    let (name, words) = asked.split_once(char::is_whitespace).unwrap_or((asked, ""));
    Some((name, words.trim()))
}

fn cut(text: &str) -> &str {
    let mut end = text.len().min(TEXT_LIMIT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
