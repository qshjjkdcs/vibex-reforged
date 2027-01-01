//! Local desktop controls for the runtime-owned adaptive policy.
use super::*;
use vibex_desktop_runtime::{
    adaptive::{self, Action, Book, Direction, Mode, Policy, Scope},
    compatibility::{Registry, Verification},
};

#[derive(Default)]
pub(super) struct ModelPanel {
    pub open: bool,
    pub book: Book,
    pub current: Option<VibexSessionId>,
    registry: Option<Registry>,
    selected: Option<AgentSessionRuntimeSelectionState>,
    scope: Option<Scope>,
    expanded: Option<usize>,
    page: usize,
    history: bool,
    confirm: Option<String>,
    error: Option<String>,
    busy: bool,
    watch: Option<Task<()>>,
    query: Option<Task<()>>,
}
fn panel(cx: &App) -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .p_3()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(theme::semantic_color("card", true))
}
fn secondary(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}
fn title(text: impl Into<SharedString>) -> Div {
    div().text_sm().font_semibold().child(text.into())
}
impl VibexWorkbench {
    pub(super) fn watch_models(
        &mut self,
        service: Arc<vibex_desktop_runtime::VibexUseService>,
        cx: &mut Context<Self>,
    ) {
        self.models = ModelPanel::default();
        let mut updates = service.watch_adaptive();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let runner = gpui_tokio::Tokio::spawn(cx, async move {
            loop {
                if tx.send(service.adaptive_snapshot()).await.is_err() {
                    break;
                }
                tokio::select! {
                    value=updates.changed()=>if value.is_err(){break},
                    _=tx.closed()=>break,
                }
            }
        });
        self.models.watch =
            Some(cx.spawn(
                async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                    while let Some(result) = rx.recv().await {
                        if entity
                            .update(cx, |this, cx| {
                                match result {
                                    Ok(book) => {
                                        let current_id = this.models.current.clone();
                                        let was_applying =
                                            current_id.as_ref().is_some_and(|id| {
                                                this.models.book.events.iter().any(|e| {
                                                    e.session == *id && e.status == "Applying"
                                                })
                                            });
                                        let still_applying = current_id.as_ref().is_some_and(|id| {
                                            book.events.iter().any(|e| {
                                                e.session == *id && e.status == "Applying"
                                            })
                                        });
                                        this.models.book = book;
                                        // A switch that just settled changes the
                                        // effective model shown above the policy.
                                        // Refresh that header without collapsing
                                        // the editor the owner may still be using.
                                        if this.models.open
                                            && was_applying
                                            && !still_applying
                                        {
                                            this.refresh_models_state(cx);
                                        }
                                    }
                                    Err(_) => this.models.error = Some(
                                        "Cannot read model history. Check your local connection."
                                            .into(),
                                    ),
                                }
                                cx.notify()
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    let _ = runner.await;
                },
            ));
    }
    fn refresh_models_state(&mut self, cx: &mut Context<Self>) {
        let Some(runtime) = self.local_authority() else {
            return;
        };
        let id = self.models.current.clone();
        let service = runtime.vibex_use();
        let query_id = id.clone();
        let runner = gpui_tokio::Tokio::spawn(cx, async move {
            let selected = query_id.and_then(|id| {
                runtime
                    .agent()
                    .runtime_selection()
                    .get_selection_state(&id)
                    .ok()
            });
            (selected, service.compatibility().await)
        });
        self.models.query = Some(cx.spawn(
            async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                let result = runner.await;
                let _ = entity.update(cx, |this, cx| {
                    this.models.query = None;
                    if let Ok((selected, registry)) = result {
                        this.models.selected = selected;
                        if let Ok(registry) = registry {
                            this.models.registry = Some(registry);
                        }
                    }
                    cx.notify()
                });
            },
        ));
        cx.notify()
    }
    pub(super) fn open_models(&mut self, id: Option<VibexSessionId>, cx: &mut Context<Self>) {
        let Some(runtime) = self.local_authority() else {
            return;
        };
        self.comm_hub.open = false;
        self.comm_hub.monitor = None;
        self.comm_hub.pending = None;
        let vm = &mut self.models;
        vm.open = true;
        vm.registry = None;
        vm.current = id.clone();
        vm.confirm = None;
        vm.selected = None;
        vm.expanded = None;
        vm.scope = None;
        vm.error = None;
        vm.page = 0;
        vm.history = false;
        let runner = gpui_tokio::Tokio::spawn(cx, async move {
            let selected = id.and_then(|id| {
                runtime
                    .agent()
                    .runtime_selection()
                    .get_selection_state(&id)
                    .ok()
            });
            (selected, runtime.vibex_use().compatibility().await)
        });
        vm.query = Some(cx.spawn(
            async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                let result = runner.await;
                let _ = entity.update(cx, |this, cx| {
                    let vm = &mut this.models;
                    vm.query = None;
                    match result {
                        Ok((state, Ok(registry))) => {
                            vm.registry = Some(registry);
                            vm.selected = state
                        }
                        _ => {
                            vm.error =
                                Some("Could not update model availability. Try Refresh.".into());
                            vm.registry = None
                        }
                    }
                    cx.notify()
                });
            },
        ));
        cx.notify();
    }
    fn change_policy(
        &self,
        label: impl Into<SharedString>,
        key: String,
        active: bool,
        action: Action,
        cx: &Context<Self>,
    ) -> AnyElement {
        Button::new(key)
            .small()
            .label(label.into())
            .selected(active)
            .disabled(self.models.busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                let Some(id) = this.models.current.clone() else {
                    return;
                };
                let Some(runtime) = this.local_authority() else {
                    return;
                };
                if this.models.busy {
                    return;
                }
                this.models.error = None;
                this.models.busy = true;
                this.models.confirm = None;
                let action = action.clone();
                let service = runtime.vibex_use();
                let runner = gpui_tokio::Tokio::spawn(cx, async move {
                    let result = service.adaptive_action(id.clone(), action).await;
                    let state = runtime
                        .agent()
                        .runtime_selection()
                        .get_selection_state(&id)
                        .ok();
                    (id, result, state)
                });
                cx.spawn(
                    async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                        let outcome = runner.await;
                        let _ = entity.update(cx, |this, cx| {
                            this.models.busy = false;
                            match outcome {
                                Ok((id, result, state)) => {
                                    if this.models.current.as_ref() == Some(&id) {
                                        this.models.selected = state;
                                        this.models.error = result.err().map(|e| e.message);
                                    }
                                }
                                Err(_) => {
                                    this.models.error =
                                        Some("Connection lost. Refresh to check the result.".into())
                                }
                            }
                            cx.notify()
                        });
                    },
                )
                .detach();
                cx.notify()
            }))
            .into_any_element()
    }
    fn policy_editor(
        &self,
        s: &AgentSession,
        scope: Scope,
        base: &SessionRuntimeSelection,
        cx: &Context<Self>,
    ) -> AnyElement {
        let book = &self.models.book;
        let policy = book.policy(s, scope);
        let save = |p: Policy| Action::Configure(scope, Some(p), book.revision);
        let button = |name: &str, id: &str, active: bool, p: Policy| {
            self.change_policy(name.to_owned(), format!("model-{id}"), active, save(p), cx)
        };
        let mut editor=panel(cx).child(title("How should this agent adapt?"))
            .child(secondary("Settings save immediately. Chat settings take priority over agent, project and global settings. A lock applies to every narrower scope.",cx));
        let mut scopes = h_flex().gap_1().flex_wrap();
        for (i, (name, level)) in [
            ("Global", Scope::Global),
            ("Project", Scope::Project),
            ("Agent", Scope::Agent),
            ("This chat", Scope::Chat),
        ]
        .into_iter()
        .enumerate()
        {
            scopes = scopes.child(
                Button::new(format!("scope-{i}"))
                    .small()
                    .ghost()
                    .selected(scope == level)
                    .label(if book.override_exists(s, level) {
                        format!("{name} · Custom")
                    } else {
                        name.into()
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.models.scope = Some(level);
                        this.models.confirm = None;
                        cx.notify()
                    })),
            );
        }
        editor = editor.child(scopes);
        let mut modes = h_flex().gap_1().flex_wrap();
        for (i, mode) in [
            Mode::Disabled,
            Mode::Recommendation,
            Mode::Automatic,
            Mode::Economy,
        ]
        .into_iter()
        .enumerate()
        {
            let mut p = policy.clone();
            p.mode = mode;
            modes = modes.child(button(
                mode.label(),
                &format!("mode-{i}"),
                policy.mode == mode,
                p,
            ));
        }
        let mut lock = policy.clone();
        lock.locked = !policy.locked;
        modes = modes.child(button(
            if policy.locked {
                "Unlock"
            } else {
                "Lock settings"
            },
            "lock",
            policy.locked,
            lock,
        ));
        if book.override_exists(s, scope) {
            modes = modes.child(self.change_policy(
                "Reset this scope",
                "reset-scope".into(),
                false,
                Action::Configure(scope, None, book.revision),
                cx,
            ));
        }
        editor=editor.child(modes).child(secondary(match policy.mode {
            Mode::Disabled=>"Use your manual settings.",
            Mode::Recommendation=>"You decide whether to apply each change.",
            Mode::Automatic=>"Allow selected adjustments after a turn finishes. A model change always needs review.",
            Mode::Economy=>"Prefer the lowest permitted effort when a successful check supports it.",
        },cx));
        if matches!(policy.mode, Mode::Automatic | Mode::Economy) {
            let mut up = policy.clone();
            up.increase = !up.increase;
            let mut down = policy.clone();
            down.decrease = !down.decrease;
            editor = editor.child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(button(
                        "Raise effort after a failure",
                        "up",
                        policy.increase,
                        up,
                    ))
                    .child(button(
                        "Lower effort after progress",
                        "down",
                        policy.decrease,
                        down,
                    )),
            );
        }
        let mut choices = h_flex().gap_1().flex_wrap();
        if let Some(registry) = &self.models.registry {
            for (i, m) in registry.models.iter().enumerate().filter(|(_, m)| {
                m.option.selection.agent_id == base.agent_id
                    && m.option.selection.auth_source == base.auth_source
                    && m.state != Verification::Unavailable
            }) {
                let Some(id) = m.option.selection.model_id() else {
                    continue;
                };
                let mut p = policy.clone();
                let source = adaptive::source_key(base);
                if p.source.as_ref() != Some(&source) {
                    p.models.clear();
                    p.source = Some(source);
                }
                let chosen = p.models.iter().any(|v| v == id);
                if chosen {
                    p.models.retain(|v| v != id)
                } else if p.models.len() < 12 {
                    p.models.push(id.into())
                } else {
                    continue;
                }
                choices = choices.child(button(
                    &m.option.model_label,
                    &format!("model-{i}"),
                    chosen,
                    p,
                ));
            }
        }
        editor=editor.child(title("Allowed alternatives")).child(secondary("Choose models on this connection. The first available choice is preferred. Removing it changes the order.",cx)).child(choices);
        let levels = self.models.registry.as_ref().and_then(|reg| {
            reg.models.iter().find(|m| {
                m.option.selection.model == base.model
                    && m.option.selection.auth_source == base.auth_source
                    && m.option.selection.agent_id == base.agent_id
            })
        });
        if let Some(model) = levels {
            for (i, heading) in ["Lowest effort", "Highest effort", "Preferred effort"]
                .into_iter()
                .enumerate()
            {
                let mut controls = h_flex()
                    .gap_1()
                    .flex_wrap()
                    .items_center()
                    .child(secondary(heading, cx));
                for (j, effort) in model.option.reasoning_efforts.iter().enumerate() {
                    let Some(n) = adaptive::rank(&effort.value) else {
                        continue;
                    };
                    let mut p = policy.clone();
                    let active = match i {
                        0 => {
                            p.minimum = n;
                            n == policy.minimum
                        }
                        1 => {
                            p.maximum = n;
                            n == policy.maximum
                        }
                        _ => {
                            p.preferred = Some(n);
                            p.preferred == policy.preferred
                        }
                    };
                    if p.minimum > p.maximum || n < policy.minimum || n > policy.maximum {
                        if i == 2 || p.minimum > p.maximum {
                            continue;
                        }
                    }
                    if p.preferred.is_some_and(|v| v < p.minimum || v > p.maximum) {
                        p.preferred = None
                    }
                    controls = controls.child(button(
                        &adaptive::effort_label(&effort.value),
                        &format!("level-{i}-{j}"),
                        active,
                        p,
                    ));
                }
                editor = editor.child(controls);
            }
        }
        editor=editor.child(title("Limits for this policy")).child(secondary("Token warnings use reported project totals in UTC. Missing usage requires review when a warning is set.",cx));
        for (i, (name, values)) in [
            ("Minutes between changes", &[0, 5, 10, 30, 60][..]),
            ("Model changes per task", &[0, 1, 2, 4, 8]),
            ("Effort changes per task", &[0, 1, 2, 4, 8, 12]),
            ("Concurrent chats", &[1, 2, 4, 8, 16]),
            ("Daily tokens", &[0, 10000, 50000, 100000, 500000]),
            ("Monthly tokens", &[0, 100000, 500000, 1000000, 5000000]),
            ("Agent daily tokens", &[0, 10000, 50000, 100000, 500000]),
            (
                "Agent monthly tokens",
                &[0, 100000, 500000, 1000000, 5000000],
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let mut row = h_flex()
                .gap_1()
                .items_center()
                .flex_wrap()
                .child(secondary(name, cx));
            for &value in values {
                let mut p = policy.clone();
                match i {
                    0 => p.cooldown_minutes = value as u16,
                    1 => p.switches = value as u8,
                    2 => p.adjustments = value as u8,
                    3 => p.concurrent = value as u8,
                    4 => p.daily = value,
                    5 => p.monthly = value,
                    6 => p.agent_daily = value,
                    _ => p.agent_monthly = value,
                }
                let text = if value == 0 && i >= 4 {
                    "Off".into()
                } else {
                    value.to_string()
                };
                row = row.child(button(
                    &text,
                    &format!("budget-{i}-{value}"),
                    p == policy,
                    p,
                ));
            }
            editor = editor.child(row);
        }
        editor.into_any_element()
    }

    fn model_review(
        &self,
        entry: &adaptive::Entry,
        can_apply: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut card = panel(cx)
            .child(title(format!(
                "{} · {}",
                entry.status,
                chrono::DateTime::from_timestamp_millis(entry.at)
                    .map(|t| t
                        .with_timezone(&chrono::Local)
                        .format("%b %d · %H:%M")
                        .to_string())
                    .unwrap_or_default()
            )))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().primary)
                    .child(format!("{}  →  {}", entry.before, entry.after)),
            )
            .child(secondary(entry.reason.clone(), cx));
        if !entry.evidence.is_empty() {
            card = card.child(secondary(entry.evidence.clone(), cx))
        }
        if !entry.warning.is_empty() {
            card = card.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().warning)
                    .child(entry.warning.clone()),
            )
        }
        if entry.needs_guidance() {
            card = card.child(self.change_policy(
                "Acknowledge",
                format!("guidance-{}", entry.id),
                false,
                Action::Dismiss(entry.id.clone()),
                cx,
            ));
        }
        if !entry.handoff.is_empty() {
            card = card.child(secondary(
                format!("Chat references · {}", entry.handoff.join(" · ")),
                cx,
            ));
        }
        if entry.pending() {
            let id = entry.id.clone();
            let confirm = self.models.confirm.as_ref() == Some(&id);
            let mut row = h_flex().gap_2().flex_wrap().child(self.change_policy(
                "Dismiss",
                format!("dismiss-{id}"),
                false,
                Action::Dismiss(id.clone()),
                cx,
            ));
            if !can_apply {
                card = card.child(secondary(
                    "Wait for this chat to finish and resolve any permission requests.",
                    cx,
                ))
            } else if !entry.warning.is_empty() && !confirm {
                row = row.child(
                    Button::new(format!("review-{id}"))
                        .small()
                        .label("Review warning")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.models.confirm = Some(id.clone());
                            cx.notify()
                        })),
                );
            } else {
                if confirm {
                    card = card.child(secondary(
                        "Confirm that you want to proceed with this warning.",
                        cx,
                    ))
                }
                row = row.child(self.change_policy(
                    if confirm {
                        "Confirm and apply"
                    } else {
                        "Approve change"
                    },
                    format!("apply-{id}"),
                    false,
                    Action::Apply(id, confirm),
                    cx,
                ));
            }
            card=card.child(secondary("A change can affect usage and cost. Vibex may resume the chat or start a fresh runtime with a context handoff.",cx)).child(row);
        }
        card.into_any_element()
    }
    fn compatibility_page(&self, cx: &Context<Self>) -> AnyElement {
        let mut body=v_flex().w_full().gap_2().child(title("Model compatibility"))
            .child(secondary("The list follows your configured agents. Open a model to see its settings and recorded checks. Matching labels can mean different amounts of work on different providers.",cx));
        let Some(reg) = self.models.registry.as_ref() else {
            return body
                .child(secondary(
                    if self.models.query.is_some() {
                        "Checking your models…"
                    } else {
                        "Use Refresh to load the catalog."
                    },
                    cx,
                ))
                .into_any_element();
        };
        let total = reg.models.len();
        if total == 0 {
            return body
                .child(secondary(
                    "No models found. Set up an agent in Config Center.",
                    cx,
                ))
                .into_any_element();
        }
        let page = self.models.page.min((total - 1) / 8);
        if total > 8 {
            let mut pages = h_flex().items_center().gap_2();
            for (label, next, disabled) in [
                ("Previous", page.saturating_sub(1), page == 0),
                ("Next", page + 1, (page + 1) * 8 >= total),
            ] {
                pages = pages.child(
                    Button::new(format!("models-{label}"))
                        .small()
                        .label(label)
                        .disabled(disabled)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.models.page = next;
                            this.models.expanded = None;
                            cx.notify()
                        })),
                );
            }
            body = body.child(pages.child(secondary(
                format!("{} of {} pages", page + 1, total.div_ceil(8)),
                cx,
            )));
        }
        for (i, m) in reg.models.iter().enumerate().skip(page * 8).take(8) {
            let expanded = self.models.expanded == Some(i);
            let option = &m.option;
            let name = if option.model_label.is_empty() {
                "Agent default"
            } else {
                &option.model_label
            };
            let brand = option
                .selection
                .model_id()
                .and_then(|id| model_brand_icon(id, px(18.), Some(cx.theme().foreground)))
                .unwrap_or_else(|| runtime_agent_icon(option.selection.agent_id.as_str()));
            let availability = if m.state == Verification::Unavailable {
                cx.theme().warning
            } else {
                cx.theme().primary
            };
            let mut item = panel(cx)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .flex_wrap()
                        .child(brand)
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .font_semibold()
                                .child(name.to_owned()),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(availability)
                                .child(m.state.label()),
                        )
                        .child(
                            Button::new(format!("model-info-{i}"))
                                .small()
                                .ghost()
                                .label(if expanded { "Hide details" } else { "Details" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.models.expanded = if expanded { None } else { Some(i) };
                                    cx.notify()
                                })),
                        ),
                )
                .child(secondary(
                    format!(
                        "{} · {} · {} · {}",
                        m.provider,
                        m.auth,
                        m.auth_status,
                        if m.state == Verification::Unavailable {
                            "Unavailable"
                        } else {
                            "Available"
                        }
                    ),
                    cx,
                ));
            if expanded {
                let levels = option
                    .reasoning_efforts
                    .iter()
                    .map(|v| adaptive::effort_label(&v.value))
                    .collect::<Vec<_>>()
                    .join(" · ");
                let context = m
                    .context
                    .map(|v| format!("{v} tokens"))
                    .unwrap_or_else(|| "Unknown".into());
                let vision = match m.vision {
                    Some(true) => "Declared",
                    Some(false) => "Unsupported",
                    None => "Unknown",
                };
                let date = m
                    .last_seen
                    .and_then(chrono::DateTime::from_timestamp_millis)
                    .map(|t| {
                        t.with_timezone(&chrono::Local)
                            .format("%b %d · %H:%M")
                            .to_string()
                    })
                    .unwrap_or_default();
                item = item
                    .child(secondary(
                        format!(
                            "Reasoning  ·  {}",
                            if levels.is_empty() {
                                "No levels reported"
                            } else {
                                &levels
                            }
                        ),
                        cx,
                    ))
                    .child(secondary(
                        format!("Context  ·  {context}     Image input  ·  {vision}"),
                        cx,
                    ))
                    .child(secondary(
                        format!(
                            "{} · {} · {} completed turns in the recent sample",
                            m.latest, date, m.turns
                        ),
                        cx,
                    ))
                    .child(secondary(
                        format!(
                            "Last turn  ·  {}  ·  {}",
                            m.last_ms
                                .map(|ms| format!("{:.1} s", ms as f64 / 1000.))
                                .unwrap_or_else(|| "Duration unknown".into()),
                            m.tokens
                                .map(|t| format!("{t} tokens"))
                                .unwrap_or_else(|| "Usage unknown".into())
                        ),
                        cx,
                    ))
                    .child(secondary(
                        format!(
                            "Switching · {}",
                            m.switching
                                .unwrap_or("Requires a runtime check for this chat")
                        ),
                        cx,
                    ));
                let mut checks = h_flex().gap_2().flex_wrap();
                for (name, passed) in m.checks.results() {
                    checks = checks.child(
                        div()
                            .text_xs()
                            .text_color(if passed {
                                cx.theme().success
                            } else {
                                cx.theme().muted_foreground
                            })
                            .child(format!(
                                "{name} · {}",
                                if passed { "Observed" } else { "Untested" }
                            )),
                    );
                }
                item = item.child(checks).child(secondary(
                    format!(
                        "{} · {} · Catalog revision {}",
                        option.agent_label,
                        option.selection.model_id().unwrap_or("Default"),
                        reg.revision
                    ),
                    cx,
                ));
            }
            body = body.child(item);
        }
        body.into_any_element()
    }
    pub(super) fn model_panel(&self, cx: &Context<Self>) -> AnyElement {
        let vm = &self.models;
        let current = vm.current.clone();
        let mut layout = v_flex().w_full().max_w(px(880.)).gap_3().flex_none();
        let mut bar = h_flex()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(
                Button::new("model-home")
                    .small()
                    .ghost()
                    .icon(IconName::ChevronLeft)
                    .label("Home")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.models.open = false;
                        this.models.confirm = None;
                        cx.notify()
                    })),
            )
            .child(title("Models & reasoning"))
            .child(div().flex_1())
            .child(
                Button::new("model-refresh")
                    .small()
                    .ghost()
                    .label("Refresh")
                    .disabled(vm.query.is_some())
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.open_models(current.clone(), cx)),
                    ),
            );
        if vm.current.is_some() {
            bar = bar.child(
                Button::new("model-catalog")
                    .small()
                    .label("All models")
                    .on_click(cx.listener(|this, _, _, cx| this.open_models(None, cx))),
            );
        }
        layout = layout.child(bar);
        if let Some(error) = &vm.error {
            layout = layout.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().warning)
                    .child(error.clone()),
            )
        }
        if let Some(id) = &vm.current {
            if let Some(s) = self.registered_session(id.as_str()) {
                let state = self
                    .cryosphere_view(id.as_str())
                    .and_then(|v| v.runtime_selection.as_ref())
                    .into_iter()
                    .chain(vm.selected.as_ref())
                    .max_by_key(|v| v.selection_revision);
                let policy = vm.book.policy(s, Scope::Chat);
                let mut card = panel(cx)
                    .child(title(format!(
                        "{} · {}",
                        runtime_agent_label(&self.agent_snapshots, &s.agent_id),
                        s.title
                    )))
                    .child(secondary(
                        format!(
                            "{} · {}{}",
                            s.workspace_root,
                            policy.mode.label(),
                            if policy.locked { " · Locked" } else { "" }
                        ),
                        cx,
                    ));
                if let Some(state) = state {
                    let base = &state.effective;
                    let auth = match base.auth_source {
                        vibex_core::RuntimeAuthSource::AgentAccount { .. } => {
                            "Agent account · Allowance unavailable"
                        }
                        vibex_core::RuntimeAuthSource::ProviderProfile { .. } => {
                            "Provider profile · Balance unavailable"
                        }
                        _ => "Model route · Check Usage",
                    };
                    card = card
                        .child(title(format!(
                            "{} · {}",
                            base.model_id().unwrap_or("Agent default"),
                            base.reasoning_effort
                                .as_deref()
                                .map(adaptive::effort_label)
                                .unwrap_or_else(|| "Default effort".into())
                        )))
                        .child(secondary(auth, cx));
                    if state.status == SessionRuntimeSelectionStatus::FailedUsingPrevious {
                        card = card.child(secondary(
                            "The last change failed. The previous settings are still active.",
                            cx,
                        ));
                    }
                    let mut actions = h_flex().flex_wrap().gap_1();
                    if policy.mode != Mode::Disabled
                        && !policy.locked
                        && vm.book.pending(id).is_none()
                    {
                        for (i, (name, direction)) in [
                            ("More reasoning", Direction::Deeper),
                            ("Use preferred effort", Direction::Preferred),
                            ("Less reasoning", Direction::Lighter),
                            ("Another model", Direction::DifferentModel),
                            ("Ask for guidance", Direction::Help),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            if direction == Direction::Preferred && policy.preferred.is_none() {
                                continue;
                            }
                            actions = actions.child(self.change_policy(
                                name,
                                format!("assess-{i}"),
                                false,
                                Action::Assess(direction),
                                cx,
                            ));
                        }
                    }
                    actions = actions
                        .child(
                            Button::new("edit-policy")
                                .small()
                                .ghost()
                                .label(if vm.scope.is_some() {
                                    "Hide settings"
                                } else {
                                    "Edit settings"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.models.scope = if this.models.scope.is_some() {
                                        None
                                    } else {
                                        Some(Scope::Chat)
                                    };
                                    cx.notify()
                                })),
                        )
                        .child(
                            Button::new("model-history")
                                .small()
                                .ghost()
                                .label(if vm.history {
                                    "Hide history"
                                } else {
                                    "History"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.models.history = !this.models.history;
                                    cx.notify()
                                })),
                        );
                    layout = layout.child(card.child(actions));
                    for e in vm
                        .book
                        .events
                        .iter()
                        .rev()
                        .filter(|e| {
                            e.session == *id
                                && (vm.history
                                    || e.pending()
                                    || e.status == "Applying"
                                    || e.status == "Needs guidance")
                        })
                        .take(12)
                    {
                        layout = layout.child(self.model_review(
                            e,
                            s.state == AgentSessionState::Idle
                                && state.status == SessionRuntimeSelectionStatus::Ready,
                            cx,
                        ));
                    }
                    if let Some(scope) = vm.scope {
                        layout = layout.child(self.policy_editor(s, scope, base, cx))
                    }
                } else {
                    layout = layout.child(card.child(secondary(
                        "Open this chat to finish connecting its agent, then refresh.",
                        cx,
                    )))
                }
            } else {
                layout = layout.child(secondary("This chat is no longer available.", cx))
            }
        } else {
            let mut chats = panel(cx).child(title("Your chats"));
            let mut count = 0;
            for s in self
                .sessions
                .iter()
                .chain(self.delegated_sessions.values())
                .filter(|s| {
                    s.archived_at_ms.is_none()
                        && s.deleted_at_ms.is_none()
                        && s.transport == vibex_core::SessionTransport::Acp
                        && !self.is_side_chat_session_id(s.id.as_str())
                        && !self.session_hidden_from_sidebar(s.id.as_str())
                        && self
                            .new_session_workspace
                            .project_id
                            .as_ref()
                            .is_none_or(|project| s.project_id == *project)
                })
            {
                let id = s.id.clone();
                let state = self
                    .cryosphere_view(id.as_str())
                    .and_then(|v| v.runtime_selection.as_ref());
                let current = state
                    .map(|v| {
                        format!(
                            "{} · {}",
                            v.effective.model_id().unwrap_or("Agent default"),
                            v.effective
                                .reasoning_effort
                                .as_deref()
                                .map(adaptive::effort_label)
                                .unwrap_or_else(|| "Default effort".into())
                        )
                    })
                    .unwrap_or_default();
                let hint = if vm.book.pending(&id).is_some() {
                    "Review"
                } else {
                    vm.book.policy(s, Scope::Chat).mode.label()
                };
                chats = chats.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .child(
                            v_flex()
                                .min_w_0()
                                .flex_1()
                                .child(title(format!("{} · {}", s.agent_id, s.title)).truncate())
                                .child(secondary(current, cx).truncate()),
                        )
                        .child(
                            Button::new(format!("manage-{id}"))
                                .small()
                                .label(hint)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_models(Some(id.clone()), cx)
                                })),
                        ),
                );
                count += 1;
                if count == 12 {
                    break;
                }
            }
            if count == 0 {
                chats = chats.child(secondary(
                    "Start an agent chat to set its model and reasoning preferences.",
                    cx,
                ))
            }
            layout = layout.child(chats).child(self.compatibility_page(cx));
        }
        v_flex()
            .id("cryosphere-models")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .px_5()
            .py_4()
            .items_center()
            .child(layout)
            .into_any_element()
    }
}
