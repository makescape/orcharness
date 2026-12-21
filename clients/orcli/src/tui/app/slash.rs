//! Inline completions and whole lines (paste, history, aliases) take the same
//! command path. Direct keyboard actions still use App::command.
use super::dialog::{ArgumentRequest, Arguments};
use super::{
    dialog, edit_line, App, Choice, Confirmation, Dialog, Editor, KeyAction, KeyEvent, PickerKind,
};

impl App {
    pub(super) fn submit_slash(&mut self) -> bool {
        let line = self.editor.expanded();
        let (name, args) = dialog::slash_parts(line.trim_start());
        let args = args.unwrap_or_default();
        if let Some(id) = dialog::command_of(name) {
            if line.contains('\n') && !matches!(id, "goal" | "btw" | "add-dir") {
                return false;
            }
            self.editor.take();
            self.open_slash_command(id, args);
        } else {
            let name = name.trim_start_matches('/').to_lowercase();
            let command = if self.custom_commands().contains_key(&name) {
                format!("custom:{name}")
            } else if self.prompt_named(&name).is_some() {
                format!("mcp:{name}")
            } else {
                return false;
            };
            self.editor.take();
            self.open_arguments(command, args);
        }
        true
    }

    pub(super) fn open_slash_choice(&mut self, choice: &Choice) {
        if let Some(id) = dialog::command_of(&choice.id) {
            self.open_slash_command(id, "");
        } else if choice
            .id
            .strip_prefix("custom:")
            .and_then(dialog::command_of)
            .is_some()
        {
            self.dialog = Some(Dialog::Notice {
                title: tr!("Custom command", "Commande personnalisée"),
                message: tr!("built-in name reserved", "nom intégré réservé").to_owned(),
            });
        } else {
            self.open_arguments(choice.id.clone(), "");
        }
    }

    pub(super) fn open_slash_command(&mut self, id: &'static str, args: &str) {
        let args = args.trim_end();
        self.flash = None;
        let explicit_code_mode = id == "codemode" && !args.is_empty();
        if (self.deleting_active() && id != "quit")
            || (!self.command_available(id) && !explicit_code_mode)
            || (id == "codemode" && args.is_empty() && self.task.is_some() && !self.closed)
        {
            return self.execute_slash(id);
        }
        match id {
            "codemode" if !args.is_empty() => {
                match args.to_ascii_lowercase().as_str() {
                    "on" => self.set_code_mode(true),
                    "off" => self.set_code_mode(false),
                    _ => self.flash(tr!(
                        "Use /codemode on or /codemode off",
                        "Utilise /modecode on ou /modecode off"
                    )),
                }
                self.show_command_error(dialog::command_title(id));
            }
            "add-dir" | "btw" | "goal" | "export" => {
                self.open_arguments(id.to_owned(), args);
            }
            "find" => {
                self.open_find();
                self.dialog = Some(Dialog::Find);
                if let Some(find) = &mut self.find {
                    find.editor.set(args.to_owned());
                    find.seek = true;
                }
            }
            "copy" => {
                self.copy_answer(true);
                self.show_command_error(dialog::command_title(id));
            }
            // The first undo already has a detailed warning. Later ones still need
            // an explicit choice when started with a slash.
            "undo"
                if !self
                    .task
                    .as_ref()
                    .is_some_and(|task| self.undo_confirmed.contains(task)) =>
            {
                self.execute_slash(id);
            }
            "new" | "undo" | "redo" | "compact" | "plan" | "init" | "apply" | "details"
            | "sidebar" | "vim" | "codemode" | "update" | "editor" | "quit" => {
                let title = dialog::command_title(id);
                let message = match id {
                    "codemode" if self.code_mode() => tr!(
                        "Turn off Code Mode for the next session?",
                        "Désactiver Code Mode pour la prochaine session ?"
                    ).to_owned(),
                    "codemode" => tr!(
                        "Enable Code Mode to filter command output before it reaches the model? Permissions stay the same.",
                        "Activer Code Mode pour filtrer les résultats avant leur envoi au modèle ? Les permissions restent identiques."
                    ).to_owned(),
                    "plan" if self.settings.mode == super::PLAN => tr!(
                        "Leave plan mode and allow changes on the next turn?",
                        "Quitter le mode plan et autoriser les changements au prochain tour ?"
                    )
                    .to_owned(),
                    "plan" => tr!(
                        "Use read-only plan mode for the next turn?",
                        "Passer en mode plan en lecture seule pour le prochain tour ?"
                    )
                    .to_owned(),
                    "new" => tr!(
                        "Leave this conversation and start a new one?",
                        "Quitter cette conversation et en commencer une nouvelle ?"
                    )
                    .to_owned(),
                    "quit" => tr!("Quit orcli?", "Quitter orcli ?").to_owned(),
                    _ => trf!("Run /{id}?", "Exécuter /{id} ?"),
                };
                self.dialog = Some(Dialog::Confirm {
                    title,
                    message,
                    picker: None,
                    action: Confirmation::Command(id),
                });
            }
            _ => {
                self.execute_slash(id);
                if let Some(Dialog::Rename { input, .. }) = &mut self.dialog {
                    if !args.is_empty() {
                        input.set(args.to_owned());
                    }
                }
                if id == "resume" && self.settings.resume.is_some() && self.dialog.is_none() {
                    self.sessions_modal = true;
                    self.dialog = Some(Dialog::LoadingSessions);
                }
                if dialog::value_kind(id).is_some() {
                    if !args.is_empty() {
                        self.select_argument(args);
                    } else if let Some(Dialog::Picker(picker)) = &mut self.dialog {
                        picker.quick = !dialog::direct_dialog(id);
                    }
                }
            }
        }
    }

    fn select_argument(&mut self, value: &str) {
        let normalized = self.context_argument(value);
        let value = normalized.as_deref().unwrap_or(value);
        if let Some(Dialog::Picker(picker)) = &mut self.dialog {
            if picker.kind == PickerKind::Model {
                picker.model_argument = true;
                self.refresh_model_picker();
            }
        }
        let Some(Dialog::Picker(picker)) = &self.dialog else {
            return;
        };
        // An identifier wins over a display name shared by several choices.
        let selected = picker
            .choices
            .iter()
            .find(|row| row.id.eq_ignore_ascii_case(value))
            .or_else(|| {
                picker
                    .choices
                    .iter()
                    .find(|row| row.label.to_lowercase() == value.to_lowercase())
            });
        if selected.is_none()
            && matches!(picker.kind, PickerKind::Context | PickerKind::AutoCompact)
        {
            let message = if picker.kind == PickerKind::Context {
                tr!(
                    "Choose a listed context window or auto.",
                    "Choisir une fenêtre proposée ou auto."
                )
            } else if self
                .model_entry()
                .is_some_and(|model| model["autoCompact"] == "sdk")
            {
                tr!(
                    "Use auto, off or a token count from 100k to 1000k.",
                    "Utiliser auto, off ou un nombre de jetons entre 100k et 1000k."
                )
            } else {
                tr!(
                    "Choose a supported threshold within this model’s usable context.",
                    "Choisir un seuil compatible avec le contexte utilisable du modèle."
                )
            };
            self.dialog = Some(Dialog::Notice {
                title: picker.title,
                message: message.to_owned(),
            });
            return;
        }
        if let Some(row) = selected {
            // Use the same action as Enter in the picker. Models with controls
            // still open their settings draft before applying the selection.
            let (kind, choice) = (picker.kind, row.clone());
            // Direct context changes skip the picker's new-thread warning.
            let previous = (matches!(kind, PickerKind::Context | PickerKind::AutoCompact)
                && self.task.is_some()
                && self
                    .model_entry()
                    .is_some_and(|m| m["autoCompact"] == "thread"))
            .then(|| self.current_context());
            self.dialog = None;
            self.pick(kind, choice);
            if previous.is_some_and(|old| old != self.current_context()) {
                self.flash(tr!(
                    "The next message starts a new thread with a recap.",
                    "Le prochain message ouvrira un nouveau fil avec un résumé."
                ));
            }
        } else if let Some(Dialog::Picker(picker)) = &mut self.dialog {
            picker.filter = value.to_owned();
            picker.selected = 0;
        }
    }

    pub(super) fn cancel_session_listing(&mut self) {
        self.sessions_asked.set(self.sessions_asked.get() + 1);
        self.settings.resume = None;
        self.sessions_loading = false;
        self.dialog = None;
    }

    pub(super) fn execute_slash(&mut self, id: &'static str) {
        self.flash = None;
        self.command(id);
        self.show_command_error(dialog::command_title(id));
    }

    pub(super) fn show_command_error(&mut self, title: &'static str) {
        if self.dialog.is_none() && !self.toast {
            if let Some((message, _)) = self.flash.take() {
                self.dialog = Some(Dialog::Notice { title, message });
            }
        }
    }

    fn open_arguments(&mut self, command: String, args: &str) {
        let mut input = Editor::default();
        input.set(args.to_owned());
        let hint = if let Some(name) = command.strip_prefix("mcp:") {
            self.prompt_named(&name.to_lowercase())
                .map_or_else(String::new, |prompt| {
                    prompt
                        .arguments
                        .iter()
                        .map(|(name, required)| {
                            if *required {
                                format!("<{name}>")
                            } else {
                                format!("[{name}]")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
        } else {
            dialog::slash_argument(&command)
                .unwrap_or(tr!("[arguments]", "[arguments]"))
                .to_owned()
        };
        self.dialog = Some(Dialog::Arguments(Arguments {
            command,
            input,
            hint,
            error: None,
            waiting: None,
        }));
    }

    pub(super) fn arguments_key(&mut self, action: Option<KeyAction>, key: KeyEvent) {
        let Some(Dialog::Arguments(form)) = &mut self.dialog else {
            return;
        };
        match action {
            Some(KeyAction::Cancel) => {
                if matches!(form.waiting, Some(ArgumentRequest::Prompt(_))) {
                    self.prompt_pending = None;
                }
                self.dialog = None;
            }
            _ if form.waiting.is_some() => {}
            Some(KeyAction::Submit) => self.submit_arguments(),
            _ => edit_line(&mut form.input, &mut form.error, action, key),
        }
    }

    fn submit_arguments(&mut self) {
        let Some(Dialog::Arguments(mut form)) = self.dialog.take() else {
            return;
        };
        self.flash = None;
        form.error = None;
        let args = form.input.text();
        let command = &form.command;
        match command.as_str() {
            "btw" => self.side_question(args.trim()),
            "goal" => {
                let asked = self.goal_asked;
                self.goal_command(args);
                if self.goal_asked != asked {
                    form.waiting = Some(ArgumentRequest::Goal);
                }
            }
            "add-dir" => {
                self.add_directory(args);
            }
            "export" => {
                if self.export(args) {
                    form.waiting = Some(ArgumentRequest::Export(self.exports));
                }
            }
            _ => {
                let found = if let Some(name) = command.strip_prefix("custom:") {
                    self.run_custom(name, args)
                } else if let Some(name) = command.strip_prefix("mcp:") {
                    let found = self.run_prompt(&name.to_lowercase(), args);
                    form.waiting = self
                        .prompt_pending
                        .map(|(run, _)| ArgumentRequest::Prompt(run));
                    found
                } else {
                    false
                };
                if !found {
                    self.flash(tr!(
                        "This command is no longer available.",
                        "Cette commande n’est plus disponible."
                    ));
                }
            }
        }
        if self.dialog.is_none() && !self.toast {
            form.error = self.flash.take().map(|(message, _)| message);
        }
        if form.error.is_some() || form.waiting.is_some() {
            self.dialog = Some(Dialog::Arguments(form));
        }
    }

    /// Only the request still shown may close a form or return its error for correction.
    pub(super) fn finish_arguments(&mut self, request: ArgumentRequest) {
        let Some(Dialog::Arguments(form)) = &mut self.dialog else {
            return;
        };
        if form.waiting != Some(request) {
            return;
        }
        if self.toast && request == ArgumentRequest::Goal && form.input.is_empty() {
            if let Some((message, _)) = self.flash.take() {
                self.dialog = Some(Dialog::Notice {
                    title: dialog::command_title("goal"),
                    message,
                });
                return;
            }
        } else if !self.toast {
            if let Some((error, _)) = self.flash.take() {
                form.error = Some(error);
                form.waiting = None;
                return;
            }
        }
        self.dialog = None;
    }
}
