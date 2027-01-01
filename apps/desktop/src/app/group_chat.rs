//! Owner-authored messages for selected local chats. Each recipient uses
//! the normal composer queue, with its own durable queue and permissions.
//! The runtime boundary re-validates every recipient at dispatch and returns
//! a durable per-recipient outcome; this surface keeps the reviewed snapshot
//! visible while the owner sends and retries only the chats that were not sent.
use super::*;
use vibex_desktop_runtime::{
    GroupOutcomeStatus, GroupRecipient, GroupRecipientOutcome, GroupSendRequest,
};

#[derive(Clone)]
struct GroupReviewTarget {
    session_id: VibexSessionId,
    label: String,
    workspace: String,
    binding_id: Option<vibex_core::RuntimeBindingId>,
    selection: String,
}
#[derive(Clone)]
struct GroupReview {
    text: String,
    targets: Vec<GroupReviewTarget>,
}
#[derive(Default)]
pub(super) struct Group {
    pub open: bool,
    recipients: Vec<VibexSessionId>,
    review: Option<GroupReview>,
    history: Vec<(i64, String, String)>,
    pending: Option<Task<()>>,
    error: Option<String>,
    outcomes: Vec<GroupRecipientOutcome>,
    dispatch_key: Option<String>,
    sending: bool,
}
impl VibexWorkbench {
    fn group_candidates(&self) -> Vec<&AgentSession> {
        let project = self.new_session_workspace.project_id.as_ref();
        let mut seen = std::collections::HashSet::new();
        self.sessions
            .iter()
            .chain(self.delegated_sessions.values())
            .filter(|s| {
                project.is_none_or(|p| s.project_id == *p)
                    && s.transport == vibex_core::SessionTransport::Acp
                    && !s.safety.bypass_all_permissions
                    && s.safety.ask_on_risk
                    && s.archived_at_ms.is_none()
                    && s.deleted_at_ms.is_none()
                    && matches!(
                        s.state,
                        AgentSessionState::Idle
                            | AgentSessionState::Running
                            | AgentSessionState::NeedsInput
                    )
                    && !self.is_side_chat_session_id(s.id.as_str())
                    && !self.session_hidden_from_sidebar(s.id.as_str())
                    && seen.insert(s.id.as_str())
            })
            .collect()
    }
    fn group_ready(&self, s: &AgentSession) -> bool {
        s.state == AgentSessionState::Idle
            && !self.session_turn_pending(&s.id)
            && !self.composer_queue.iter().any(|m| m.session_id == s.id)
            && !self
                .runtime_selection_requests_in_flight
                .contains(s.id.as_str())
    }
    fn group_members(&self) -> Option<Vec<&AgentSession>> {
        let chats = self.group_candidates();
        let members = self
            .group
            .recipients
            .iter()
            .map(|id| chats.iter().copied().find(|s| s.id == *id))
            .collect::<Option<Vec<_>>>()?;
        let first = members.first()?;
        if members.len() > 6
            || members
                .iter()
                .any(|s| s.workspace_id != first.workspace_id || s.project_id != first.project_id)
        {
            return None;
        }
        Some(members)
    }
    fn clear_group_review(&mut self) {
        self.group.review = None;
        self.group.outcomes.clear();
        self.group.dispatch_key = None;
        self.group.error = None;
        self.group.sending = false;
    }
    fn group_refresh(&mut self, cx: &mut Context<Self>) {
        let Some(runtime) = self.local_authority() else {
            return;
        };
        let members: Vec<VibexSessionId> = match &self.group.review {
            Some(review) => review.targets.iter().map(|t| t.session_id.clone()).collect(),
            None => match self.group_members() {
                Some(members) => members.iter().map(|s| s.id.clone()).collect(),
                None => return,
            },
        };
        let names = members
            .iter()
            .map(|id| {
                let name = self
                    .group_candidates()
                    .into_iter()
                    .find(|s| s.id == *id)
                    .map(|s| format!("{} · {}", s.agent_id, s.title))
                    .unwrap_or_else(|| id.as_str().to_owned());
                (id.clone(), name)
            })
            .collect::<Vec<_>>();
        let key = self.group.dispatch_key.clone();
        let ids = members;
        self.group.error = None;
        let runner = gpui_tokio::Tokio::spawn(cx, async move {
            let mut messages = Vec::new();
            for (id, name) in names {
                let page = runtime
                    .agent()
                    .fetch_timeline(FetchTimelineRequest {
                        session_id: id,
                        after_sequence: None,
                        before_sequence: None,
                        limit: 36,
                        max_turns: None,
                        max_bytes: Some(128 * 1024),
                    })
                    .await?;
                for item in page.items.iter().rev() {
                    let (sender, body) = match &item.payload {
                        TimelinePayload::UserMessage(m)
                            if matches!(
                                m.provenance,
                                vibex_core::MessageProvenance::HumanInput
                            ) =>
                        {
                            ("You", &m.text)
                        }
                        TimelinePayload::AgentMessage(m) if m.is_final => (name.as_str(), &m.text),
                        _ => continue,
                    };
                    messages.push((
                        item.timestamp_ms,
                        sender.to_string(),
                        body.chars().take(600).collect::<String>(),
                    ));
                }
            }
            messages.sort_by_key(|v| std::cmp::Reverse(v.0));
            messages.truncate(24);
            let statuses = match key.as_deref() {
                Some(key) => Some(runtime.vibex_use().group_status(key, &ids)?),
                None => None,
            };
            Ok::<_, vibex_core::VibexError>((messages, statuses))
        });
        self.group.pending = Some(cx.spawn(
            async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                let result = runner.await;
                let _ = entity.update(cx, |this, cx| {
                    this.group.pending = None;
                    match result {
                        Ok(Ok((rows, statuses))) => {
                            this.group.history = rows;
                            if let Some(statuses) = statuses {
                                this.group.outcomes = statuses;
                            }
                        }
                        _ => this.group.error = Some("Could not load these chats. Try Refresh.".into()),
                    }
                    cx.notify()
                });
            },
        ));
        cx.notify()
    }
    /// Captures the exact binding and selection the owner sees. The runtime
    /// re-checks these at dispatch, so a changed account or model fails instead
    /// of receiving the message without the owner's knowledge.
    fn group_review_targets(&self) -> Result<Vec<GroupReviewTarget>, String> {
        let members = self
            .group_members()
            .ok_or_else(|| "Select 2 to 6 chats in one project and workspace.".to_string())?;
        if members.len() < 2 {
            return Err("Select at least two chats.".into());
        }
        let runtime = self
            .local_authority()
            .ok_or_else(|| "Group chat is available on the local connection only.".to_string())?;
        let mut targets = Vec::new();
        for s in members {
            let state = runtime
                .agent()
                .runtime_selection()
                .get_selection_state(&s.id)
                .map_err(|_| "A chat's model is not ready. Open the chat and try again.".to_string())?;
            if state.status != SessionRuntimeSelectionStatus::Ready
                || state.pending_switch_id.is_some()
                || state.desired != state.effective
                || state.effective.agent_id != s.agent_id
            {
                return Err(
                    "A chat's model or account is still changing. Wait and review again.".into(),
                );
            }
            let Some(binding_id) = state.current_binding_id.clone() else {
                return Err("A chat has no active runtime yet. Send it one message first.".into());
            };
            targets.push(GroupReviewTarget {
                session_id: s.id.clone(),
                label: format!(
                    "{} · {}",
                    runtime_agent_label(&self.agent_snapshots, &s.agent_id),
                    s.title
                ),
                workspace: s.workspace_root.clone(),
                binding_id: Some(binding_id),
                selection: vibex_desktop_runtime::selection_fingerprint(&state.effective),
            });
        }
        Ok(targets)
    }
    fn group_send(&mut self, cx: &mut Context<Self>) {
        if self.group.sending {
            return;
        }
        let Some(review) = self.group.review.clone() else {
            return;
        };
        let Some(runtime) = self.local_authority() else {
            return;
        };
        let key = self
            .group
            .dispatch_key
            .get_or_insert_with(|| format!("group:{}", vibex_core::RequestId::new().as_str()))
            .clone();
        let request = GroupSendRequest {
            dispatch_key: key,
            message: review.text.clone(),
            recipients: review
                .targets
                .iter()
                .map(|target| GroupRecipient {
                    session_id: target.session_id.clone(),
                    binding_id: target.binding_id.clone(),
                    selection: target.selection.clone(),
                })
                .collect(),
        };
        let service = runtime.vibex_use();
        self.group.sending = true;
        self.group.error = None;
        cx.notify();
        let runner = gpui_tokio::Tokio::spawn(cx, async move { service.group_send(request) });
        cx.spawn(async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
            let outcome = runner.await;
            let _ = entity.update(cx, |this, cx| {
                this.group.sending = false;
                match outcome {
                    Ok(Ok(result)) => {
                        this.group.outcomes = result.outcomes;
                        this.group.error = None;
                    }
                    Ok(Err(error)) => {
                        this.group.error = Some(error.message);
                    }
                    Err(_) => {
                        this.group.error = Some(
                            "The send was interrupted. Refresh status before trying again.".into(),
                        );
                    }
                }
                cx.notify()
            });
        })
        .detach();
    }
    pub(super) fn group_panel(&self, cx: &Context<Self>) -> AnyElement {
        let group = &self.group;
        let mut page = v_flex().w_full().max_w(px(860.)).gap_3().flex_none().child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    Button::new("group-home")
                        .small()
                        .ghost()
                        .icon(IconName::ChevronLeft)
                        .label("Home")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.group.open = false;
                            this.clear_group_review();
                            cx.notify()
                        })),
                )
                .child(div().font_semibold().child("Group chat"))
                .child(div().flex_1())
                .child(
                    Button::new("group-reset")
                        .small()
                        .ghost()
                        .label("Clear selection")
                        .disabled(group.sending)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.group = Group {
                                open: true,
                                ..Default::default()
                            };
                            cx.notify()
                        })),
                ),
        );
        let mut options = v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius_lg)
            .bg(theme::semantic_color("card", true))
            .child(div().text_sm().child("Choose 2 to 6 chats in one workspace. Each agent receives your message separately and replies in its own chat."));
        let members = self.group_members().unwrap_or_default();
        let first = members.first().copied();
        let mut count = 0;
        for s in self.group_candidates() {
            if first
                .is_some_and(|m| m.workspace_id != s.workspace_id || m.project_id != s.project_id)
            {
                continue;
            }
            let id = s.id.clone();
            let chosen = group.recipients.contains(&id);
            let ready = self.group_ready(s);
            let label = format!(
                "{} · {} · {}",
                runtime_agent_label(&self.agent_snapshots, &s.agent_id),
                s.title,
                s.workspace_root
            );
            let mut row = h_flex()
                .gap_2()
                .w_full()
                .items_center()
                .child(
                    Button::new(format!("choice-{id}"))
                        .small()
                        .label(if chosen { "Selected" } else { "Select" })
                        .selected(chosen)
                        .disabled(
                            group.sending
                                || group.review.is_some()
                                || (!chosen && group.recipients.len() >= 6),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let group = &mut this.group;
                            if group.recipients.contains(&id) {
                                group.recipients.retain(|other| other != &id)
                            } else if group.recipients.len() < 6 {
                                group.recipients.push(id.clone())
                            }
                            group.history.clear();
                            group.pending = None;
                            this.clear_group_review();
                            cx.notify()
                        })),
                )
                .child(div().min_w_0().flex_1().text_sm().truncate().child(label))
                .child(
                    div()
                        .text_xs()
                        .text_color(if ready {
                            cx.theme().muted_foreground
                        } else {
                            cx.theme().warning
                        })
                        .child(if ready { "Ready" } else { "Busy" }),
                );
            if chosen {
                let id = s.id.clone();
                row = row.child(
                    Button::new(format!("open-chat-{id}"))
                        .small()
                        .ghost()
                        .label("Open")
                        .disabled(group.sending)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.group.open = false;
                            this.select_session(id.clone(), cx)
                        })),
                );
            }
            options = options.child(row);
            count += 1;
        }
        if count == 0 {
            options = options.child(
                div()
                    .text_sm()
                    .child("Start two agent chats in this project first."),
            )
        }
        page = page.child(options);
        if let Some(err) = &group.error {
            page = page.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().warning)
                    .child(err.clone()),
            )
        }
        if let Some(review) = &group.review {
            page = page
                .child(
                    div()
                        .p_3()
                        .text_sm()
                        .bg(theme::semantic_color("card", true))
                        .rounded(cx.theme().radius_lg)
                        .child(review.text.clone()),
                )
                .child(
                    div()
                        .font_semibold()
                        .text_sm()
                        .child(format!("Recipients ({})", review.targets.len())),
                );
            let mut recipients = v_flex().w_full().gap_1();
            for target in &review.targets {
                recipients = recipients.child(
                    div()
                        .text_sm()
                        .child(format!("{} — {}", target.label, target.workspace)),
                );
            }
            page = page.child(recipients);
            if !group.outcomes.is_empty() {
                let mut outcomes = v_flex().w_full().gap_1();
                for outcome in &group.outcomes {
                    let label = review
                        .targets
                        .iter()
                        .find(|t| t.session_id == outcome.session_id)
                        .map(|t| t.label.clone())
                        .unwrap_or_else(|| outcome.session_id.as_str().to_owned());
                    outcomes = outcomes.child(
                        div()
                            .text_sm()
                            .text_color(match outcome.status {
                                GroupOutcomeStatus::Delivered | GroupOutcomeStatus::Queued => {
                                    cx.theme().primary
                                }
                                GroupOutcomeStatus::Failed | GroupOutcomeStatus::Uncertain => {
                                    cx.theme().warning
                                }
                                GroupOutcomeStatus::Skipped => cx.theme().muted_foreground,
                            })
                            .child(format!(
                                "{label} — {}: {}",
                                outcome.status.label(),
                                outcome.message
                            )),
                    );
                }
                page = page.child(outcomes);
            }
            let all_done = !group.outcomes.is_empty()
                && group.outcomes.iter().all(|o| {
                    matches!(
                        o.status,
                        GroupOutcomeStatus::Queued | GroupOutcomeStatus::Delivered
                    )
                });
            let retry_count = group
                .outcomes
                .iter()
                .filter(|o| matches!(o.status, GroupOutcomeStatus::Failed | GroupOutcomeStatus::Skipped))
                .count();
            page = page
                .child(div().text_sm().child("Each chat can start a separate billable turn. Agents can work on the same files."))
                .child(h_flex().gap_2().flex_wrap()
                    .child(Button::new("group-edit").small().label("Edit").disabled(group.sending).on_click(cx.listener(|this,_,_,cx|{
                        this.clear_group_review();
                        cx.notify()
                    })))
                    .child(if all_done {
                        Button::new("group-done").small().label("Submitted to all chats").disabled(true)
                    } else {
                        let label = if group.sending {
                            "Sending".to_string()
                        } else if group.outcomes.is_empty() {
                            format!("Send to {} chats", review.targets.len())
                        } else {
                            format!("Retry {} not-sent chats", retry_count)
                        };
                        Button::new("group-send").small().label(label).disabled(group.sending).on_click(cx.listener(|this,_,_,cx| this.group_send(cx)))
                    })
                    .child(Button::new("group-review-refresh").small().ghost()
                        .label(if group.pending.is_some() { "Loading" } else { "Refresh replies" })
                        .disabled(group.pending.is_some() || group.sending)
                        .on_click(cx.listener(|this,_,_,cx| this.group_refresh(cx)))));
        } else {
            page = page.child(Textarea::new(&self.group_input)).child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Button::new("group-review")
                            .small()
                            .label("Review message")
                            .disabled(members.len() < 2)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let text = this.group_input.read(cx).value().trim().to_string();
                                if text.is_empty() || text.len() > 16_000 {
                                    this.group.error =
                                        Some("Enter a message of up to 16,000 bytes.".into());
                                } else {
                                    match this.group_review_targets() {
                                        Ok(targets) => {
                                            this.group.review = Some(GroupReview { text, targets });
                                            this.group.outcomes.clear();
                                            this.group.dispatch_key = None;
                                            this.group.error = None;
                                        }
                                        Err(error) => this.group.error = Some(error),
                                    }
                                }
                                cx.notify()
                            })),
                    )
                    .child(
                        Button::new("group-refresh")
                            .small()
                            .ghost()
                            .label(if group.pending.is_some() {
                                "Loading"
                            } else {
                                "Refresh replies"
                            })
                            .disabled(members.is_empty() || group.pending.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.group_refresh(cx))),
                    ),
            );
        }
        if !group.history.is_empty() {
            page = page.child(
                div()
                    .font_semibold()
                    .child("Recent messages from these chats"),
            );
            for (at, who, body) in &group.history {
                let stamp = chrono::DateTime::from_timestamp_millis(*at)
                    .map(|t| {
                        t.with_timezone(&chrono::Local)
                            .format("%b %d · %H:%M")
                            .to_string()
                    })
                    .unwrap_or_default();
                page = page.child(
                    v_flex()
                        .gap_1()
                        .p_3()
                        .bg(theme::semantic_color("card", true))
                        .rounded(cx.theme().radius_lg)
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().primary)
                                .child(format!("{who} · {stamp}")),
                        )
                        .child(div().text_sm().child(body.clone())),
                );
            }
        }
        v_flex()
            .id("group-chat")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .px_5()
            .py_4()
            .items_center()
            .child(page)
            .into_any_element()
    }
}
