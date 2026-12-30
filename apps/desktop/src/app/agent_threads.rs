//! Native workbench projection. No routing rules or message dispatch in the view.
use super::*;
use vibex_desktop_runtime::thread_view::{Delivery, Ledger, Limits, Status, Thread};
use vibex_desktop_runtime::{ThreadAction as Action, VibexUseService};

#[derive(Default)]
pub(super) struct ThreadPanel {
    pub(super) open: bool,
    task: Option<Task<()>>,
    pub(super) ledger: Ledger,
    error: Option<String>,
    project: Option<vibex_core::ProjectId>,
    selected: Option<VibexSessionId>,
    busy: bool,
    pub(super) audit: bool,
    pub(super) featured: Option<String>,
    details: bool,
    page: usize,
}
fn delivery_label(state: &Delivery) -> &'static str {
    match state {
        Delivery::Review => "Needs review",
        Delivery::Approved => "Approved",
        Delivery::Queued => "Waiting to send",
        Delivery::Delivered => "Delivered",
        Delivery::Rejected => "Rejected",
        Delivery::Failed => "Send failed",
        Delivery::Uncertain => "Delivery unconfirmed",
    }
}
fn stamp(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|v| {
            v.with_timezone(&chrono::Local)
                .format("%b %d · %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}
fn label(t: &Thread) -> String {
    format!("{}  ↔  {}", t.peers[0].agent, t.peers[1].agent)
}

fn sender_identity(agent: &str, model: Option<&str>, cx: &App) -> AnyElement {
    let icon = model
        .and_then(|id| model_brand_icon(id, px(16.), Some(cx.theme().foreground)))
        .unwrap_or_else(|| runtime_agent_icon(agent));
    h_flex()
        .items_center()
        .min_w_0()
        .gap_2()
        .child(icon)
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_sm()
                .font_medium()
                .text_color(cx.theme().foreground)
                .child(
                    model
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("{agent} · Model unavailable")),
                ),
        )
        .into_any_element()
}
fn status(t: &Thread) -> &'static str {
    match t.status {
        Status::Active => "Active",
        Status::Paused => "Paused",
        Status::Closed => "Closed",
        Status::Expired => "Expired",
        Status::LimitReached => "Limit reached",
    }
}
fn surface(cx: &App) -> Div {
    v_flex()
        .min_w_0()
        .gap_2()
        .p_3()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(theme::semantic_color("card", true))
}
impl VibexWorkbench {
    pub(super) fn threads_available(&self) -> bool {
        self.runtime.is_some()
            && self.runtime_switch_pending.is_none()
            && self.ui_state.sidebar.active_authority() == SidebarUiState::LOCAL_AUTHORITY
    }
    pub(super) fn watch_agent_threads(
        &mut self,
        service: Arc<VibexUseService>,
        cx: &mut Context<Self>,
    ) {
        let mut updates = service.watch_threads();
        let service = Arc::downgrade(&service);
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let runner = gpui_tokio::Tokio::spawn(cx, async move {
            loop {
                let Some(runtime) = service.upgrade() else {
                    break;
                };
                let snapshot = runtime.thread_snapshot();
                drop(runtime);
                let mut delay = None;
                if let Ok(book) = &snapshot {
                    for t in &book.threads {
                        if let Some(l) = book.projects.get(&t.project)
                            && matches!(t.status, Status::Active | Status::Paused)
                        {
                            let ms = (t.updated + i64::from(l.hours) * 3_600_000
                                - vibex_core::unix_timestamp_ms())
                            .max(50) as u64;
                            delay = Some(delay.unwrap_or(u64::MAX).min(ms));
                        }
                        if t.messages
                            .iter()
                            .any(|m| matches!(m.state, Delivery::Approved | Delivery::Queued))
                        {
                            delay = Some(1800);
                        }
                    }
                }
                if tx.send(snapshot).await.is_err() {
                    break;
                }
                tokio::select! {
                changed=updates.changed()=>if changed.is_err(){break},
                _=tx.closed()=>break,
                _=tokio::time::sleep(std::time::Duration::from_millis(delay.unwrap_or(0))),if delay.is_some()=>{}
                }
            }
        });
        self.threads = ThreadPanel::default();
        self.threads.task = Some(cx.spawn(
            async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                while let Some(snapshot) = rx.recv().await {
                    if entity
                        .update(cx, |this, cx| {
                            match snapshot {
                                Ok(b) => this.threads.ledger = b,
                                Err(_) => {
                                    this.threads.error = Some("Thread history unavailable".into())
                                }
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
    fn thread_action_button(
        &self,
        id: String,
        title: &str,
        action: Action,
        cx: &Context<Self>,
    ) -> AnyElement {
        Button::new(id)
            .small()
            .label(title.to_owned())
            .disabled(self.threads.busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.threads_available() || this.threads.busy {
                    return;
                }
                let Some(service) = this.runtime.as_ref().map(|r| r.vibex_use()) else {
                    return;
                };
                let command = action.clone();
                this.threads.busy = true;
                this.threads.error = None;
                let runner =
                    gpui_tokio::Tokio::spawn(cx, async move { service.thread_action(command) });
                cx.spawn(
                    async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                        let outcome = runner.await;
                        let _ = entity.update(cx, |this, cx| {
                            this.threads.busy = false;
                            match outcome {
                                Ok(Ok(())) => this.threads.selected = None,
                                Ok(Err(e)) => this.threads.error = Some(e.message),
                                Err(_) => this.threads.error = Some("Runtime unavailable".into()),
                            }
                            cx.notify()
                        });
                    },
                )
                .detach();
                cx.notify();
            }))
            .into_any_element()
    }
    pub(super) fn conversation_window(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let book = &self.threads.ledger;
        if !self.threads_available() || !book.enabled || book.projects.is_empty() {
            return None;
        }
        // The ledger is bounded. Keep only three references while merging thread
        // tails, without loading transcripts or querying providers on render.
        let mut latest = Vec::with_capacity(4);
        let (mut active, mut limited, mut reviews) = (0, 0, 0);
        for thread in &book.threads {
            if self
                .new_session_workspace
                .project_id
                .as_ref()
                .is_some_and(|p| p.as_str() != thread.project)
                || !book.projects.contains_key(&thread.project)
            {
                continue;
            }
            active += usize::from(thread.status == Status::Active);
            limited += usize::from(thread.status == Status::LimitReached);
            reviews += usize::from(
                thread
                    .messages
                    .last()
                    .is_some_and(|m| m.state == Delivery::Review),
            );
            for note in thread.messages.iter().rev().take(3) {
                let pos = latest.partition_point(|&(at, _, _)| at >= note.at);
                if pos < 3 {
                    latest.insert(pos, (note.at, thread, note));
                    latest.truncate(3);
                }
            }
        }
        let theme = cx.theme();
        let mut panel = surface(cx).p_2().gap_1().child(
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_medium()
                        .child(locale::text(
                            "Agent conversations",
                            "智能体对话",
                            "代理程式對話",
                        )),
                )
                .child(
                    Button::new("thread-all")
                        .small()
                        .ghost()
                        .label(locale::text("View all", "查看全部", "查看全部"))
                        .icon(IconName::ChevronRight)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.threads.open = true;
                            this.threads.audit = false;
                            this.threads.featured = None;
                            this.threads.error = None;
                            cx.notify()
                        })),
                ),
        );
        let mut summary = format!("{active} active · {reviews} to review");
        if limited > 0 {
            summary.push_str(&format!(" · {limited} at limit"))
        }
        panel = panel.child(
            div()
                .text_xs()
                .truncate()
                .text_color(if reviews > 0 {
                    theme.warning
                } else {
                    theme.muted_foreground
                })
                .child(summary),
        );
        if latest.is_empty() {
            panel = panel.child(
                div()
                    .p_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(locale::text("No messages yet", "暂无消息", "尚無訊息")),
            );
        }
        for (_, thread, note) in latest {
            let sender = &thread.peers[note.sender];
            let target = &thread.peers[1 - note.sender];
            let model = note.sender_model.as_deref();
            let thread_id = thread.id.clone();
            let detail = format!(
                "{} · {} ({}) → {} ({}) · {} · {:?} · {}",
                model.unwrap_or("Model unavailable"),
                sender.agent,
                sender.session.as_str(),
                target.agent,
                target.session.as_str(),
                stamp(note.at),
                note.state,
                note.body
            );
            let color = match note.state {
                Delivery::Review => theme.warning,
                Delivery::Failed | Delivery::Uncertain => theme.danger,
                _ => theme.muted_foreground,
            };
            let row = v_flex()
                .w_full()
                .min_w_0()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(sender_identity(
                            &sender.agent,
                            model,
                            cx,
                        )))
                        .child(div().flex_none().text_xs().text_color(color).child(format!(
                            "{}  ·  {}",
                            delivery_label(&note.state),
                            stamp(note.at).rsplit('·').next().unwrap_or_default().trim()
                        ))),
                )
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(note.body.clone()),
                );
            panel = panel.child(button_with_aria_label(
                Button::new(format!("thread-note-{}", note.id))
                    .ghost()
                    .w_full()
                    .h_12()
                    .px_2()
                    .tooltip(detail.clone())
                    .child(row)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.threads.open = true;
                        this.threads.audit = false;
                        this.threads.error = None;
                        this.threads.featured = Some(thread_id.clone());
                        cx.notify()
                    })),
                detail,
            ));
        }
        Some(panel.into_any_element())
    }
    pub(super) fn thread_panel(&self, width: f32, cx: &Context<Self>) -> AnyElement {
        let vm = &self.threads;
        let b = &vm.ledger;
        let theme = cx.theme();
        let mut projects = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for project in self
            .new_session_workspace
            .project_id
            .iter()
            .chain(self.workspaces.iter().map(|(p, _)| &p.id))
            .chain(self.sessions.iter().map(|s| &s.project_id))
        {
            if seen.insert(project.as_str()) {
                projects.push(project);
            }
        }
        let project = vm
            .project
            .as_ref()
            .filter(|id| projects.contains(id))
            .or_else(|| projects.first().copied());
        let sub = |s: String| div().text_sm().text_color(theme.muted_foreground).child(s);
        let header = h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .flex_wrap()
            .child(
                Button::new("threads-back")
                    .small()
                    .ghost()
                    .icon(IconName::ChevronLeft)
                    .label("Home")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.threads.open = false;
                        cx.notify()
                    })),
            )
            .child(div().font_semibold().child("Agent Threads"))
            .child(div().flex_1())
            .child(
                Button::new("threads-details")
                    .small()
                    .ghost()
                    .label(if vm.details { "Hide IDs" } else { "Show IDs" })
                    .tooltip("Show the exact chat, workspace and thread identifiers")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.threads.details = !this.threads.details;
                        cx.notify()
                    })),
            )
            .child(
                Button::new("threads-audit")
                    .small()
                    .ghost()
                    .label(if vm.audit { "Threads" } else { "Activity log" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.threads.audit = !this.threads.audit;
                        cx.notify()
                    })),
            )
            .child(self.thread_action_button(
                "threads-global".into(),
                if b.enabled {
                    "Turn off Agent Threads"
                } else {
                    "Turn on Agent Threads"
                },
                Action::Global(!b.enabled),
                cx,
            ));
        let mut stack = v_flex()
            .w_full()
            .max_w(px(800.))
            .gap_3()
            .min_w_0()
            .child(header)
            .when_some(vm.error.as_ref(), |row, e| {
                row.child(div().text_sm().text_color(theme.warning).child(e.clone()))
            });
        if vm.audit {
            let rate = if b.sent > 0 {
                format!("{}%", b.replies * 100 / b.sent)
            } else {
                "—".into()
            };
            stack=stack.child(surface(cx).child("Lifetime activity").child(sub(format!("Pairs  {}    ·    Notes  {}    ·    Reply rate  {}    ·    Limit hits  {}    ·    Repeats blocked  {}",b.started,b.sent,rate,b.limit_hits,b.duplicates)))
 .child(sub("This log does not track cost or time saved.".into())));
            for e in b.events.iter().rev() {
                stack = stack.child(
                    surface(cx)
                        .child(format!("{}    {}", stamp(e.at), e.event))
                        .child(sub(format!(
                            "{}   {}",
                            e.thread,
                            e.session.as_ref().map(|s| s.as_str()).unwrap_or_default()
                        ))),
                );
            }
        } else {
            let mut setup=surface(cx).child(div().font_medium().child("Connect two chats"))
 .child(sub("Choose two chats in one workspace. You review every message before it goes through. The receiving agent can use its existing tools and permissions. Your provider may charge for each turn.".into()));
            if !b.enabled {
                setup = setup.child(div().text_sm().text_color(theme.primary).child(
                    "First turn on Agent Threads above. Then choose a project and connect two chats.",
                ));
            } else if let Some(pid) = project {
                let name = self
                    .workspaces
                    .iter()
                    .find(|(p, _)| p.id == *pid)
                    .map(|(p, _)| self.sidebar_project_display_name(p))
                    .unwrap_or_else(|| {
                        self.sessions
                            .iter()
                            .find(|s| s.project_id == *pid)
                            .map(|s| {
                                project_name_from_root(self.resolved_locale(), &s.workspace_root)
                            })
                            .unwrap_or_else(|| pid.as_str().to_owned())
                    });
                let config = b.projects.get(pid.as_str()).copied();
                let project_id = pid.as_str().to_owned();
                let row = h_flex()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(name)
                    .when(projects.len() > 1, |row| {
                        let pos = projects.iter().position(|id| *id == pid).unwrap_or(0);
                        let next = projects[(pos + 1) % projects.len()].clone();
                        row.child(
                            Button::new("thread-project-next")
                                .small()
                                .ghost()
                                .label(format!("Next project · {}/{}", pos + 1, projects.len()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.threads.project = Some(next.clone());
                                    this.threads.selected = None;
                                    this.threads.page = 0;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(div().flex_1())
                    .child(self.thread_action_button(
                        "thread-project".into(),
                        if config.is_some() {
                            "Disable project"
                        } else {
                            "Enable project"
                        },
                        Action::Project(project_id.clone(), config.is_none().then(Limits::default)),
                        cx,
                    ));
                setup = setup.child(row);
                if let Some(l) = config {
                    let (n, tokens) = b.usage(&project_id, vibex_core::unix_timestamp_ms());
                    let strict = Limits {
                        messages: 4,
                        hops: 2,
                        daily_messages: 8,
                        daily_tokens: 4096,
                        per_hour: 3,
                        hours: 8,
                    };
                    let next = if l == strict {
                        Limits::default()
                    } else {
                        strict
                    };
                    setup=setup.child(h_flex().flex_wrap().gap_2().items_center().child(sub(format!("24 h   ·   {n}/{} notes   ·   {tokens}/{} estimated input tokens",l.daily_messages,l.daily_tokens))).child(div().flex_1())
 .child(self.thread_action_button("thread-limits".into(),if l==strict{"Use standard limits"}else{"Use lower limits"},Action::Project(project_id.clone(),Some(next)),cx)))
 .child(sub(format!("{} notes per pair   ·   {} direction changes   ·   {} outbound per agent/hour   ·   {} h expiry",l.messages,l.hops,l.per_hour,l.hours)));
                    let mut eligible = Vec::new();
                    for s in self.sessions.iter().chain(self.delegated_sessions.values()) {
                        if s.project_id == *pid
                            && s.archived_at_ms.is_none()
                            && s.deleted_at_ms.is_none()
                            && matches!(
                                s.state,
                                AgentSessionState::Idle
                                    | AgentSessionState::Running
                                    | AgentSessionState::NeedsInput
                            )
                            && s.transport == vibex_core::SessionTransport::Acp
                            && !s.safety.bypass_all_permissions
                            && s.safety.ask_on_risk
                            && !self.is_side_chat_session_id(s.id.as_str())
                        {
                            eligible.push(s)
                        }
                    }
                    let first = vm
                        .selected
                        .as_ref()
                        .and_then(|id| eligible.iter().find(|s| s.id == *id))
                        .copied();
                    if let Some(first) = first {
                        eligible
                            .retain(|s| s.workspace_id == first.workspace_id && s.id != first.id);
                    }
                    let page = vm.page.min(eligible.len().saturating_sub(1) / 5);
                    let mut choose = h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .flex_wrap()
                        .child(div().text_sm().font_medium().child(if let Some(s) = first {
                            format!(
                                "Choose a second chat for {} · {}",
                                s.agent_id.as_str(),
                                s.title
                            )
                        } else {
                            "Choose the first chat".to_owned()
                        }))
                        .child(div().flex_1());
                    if first.is_some() {
                        choose = choose.child(
                            Button::new("thread-clear")
                                .ghost()
                                .small()
                                .label("Clear")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.threads.selected = None;
                                    this.threads.page = 0;
                                    cx.notify()
                                })),
                        )
                    }
                    let pages = eligible.len().div_ceil(5);
                    if eligible.len() > 5 {
                        choose = choose.child(
                            Button::new("thread-page")
                                .ghost()
                                .small()
                                .label(format!(
                                    "More · {}/{}",
                                    page + 1,
                                    eligible.len().div_ceil(5)
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.threads.page =
                                        if page + 1 >= pages { 0 } else { page + 1 };
                                    cx.notify()
                                })),
                        )
                    }
                    setup = setup.child(choose);
                    if eligible.is_empty() {
                        setup = setup.child(sub(
                            "Open two chats in the same workspace. Both agents must support ACP and ask for approval."
                                .into(),
                        ))
                    }
                    for s in eligible.iter().skip(page * 5).take(5) {
                        let id = s.id.clone();
                        let key = format!("pair-{}", id.as_str());
                        let control = if let Some(a) = first {
                            self.thread_action_button(
                                key,
                                "Connect chats",
                                Action::Pair(project_id.clone(), a.id.clone(), id),
                                cx,
                            )
                        } else {
                            Button::new(key)
                                .small()
                                .label("Select")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.threads.selected = Some(id.clone());
                                    this.threads.page = 0;
                                    cx.notify()
                                }))
                                .into_any_element()
                        };
                        setup = setup.child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .child(div().text_sm().truncate().child(format!(
                                            "{}   ·   {}",
                                            s.agent_id.as_str(),
                                            s.title
                                        )))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .truncate()
                                                .child(format!(
                                                    "{}   ·   {}",
                                                    s.id.as_str(),
                                                    s.workspace_root
                                                )),
                                        ),
                                )
                                .child(control),
                        );
                    }
                }
            } else {
                setup = setup.child(sub("Choose a project on Home to see its chats here.".into()))
            }
            let mut ordered = b.threads.iter().collect::<Vec<_>>();
            if let Some(index) = ordered
                .iter()
                .position(|t| vm.featured.as_ref() == Some(&t.id))
            {
                stack = stack.child(self.thread_history(ordered.remove(index), cx));
            }
            ordered.sort_by_key(|t| {
                std::cmp::Reverse((
                    t.messages
                        .last()
                        .is_some_and(|m| m.state == Delivery::Review),
                    t.updated,
                ))
            });
            for t in ordered.iter().filter(|t| {
                t.messages
                    .last()
                    .is_some_and(|m| m.state == Delivery::Review)
            }) {
                stack = stack.child(self.thread_history(t, cx));
            }
            stack = stack.child(setup);
            for t in ordered.iter().filter(|t| {
                !t.messages
                    .last()
                    .is_some_and(|m| m.state == Delivery::Review)
            }) {
                stack = stack.child(self.thread_history(t, cx));
            }
        }
        v_flex()
            .id("thread-view")
            .size_full()
            .min_h_0()
            .items_center()
            .overflow_y_scroll()
            .px(px(if width > 650. { 32. } else { 12. }))
            .py_5()
            .child(stack.flex_none())
            .into_any_element()
    }
    fn thread_history(&self, t: &Thread, cx: &Context<Self>) -> AnyElement {
        let b = &self.threads.ledger;
        let enabled = b.enabled && b.projects.contains_key(&t.project);
        let l = b.projects.get(&t.project).copied().unwrap_or_default();
        let id = &t.id;
        let mut controls = h_flex()
            .gap_2()
            .flex_wrap()
            .items_center()
            .child(div().font_semibold().child(label(t)))
            .child(
                div()
                    .text_sm()
                    .text_color(if t.status == Status::LimitReached {
                        cx.theme().warning
                    } else {
                        cx.theme().primary
                    })
                    .child(status(t)),
            )
            .child(div().flex_1());
        if b.enabled && t.status != Status::Closed {
            if enabled {
                let active = t.status == Status::Active;
                controls = controls.child(self.thread_action_button(
                    format!("resume-{id}"),
                    if active { "Pause" } else { "Reopen" },
                    if active {
                        Action::Pause(id.clone())
                    } else {
                        Action::Resume(id.clone())
                    },
                    cx,
                ));
            }
            controls = controls.child(self.thread_action_button(
                format!("close-{id}"),
                "Close",
                Action::Close(id.clone()),
                cx,
            ));
        }
        let hint = |text: String| {
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(text)
        };
        let mut panel = surface(cx)
            .child(controls)
            .child(hint(format!(
                "{}   ·   {}/{} notes   ·   {}/{} direction changes",
                stamp(t.updated),
                t.messages.len(),
                l.messages,
                t.hops(),
                l.hops
            )))
            .when(self.threads.details, |d| {
                d.child(hint(format!("{}   ·   {}", t.id, t.workspace)))
            });
        for peer in &t.peers {
            let title = self
                .registered_session(peer.session.as_str())
                .map(|s| s.title.as_str())
                .unwrap_or("Unavailable");
            panel = panel.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .flex_1()
                            .truncate()
                            .child(format!("{}   ·   {title}", peer.agent)),
                    )
                    .when(self.threads.details, |d| {
                        d.child(hint(peer.session.as_str().to_owned()))
                    }),
            )
        }
        for m in t.messages.iter().rev() {
            let sender = &t.peers[m.sender];
            let mut row = v_flex()
                .gap_1()
                .p_2()
                .rounded(cx.theme().radius)
                .bg(cx.theme().background)
                .child(sender_identity(
                    &sender.agent,
                    m.sender_model.as_deref(),
                    cx,
                ))
                .child(hint(format!(
                    "{}{}   ·   {}{}   {}",
                    if self.threads.details {
                        format!("{} · {} · ", sender.agent, sender.session.as_str())
                    } else {
                        String::new()
                    },
                    stamp(m.at),
                    delivery_label(&m.state),
                    if m.read { " · read" } else { "" },
                    m.reference.as_deref().unwrap_or_default()
                )))
                .child(div().text_sm().child(m.body.clone()));
            if m.state == Delivery::Review && b.enabled {
                row = row.child(
                    h_flex()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(hint(format!(
                            "Check this untrusted message before sending it to {}",
                            t.peers[1 - m.sender].agent
                        )))
                        .child(div().flex_1())
                        .child(self.thread_action_button(
                            format!("reject-{}", m.id),
                            "Reject",
                            Action::Reject(m.id.clone()),
                            cx,
                        ))
                        .when(enabled && t.status == Status::Active, |r| {
                            r.child(self.thread_action_button(
                                format!("deliver-{}", m.id),
                                "Send once",
                                Action::Deliver(m.id.clone()),
                                cx,
                            ))
                        }),
                );
            }
            panel = panel.child(row);
        }
        panel.into_any_element()
    }
}
