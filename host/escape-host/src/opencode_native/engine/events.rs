use super::*;

impl Native {
    pub(super) fn event(&mut self, event: Value) -> Result<(), EngineError> {
        let kind = event["type"]
            .as_str()
            .ok_or_else(|| EngineError("événement OpenCode sans type".into()))?;
        let data = &event["data"];
        match kind {
            "form.created" => {
                if let Some(task) = &self.task_id {
                    super::super::forms::created(&self.data, task, data["form"].clone())
                        .map_err(EngineError)?;
                    self.ready.push_back(EngineStep::Event {
                        kind: "opencode.form".into(),
                        payload: data["form"].clone(),
                    });
                } else {
                    return Err(EngineError(
                        "ce sous-agent ne peut pas poser de question interactive".into(),
                    ));
                }
            }
            "form.replied" | "form.cancelled" => {
                if let (Some(task), Some(id)) = (&self.task_id, data["id"].as_str()) {
                    super::super::forms::settled(&self.data, task, id);
                }
            }
            "session.execution.started" => self.started = true,
            "session.inbox.delivered" => {
                if data["inboxID"].as_str() == self.inbox.as_deref() {
                    self.delivered = true;
                }
            }
            "session.text.delta" | "session.reasoning.delta" => {
                if let Some(delta) = data["delta"].as_str() {
                    if kind == "session.text.delta" {
                        self.partial_text.push_str(delta);
                    } else {
                        self.partial_reasoning.push_str(delta);
                    }
                    self.ready.push_back(EngineStep::Delta {
                        kind: if kind == "session.text.delta" {
                            DeltaKind::Text
                        } else {
                            DeltaKind::Reasoning
                        },
                        text: delta.into(),
                    });
                }
            }
            "session.text.ended" => {
                self.partial_text.clear();
                if let Some(text) = data["text"].as_str() {
                    self.ready.push_back(EngineStep::Say { text: text.into() });
                }
            }
            "session.reasoning.ended" => {
                self.partial_reasoning.clear();
                self.ready.push_back(EngineStep::Event {
                    kind: "opencode.reasoning".into(),
                    payload: json!({"text":data["text"]}),
                });
            }
            "session.step.started" => {
                self.usage.model = data["model"]["id"].as_str().map(str::to_owned);
            }
            "session.step.ended" => {
                if let Some(tokens) = data["tokens"].as_object() {
                    let used = ["input"]
                        .iter()
                        .map(|key| tokens.get(*key).and_then(Value::as_u64).unwrap_or(0))
                        .sum::<u64>()
                        + data["tokens"]["cache"]["read"].as_u64().unwrap_or(0)
                        + data["tokens"]["cache"]["write"].as_u64().unwrap_or(0);
                    self.ready.push_back(EngineStep::Event {
                        kind: "opencode.context".into(),
                        payload: json!({"used":used,"measured":true}),
                    });
                }

                let id = data["assistantMessageID"]
                    .as_str()
                    .ok_or_else(|| EngineError("usage OpenCode sans message".into()))?;
                if self.steps.insert(id.into()) {
                    let t = &data["tokens"];
                    let n = |v: &Value| v.as_u64().unwrap_or(0);
                    let usage = TokenUsage {
                        model: self.usage.model.clone(),
                        input: n(&t["input"]),
                        output: n(&t["output"]) + n(&t["reasoning"]),
                        cache_read: n(&t["cache"]["read"]),
                        cache_write: n(&t["cache"]["write"]),
                        ..Default::default()
                    };
                    self.usage.add(&usage);
                    self.ready
                        .push_back(EngineStep::Usage(vec![self.usage.clone()]));
                    self.ready.push_back(EngineStep::Event {
                        kind: "opencode.usage".into(),
                        payload: json!({"usage":{"totalTokens":usage.total()},"measured":true}),
                    });
                }
            }
            "permission.asked" => {
                let id = data["id"]
                    .as_str()
                    .filter(|s| super::super::forms::valid_id(s, "per"))
                    .ok_or_else(|| EngineError("permission OpenCode sans identifiant".into()))?;
                if !self.permission_ids.insert(id.to_owned()) {
                    return Ok(());
                }
                let action = data["action"]
                    .as_str()
                    .ok_or_else(|| EngineError("permission OpenCode sans action".into()))?;
                self.ready.push_back(EngineStep::NativePermission {
                    id: id.into(),
                    name: format!("opencode.{action}"),
                    input: data.clone(),
                    exit: can_leave(action),
                });
            }
            "session.execution.succeeded" if self.started && self.delivered => {
                self.active = false;
                self.active_flag
                    .store(false, std::sync::atomic::Ordering::Release);
                self.stream.take();
            }
            "session.execution.interrupted" if self.started && self.delivered => {
                self.active = false;
                self.active_flag
                    .store(false, std::sync::atomic::Ordering::Release);
                self.stream.take();
                self.ready.push_back(EngineStep::Event {
                    kind: "opencode.interrupted".into(),
                    payload: json!({"native":true}),
                });
            }
            "session.execution.failed" if self.started && self.delivered => {
                self.active = false;
                self.active_flag
                    .store(false, std::sync::atomic::Ordering::Release);
                self.stream.take();
                self.ready.push_back(EngineStep::Event {
                    kind: "opencode.error".into(),
                    payload: data["error"].clone(),
                });
                self.pending_error =
                    Some("OpenCode a échoué ; le détail du fournisseur figure dans le fil".into());
            }
            "session.tool.input.started" => {
                if let (Some(id), Some(name)) = (data["id"].as_str(), data["name"].as_str()) {
                    self.names.insert(id.into(), name.into());
                }
            }
            kind if kind.starts_with("session.tool.") => {
                let mut payload = data.clone();
                let id = data["id"].as_str().unwrap_or_default();
                let name = self.names.get(id).cloned();
                if let Some(name) = &name {
                    payload["name"] = json!(name);
                }
                self.ready.push_back(EngineStep::NativeTool {
                    kind: "opencode.native_tool".into(),
                    payload: json!({"event":kind,"data":payload}),
                    tool: tool_facts(kind, id, name.as_deref().unwrap_or_default(), data),
                });
            }
            _ => {}
        }
        Ok(())
    }
}
