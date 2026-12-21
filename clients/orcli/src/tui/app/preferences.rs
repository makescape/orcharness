//! A model selection is a draft until Apply. The catalog belongs to the active
//! instance. Never infer a control from the spelling of an engine or model.
use super::*;
use chrome::AutoCompact;

/// Explicit options and profile defaults still apply to /new when remembering
/// interactive choices is disabled.
pub(super) struct InitialModel {
    engine: Option<String>,
    model: Option<String>,
    effort: Option<String>,
}

impl InitialModel {
    pub(super) fn new(settings: &Settings) -> Self {
        Self {
            engine: settings.engine.clone(),
            model: settings.model.clone(),
            effort: settings.effort.clone(),
        }
    }

    pub(super) fn bind_engine(&mut self, engine: Option<&String>) {
        if self.engine.is_none() {
            self.engine = engine.cloned();
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Context {
    pub(super) window: Option<u64>,
    auto_compact: AutoCompact,
}

#[derive(Clone)]
pub(in super::super) struct Draft {
    engine: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    context: Context,
    remember: bool,
}

fn available_windows(model: &Value) -> Vec<u64> {
    let mut windows: Vec<_> = model["contextWindows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
        .collect();
    windows.sort_unstable();
    windows.dedup();
    if windows.len() < 2
        || !model["contextWindow"]
            .as_u64()
            .is_some_and(|n| windows.contains(&n))
    {
        windows.clear();
    }
    windows
}

fn size(n: u64) -> String {
    AutoCompact::Tokens(n).id()
}

fn compact_name(value: AutoCompact) -> String {
    match value {
        AutoCompact::Auto => tr!("Automatic", "Automatique").into(),
        AutoCompact::Off => tr!("Off", "Désactivé").into(),
        _ => value.id(),
    }
}

fn switch(on: bool) -> &'static str {
    if on {
        tr!("On", "Activé")
    } else {
        tr!("Off", "Désactivé")
    }
}

impl Context {
    pub(super) fn window(self, model: &Value) -> Option<u64> {
        self.window
            .or_else(|| model["contextWindow"].as_u64())
            .filter(|n| *n > 0)
    }

    fn accepts(self, model: &Value, value: AutoCompact) -> bool {
        let control = model["autoCompact"].as_str();
        let usable = self.window(model).map(|w| {
            let percent = model["effectiveContextWindowPercent"]
                .as_u64()
                .filter(|n| (1..=100).contains(n))
                .unwrap_or(100);
            w.saturating_mul(percent) / 100
        });
        match value {
            AutoCompact::Auto => true,
            AutoCompact::Off => matches!(control, Some("sdk" | "history")),
            AutoCompact::Percent(n) => {
                (1..=100).contains(&n)
                    && matches!(control, Some("thread" | "history"))
                    && usable.is_some()
            }
            AutoCompact::Tokens(n) if control == Some("sdk") => (100_000..=1_000_000).contains(&n),
            AutoCompact::Tokens(n) => {
                matches!(control, Some("thread" | "history"))
                    && usable.is_some_and(|max| n > 0 && n <= max)
            }
        }
    }

    fn checked(mut self, model: &Value) -> Self {
        self.window = self
            .window
            .filter(|window| available_windows(model).contains(window));
        if !self.accepts(model, self.auto_compact) {
            self.auto_compact = AutoCompact::Auto;
        }
        self
    }
}

fn compact_choices(model: Option<&Value>, context: Context) -> Vec<Choice> {
    let explanation = match model.and_then(|m| m["autoCompact"].as_str()) {
        Some("history") => tr!("70% · local history", "70 % · historique local"),
        Some("sdk") => tr!("Claude Code window", "Fenêtre de Claude Code"),
        Some("thread") => tr!("Codex thread", "Fil Codex"),
        _ => tr!("Model default", "Défaut du modèle"),
    };
    let mut choices = vec![Choice::new(
        "auto",
        &compact_name(AutoCompact::Auto),
        explanation,
    )];
    let mut values = vec![
        AutoCompact::Percent(70),
        AutoCompact::Percent(80),
        AutoCompact::Percent(90),
    ];
    values.extend(
        [
            100_000, 150_000, 200_000, 250_000, 400_000, 500_000, 750_000, 1_000_000,
        ]
        .map(AutoCompact::Tokens),
    );
    let current = context.auto_compact;
    if !matches!(current, AutoCompact::Auto | AutoCompact::Off) && !values.contains(&current) {
        values.push(current);
    }
    values.push(AutoCompact::Off);
    for value in values {
        if model.is_some_and(|model| !context.accepts(model, value)) {
            continue;
        }
        let hint = match value {
            AutoCompact::Tokens(_) => tr!("tokens", "jetons"),
            AutoCompact::Percent(_) => tr!("of usable context", "du contexte utilisable"),
            _ => "",
        };
        choices.push(Choice::new(&value.id(), &compact_name(value), hint));
    }
    choices
}

impl App {
    pub(super) fn clear_session_model(&mut self) {
        if self.settings.chrome.remember_models()
            || matches!(
                self.settings.engine.as_deref(),
                Some(OPENAI_COMPATIBLE | OPENROUTER)
            )
        {
            return;
        }
        let initial = &self.initial_model;
        let same = initial.engine == self.settings.engine;
        self.settings.model = if same { initial.model.clone() } else { None };
        self.settings.effort = if same { initial.effort.clone() } else { None };
        self.model_preference = None;
        self.model_kept = None;
        self.effort_kept = None;
        self.speed_fast = None;
    }

    pub(super) fn entry_for(&self, id: Option<&str>) -> Option<&Value> {
        match id {
            Some(id) => self.models.iter().find(|m| m["id"] == id),
            None => self.models.first(),
        }
    }

    fn default_context(&self, model: &Value) -> Context {
        let window = if self.settings.chrome.prefer_largest_context == Some(true) {
            available_windows(model).last().copied()
        } else {
            None
        };
        Context {
            window,
            auto_compact: self.settings.chrome.auto_compact.unwrap_or_default(),
        }
        .checked(model)
    }

    pub(super) fn current_context(&self) -> Context {
        self.model_entry().map_or_else(Context::default, |model| {
            self.model_preference
                .map_or_else(|| self.default_context(model), |c| c.checked(model))
        })
    }

    /// With a remembered override, wait for the account catalog before preparing
    /// or sending the first request. A failed catalog read still releases the input.
    pub(super) fn awaiting_model_settings(&self) -> bool {
        !self.models_answered
            && self.models_key.is_some()
            && self.models.is_empty()
            && (self.model_preference.is_some()
                || self.settings.chrome.prefer_largest_context == Some(true)
                || self
                    .settings
                    .chrome
                    .auto_compact
                    .is_some_and(|p| p != AutoCompact::Auto))
    }

    /// Resume the confirmed model from the task. This can arrive before or
    /// after the catalog. A newer composer choice always wins.
    pub(super) fn restore_session_model(&mut self) {
        if self.past.is_none()
            || self.settings.model.is_some()
            || self.settings.effort.is_some()
            || self.model_preference.is_some()
            || self.previous_engine.is_some()
            || self.context_after != 0
        {
            return;
        }
        let Some(engine) = self.settings.engine.as_deref() else {
            return;
        };
        let latest = self
            .activity_events
            .iter()
            .filter(|e| {
                e["kind"] == "task.engine_changed"
                    || (e["kind"] == "task.model_selected" && e["payload"]["engine"] == engine)
            })
            .max_by_key(|e| e["seq"].as_u64().unwrap_or_default());
        let Some(event) = latest.filter(|e| e["kind"] == "task.model_selected") else {
            return;
        };
        let choice = &event["payload"];
        let Some(id) = choice["model"].as_str() else {
            return;
        };
        let Some(model) = self.entry_for(Some(id)) else {
            return;
        };
        let context = serde_json::from_value::<Context>(choice["modelContext"].clone())
            .unwrap_or_default()
            .checked(model);
        let efforts = Self::entry_efforts(model);
        let effort = choice["effort"]
            .as_str()
            .filter(|value| efforts.iter().any(|e| e == value))
            .map(str::to_owned);
        let fast = choice["fast"]
            .as_str()
            .filter(|tier| model["fast"]["id"] == *tier);
        self.settings.model = Some(id.to_owned());
        self.settings.effort = effort;
        self.speed_fast = fast.map(|_| true);
        self.model_preference = Some(context);
    }

    pub(super) fn reconcile_model_settings(&mut self) {
        self.restore_session_model();
        if let Some(model) = self.model_entry() {
            let efforts = Self::entry_efforts(model);
            let checked = self.model_preference.map(|context| context.checked(model));
            if (self.model_preference.is_some() || self.effort_kept.is_some())
                && self
                    .settings
                    .effort
                    .as_ref()
                    .is_some_and(|effort| !efforts.contains(effort))
            {
                self.settings.effort = None;
                self.effort_kept = None;
            }
            self.model_preference = checked;
        }
    }

    pub(in super::super) fn selected_window(&self) -> Option<u64> {
        let model = self.model_entry()?;
        self.current_context().window(model)
    }

    pub(super) fn put_context(&self, params: &mut Value) {
        let context = self.current_context();
        if context != Context::default()
            || self.model_preference.is_some()
                && self.model_entry().is_some_and(|m| {
                    m["autoCompact"].is_string() || !available_windows(m).is_empty()
                })
        {
            params["modelContext"] = json!(context);
        }
        // Selecting Default explicitly must also reset the previous named
        // model when this catalog offers only an effort setting.
        if (context != Context::default() || self.model_preference.is_some())
            && params["model"].is_null()
        {
            if let Some(id) = self.model_entry().and_then(|m| m["id"].as_str()) {
                params["model"] = json!(id);
            }
        }
    }

    pub(super) fn saved_preference<'a>(&self, kept: &'a Value, model: Option<&str>) -> &'a Value {
        if !self.settings.chrome.remember_models() {
            return &Value::Null;
        }
        match self.settings.engine.as_deref() {
            Some(engine) if engine != OPENAI_COMPATIBLE => {
                &kept["modelSettings"][engine][model.unwrap_or("")]
            }
            _ => &Value::Null,
        }
    }

    pub(super) fn has_model_controls(&self, id: &str) -> bool {
        self.entry_for((!id.is_empty()).then_some(id))
            .is_some_and(|model| {
                !Self::entry_efforts(model).is_empty()
                    || !available_windows(model).is_empty()
                    || matches!(
                        model["autoCompact"].as_str(),
                        Some("history" | "sdk" | "thread")
                    )
            })
    }

    pub(super) fn draft_model(&mut self, id: String) {
        if !self.has_model_controls(&id) {
            self.set_model(id);
            return;
        }
        let chosen = (!id.is_empty()).then_some(id);
        let Some(model) = self.entry_for(chosen.as_deref()) else {
            return self.flash(tr!("Model no longer available", "Modèle indisponible"));
        };
        let efforts = Self::entry_efforts(model);
        let same = chosen == self.settings.model;
        let kept = self.kept();
        let saved = self.saved_preference(&kept, chosen.as_deref());
        let effort = if same {
            self.settings.effort.clone()
        } else {
            saved["effort"].as_str().map(str::to_owned)
        }
        .filter(|e| efforts.contains(e));
        let context = if same {
            self.current_context()
        } else {
            serde_json::from_value::<Context>(saved["context"].clone())
                .map_or_else(|_| self.default_context(model), |c| c.checked(model))
        };
        let draft = Draft {
            engine: self.settings.engine.clone(),
            model: chosen,
            effort,
            context,
            remember: self.settings.chrome.remember_models(),
        };
        self.show_model_settings(Box::new(draft), "");
    }

    fn show_model_settings(&mut self, draft: Box<Draft>, focus: &str) {
        let Some(model) = self.entry_for(draft.model.as_deref()) else {
            return;
        };
        let name = Self::catalog_model_name(model).unwrap_or_else(|| tr!("Default", "Défaut"));
        let mut rows = vec![Choice::new("model", tr!("Model", "Modèle"), name)];
        if !Self::entry_efforts(model).is_empty() {
            let effort = draft
                .effort
                .as_deref()
                .or_else(|| model["defaultEffort"].as_str())
                .unwrap_or_else(|| tr!("Default", "Défaut"));
            rows.push(Choice::new(
                "effort",
                tr!("Reasoning effort", "Effort de raisonnement"),
                effort,
            ));
        }
        if !available_windows(model).is_empty() {
            let window = draft.context.window(model).map(size).unwrap_or_default();
            let label = if draft.context.window.is_some() {
                window
            } else {
                format!("Auto ({window})")
            };
            rows.push(Choice::new(
                "context",
                tr!("Context window", "Fenêtre de contexte"),
                &label,
            ));
        }
        if matches!(
            model["autoCompact"].as_str(),
            Some("thread" | "history" | "sdk")
        ) {
            rows.push(Choice::new(
                "autocompact",
                tr!("Auto-compact", "Compactage automatique"),
                &compact_name(draft.context.auto_compact),
            ));
        }
        rows.push(Choice::new(
            "remember",
            tr!("Remember settings", "Mémoriser les réglages"),
            switch(draft.remember),
        ));
        let warning = if self.task.is_some()
            && model["autoCompact"] == "thread"
            && (draft.context != self.current_context()
                || draft.model != self.settings.model && draft.context != Context::default())
        {
            tr!("New thread with recap", "Nouveau fil avec résumé")
        } else {
            tr!("Next message", "Prochain message")
        };
        rows.push(Choice::new("apply", tr!("Apply", "Appliquer"), warning));
        let mut picker = Picker::new(
            PickerKind::ModelSettings,
            tr!("Model settings", "Réglages du modèle"),
            rows,
        );
        picker.selected = picker
            .choices
            .iter()
            .position(|row| row.id == focus)
            .unwrap_or(1);
        picker.model_draft = Some(draft);
        self.dialog = Some(Dialog::Picker(picker));
    }

    pub(super) fn context_choices(&self, kind: PickerKind, draft: Option<&Draft>) -> Vec<Choice> {
        let model = draft.map_or_else(
            || self.model_entry(),
            |d| self.entry_for(d.model.as_deref()),
        );
        let context = draft.map_or_else(|| self.current_context(), |d| d.context);
        match kind {
            PickerKind::Context => {
                let Some(model) = model else {
                    return Vec::new();
                };
                let windows = available_windows(model);
                if windows.is_empty() {
                    return Vec::new();
                }
                let default = model["contextWindow"]
                    .as_u64()
                    .map(size)
                    .unwrap_or_default();
                let mut choices = vec![Choice::new(
                    "auto",
                    &format!("Auto ({default})"),
                    tr!("Model default", "Défaut du modèle"),
                )];
                choices.extend(
                    windows
                        .into_iter()
                        .map(|n| Choice::new(&size(n), &size(n), tr!("tokens", "jetons"))),
                );
                choices
            }
            PickerKind::AutoCompact
                if model.is_some_and(|m| {
                    matches!(
                        m["autoCompact"].as_str(),
                        Some("history" | "sdk" | "thread")
                    )
                }) =>
            {
                compact_choices(model, context)
            }
            PickerKind::DefaultCompact => compact_choices(
                None,
                Context {
                    window: None,
                    auto_compact: self.settings.chrome.auto_compact.unwrap_or_default(),
                },
            ),
            _ => Vec::new(),
        }
    }

    pub(super) fn open_context_control(&mut self, kind: PickerKind, draft: Option<Box<Draft>>) {
        let choices = self.context_choices(kind, draft.as_deref());
        if choices.is_empty() {
            if kind == PickerKind::Context {
                if let Some(window) = self.selected_window().map(size) {
                    self.flash(trf!(
                        "The engine sets this window to {window} tokens",
                        "Le moteur fixe cette fenêtre à {window} jetons"
                    ));
                } else {
                    self.flash(tr!(
                        "No selectable context window for this model",
                        "Aucune fenêtre réglable pour ce modèle"
                    ));
                }
            } else {
                self.flash(tr!(
                    "This engine does not expose auto-compaction settings",
                    "Ce moteur ne propose pas de réglage du compactage automatique"
                ));
            }
            return;
        }
        let context = draft
            .as_ref()
            .map_or_else(|| self.current_context(), |d| d.context);
        let (title, id) = match kind {
            PickerKind::Context => (
                tr!("Context window", "Fenêtre de contexte"),
                context.window.map(size).unwrap_or_else(|| "auto".into()),
            ),
            PickerKind::DefaultCompact => (
                tr!("Default auto-compact", "Compactage par défaut"),
                self.settings.chrome.auto_compact.unwrap_or_default().id(),
            ),
            _ => (
                tr!("Auto-compact", "Compactage automatique"),
                context.auto_compact.id(),
            ),
        };
        let mut picker = Picker::new(kind, title, choices);
        if draft.is_none()
            && kind != PickerKind::DefaultCompact
            && self.task.is_some()
            && self
                .model_entry()
                .is_some_and(|m| m["autoCompact"] == "thread")
        {
            for choice in &mut picker.choices {
                if choice.id != id {
                    choice.hint =
                        tr!("New thread with recap", "Nouveau fil avec résumé").to_owned();
                }
            }
        }
        picker.selected = picker
            .choices
            .iter()
            .position(|row| row.id == id)
            .unwrap_or(0);
        picker.model_draft = draft;
        self.dialog = Some(Dialog::Picker(picker));
    }

    /// The completion list offers common thresholds. A typed count or percentage
    /// is accepted only if it is valid for this exact model.
    pub(super) fn context_argument(&mut self, value: &str) -> Option<String> {
        let kind = match &self.dialog {
            Some(Dialog::Picker(p)) => p.kind,
            _ => return None,
        };
        if !matches!(kind, PickerKind::Context | PickerKind::AutoCompact) {
            return None;
        }
        let parsed = AutoCompact::parse(value)?;
        let id = parsed.id();
        if kind == PickerKind::AutoCompact
            && self
                .model_entry()
                .is_some_and(|m| self.current_context().accepts(m, parsed))
        {
            if let Some(Dialog::Picker(p)) = &mut self.dialog {
                if !p.choices.iter().any(|row| row.id == id) {
                    p.choices.push(Choice::new(
                        &id,
                        &compact_name(parsed),
                        tr!("Custom", "Personnalisé"),
                    ));
                }
            }
        }
        Some(id)
    }

    fn set_preference(&mut self, key: &str, value: Value) -> bool {
        if let Some(user) = &self.settings.user {
            if let Err(error) = crate::config::set(&user.join("config.json"), key, value) {
                self.flash(error);
                return false;
            }
        }
        true
    }

    fn choose_remember(&mut self, on: bool) -> bool {
        if on != self.settings.chrome.remember_models() {
            if !self.set_preference("remember_model_settings", json!(on)) {
                return false;
            }
            self.settings.chrome.remember_model_settings = Some(on);
        }
        true
    }

    pub(super) fn preference_rows(&self) -> Vec<Choice> {
        let largest = self.settings.chrome.prefer_largest_context == Some(true);
        vec![
            Choice::new(
                "queue_during_turn",
                tr!("Follow-up messages", "Messages pendant un tour"),
                if self.settings.chrome.queues_during_turn() {
                    tr!(
                        "Queue · Select to steer",
                        "En file · Choisir pour orienter le tour"
                    )
                } else {
                    tr!(
                        "Steer · Select to queue",
                        "Orienter le tour · Choisir pour mettre en file"
                    )
                },
            ),
            Choice::new(
                "remember",
                tr!(
                    "Remember model settings",
                    "Mémoriser les réglages du modèle"
                ),
                switch(self.settings.chrome.remember_models()),
            ),
            Choice::new(
                "window",
                tr!("Default context window", "Fenêtre par défaut"),
                if largest {
                    tr!("Largest offered", "Maximum proposé")
                } else {
                    tr!("Model default", "Défaut du modèle")
                },
            ),
            Choice::new(
                "compact",
                tr!("Default auto-compact", "Compactage par défaut"),
                &compact_name(self.settings.chrome.auto_compact.unwrap_or_default()),
            ),
        ]
    }

    pub(super) fn pick_default(&mut self, id: &str) {
        let before = self.current_context();
        match id {
            "queue_during_turn" => {
                let queue = !self.settings.chrome.queues_during_turn();
                if !self.set_preference(id, json!(queue)) {
                    return;
                }
                self.settings.chrome.queue_during_turn = Some(queue);
                return self.toast(if queue {
                    tr!(
                        "Follow-ups will wait in the queue",
                        "Les prochains messages seront mis en file"
                    )
                } else {
                    tr!(
                        "Follow-ups will steer when possible",
                        "Les prochains messages orienteront le tour si possible"
                    )
                });
            }
            "remember" => {
                if !self.choose_remember(!self.settings.chrome.remember_models()) {
                    return;
                }
            }
            "window" => {
                let largest = self.settings.chrome.prefer_largest_context != Some(true);
                if !self.set_preference("prefer_largest_context", json!(largest)) {
                    return;
                }
                self.settings.chrome.prefer_largest_context = Some(largest);
            }
            "compact" => return self.open_context_control(PickerKind::DefaultCompact, None),
            _ => {
                let Some(value) = AutoCompact::parse(id) else {
                    return;
                };
                if !self.set_preference("auto_compact", json!(value.id())) {
                    return;
                }
                self.settings.chrome.auto_compact = Some(value);
            }
        }
        if before.window != self.current_context().window {
            self.forget_context()
        }
        self.toast(tr!("Settings saved", "Réglages enregistrés"));
    }

    pub(super) fn leave_setting(&mut self) -> bool {
        if let Some(Dialog::Picker(p)) = &mut self.dialog {
            if p.kind != PickerKind::ModelSettings {
                if let Some(draft) = p.model_draft.take() {
                    let back = p.back.take();
                    let focus = match p.kind {
                        PickerKind::Effort => "effort",
                        PickerKind::Context => "context",
                        _ => "autocompact",
                    };
                    self.show_model_settings(draft, focus);
                    if let Some(Dialog::Picker(p)) = &mut self.dialog {
                        p.back = back
                    }
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn pick_setting(&mut self, kind: PickerKind, choice: Choice, mut draft: Box<Draft>) {
        if self.settings.engine != draft.engine || self.entry_for(draft.model.as_deref()).is_none()
        {
            return self.flash(tr!("Model no longer available", "Modèle indisponible"));
        }
        let id = choice.id.as_str();
        match kind {
            PickerKind::ModelSettings => match id {
                "model" => self.command("model"),
                "remember" => {
                    draft.remember = !draft.remember;
                    self.show_model_settings(draft, "remember");
                }
                "effort" => {
                    let model = self
                        .entry_for(draft.model.as_deref())
                        .expect("checked above");
                    if let Some(mut picker) = Self::effort_picker(model, draft.effort.as_deref()) {
                        picker.model_draft = Some(draft);
                        self.dialog = Some(Dialog::Picker(picker));
                    }
                }
                "context" => self.open_context_control(PickerKind::Context, Some(draft)),
                "autocompact" => self.open_context_control(PickerKind::AutoCompact, Some(draft)),
                "apply" => {
                    let model = self
                        .entry_for(draft.model.as_deref())
                        .expect("checked above");
                    if draft.context.checked(model) != draft.context
                        || draft
                            .effort
                            .as_ref()
                            .is_some_and(|e| !Self::entry_efforts(model).contains(e))
                    {
                        return self.flash(tr!(
                            "The available model settings changed. Choose again.",
                            "Les réglages disponibles ont changé. Refaire le choix."
                        ));
                    }
                    if !self.choose_remember(draft.remember) {
                        return;
                    }
                    self.apply_model(draft.model, draft.effort, Some(draft.context));
                    self.toast(tr!(
                        "Model settings applied",
                        "Réglages du modèle appliqués"
                    ));
                }
                _ => {}
            },
            PickerKind::Effort => {
                draft.effort = (!id.is_empty()).then_some(choice.id);
                self.show_model_settings(draft, "effort");
            }
            PickerKind::Context | PickerKind::AutoCompact => {
                let model = self
                    .entry_for(draft.model.as_deref())
                    .expect("checked above");
                draft.context = draft.context.with_choice(kind, id).checked(model);
                self.show_model_settings(
                    draft,
                    if kind == PickerKind::Context {
                        "context"
                    } else {
                        "autocompact"
                    },
                );
            }
            _ => {}
        }
    }

    pub(super) fn pick_context(&mut self, kind: PickerKind, choice: &Choice) {
        let Some(model) = self.model_entry() else {
            return;
        };
        let updated = self.current_context().with_choice(kind, &choice.id);
        let checked = updated.checked(model);
        if updated != checked && kind != PickerKind::Context {
            return self.flash(tr!(
                "Threshold unavailable for this model",
                "Seuil indisponible pour ce modèle"
            ));
        }
        self.apply_model(
            self.settings.model.clone(),
            self.settings.effort.clone(),
            Some(checked),
        );
    }
}

impl Context {
    fn with_choice(mut self, kind: PickerKind, id: &str) -> Self {
        if let Some(value) = AutoCompact::parse(id) {
            match kind {
                PickerKind::AutoCompact => self.auto_compact = value,
                PickerKind::Context => {
                    self.window = match value {
                        AutoCompact::Tokens(n) => Some(n),
                        _ => None,
                    }
                }
                _ => {}
            }
        }
        self
    }
}
