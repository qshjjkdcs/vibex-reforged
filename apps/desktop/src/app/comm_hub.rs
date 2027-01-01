//! Agent Communication Hub: owner-facing surface over the durable hub.
//!
//! The page reads the local runtime's hub snapshot and real message rows only.
//! It never synthesizes agent activity: empty channels stay empty, failures are
//! shown as failures, and owner input goes through the same durable post path
//! as agent input.
use super::*;
use std::collections::BTreeSet;
use std::time::Duration;
use vibex_desktop_runtime::{
    HubAction, HubChannel, HubChannelKind, HubFullAccessRequest, HubHumanPostRequest, HubMessage,
    HubPage, HubReadRequest, HubReference, HubScopeCandidate, HubSearchRequest, HubSearchResults,
    HubSnapshot, HUB_MAX_REFERENCES,
};

#[derive(Clone, Copy)]
enum HubLimitKind {
    AgentMessages,
    AgentWakes,
    ChannelWakes,
    Consecutive,
    Unproductive,
}

impl HubLimitKind {
    fn key(self) -> &'static str {
        match self {
            Self::AgentMessages => "agent-messages",
            Self::AgentWakes => "agent-wakes",
            Self::ChannelWakes => "channel-wakes",
            Self::Consecutive => "consecutive",
            Self::Unproductive => "unproductive",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::AgentMessages => "Agent messages / hr",
            Self::AgentWakes => "Wakes / agent / hr",
            Self::ChannelWakes => "Wakes / channel / hr",
            Self::Consecutive => "Pause after agent messages",
            Self::Unproductive => "Low-novelty replies before close",
        }
    }

    fn bounds(self) -> (u32, u32) {
        match self {
            Self::AgentMessages => (5, 300),
            Self::AgentWakes => (1, 120),
            Self::ChannelWakes => (1, 300),
            Self::Consecutive => (2, 100),
            Self::Unproductive => (2, 20),
        }
    }

    fn step(self) -> u32 {
        match self {
            Self::AgentMessages | Self::ChannelWakes => 5,
            Self::AgentWakes | Self::Consecutive | Self::Unproductive => 1,
        }
    }
}

pub(super) struct CommHubPanel {
    pub open: bool,
    /// The project whose Team chat the owner opened. Each project resolves its
    /// own scope rather than borrowing whichever hub is busiest globally.
    scope_project_id: Option<String>,
    team_only: bool,
    scope: Option<HubScopeCandidate>,
    snapshot: Option<HubSnapshot>,
    channel_id: Option<String>,
    /// When set, the feed is restricted to this root message and its replies.
    thread_root: Option<String>,
    page: Option<HubPage>,
    /// When set, the feed is anchored to include this sequence (used when a
    /// search hit opens older history). A normal refresh keeps this view until
    /// the owner chooses Show latest or switches channels.
    anchor_seq: Option<i64>,
    search: Option<HubSearchResults>,
    /// Whether the search box also filters to the selected conversation.
    search_current_channel: bool,
    mentions: BTreeSet<String>,
    reply_to: Option<String>,
    loading: bool,
    searching: bool,
    sending: bool,
    busy: bool,
    error: Option<String>,
    notice: Option<String>,
    confirm_full_access: Option<String>,
    clear_draft: bool,
    attachments: Vec<HubReference>,
    attachment_task: Option<Task<()>>,
    side_width: f32,
    pub(super) pending: Option<Task<()>>,
    pub(super) monitor: Option<Task<()>>,
    scroll: ScrollHandle,
    generation: u64,
}

impl Default for CommHubPanel {
    fn default() -> Self {
        Self {
            open: false,
            scope_project_id: None,
            team_only: false,
            scope: None,
            snapshot: None,
            channel_id: None,
            thread_root: None,
            page: None,
            anchor_seq: None,
            search: None,
            search_current_channel: false,
            mentions: BTreeSet::new(),
            reply_to: None,
            loading: false,
            searching: false,
            sending: false,
            busy: false,
            error: None,
            notice: None,
            confirm_full_access: None,
            clear_draft: false,
            attachments: Vec::new(),
            attachment_task: None,
            side_width: 256.0,
            pending: None,
            monitor: None,
            scroll: ScrollHandle::new(),
            generation: 0,
        }
    }
}

fn hub_time(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|value| {
            value
                .with_timezone(&chrono::Local)
                .format("%b %d · %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn hub_token_label(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

fn hub_model_label(model: Option<&str>) -> String {
    let Some(raw) = model.filter(|value| !value.trim().is_empty()) else {
        return "Model unavailable".into();
    };
    let lower = raw.to_ascii_lowercase();
    if lower.contains("gpt-6.3-astra") {
        "GPT-6.3 Astra".into()
    } else if lower.contains("gpt-6.2-sol") {
        "GPT-6.2 Sol".into()
    } else if lower.contains("gpt-6.1-terra") {
        "GPT-6.1 Terra".into()
    } else if lower.contains("gpt-6-luna") {
        "GPT-6 Luna".into()
    } else if lower.contains("deepseek") && lower.contains("flash") {
        "DeepSeek V4.1 Flash".into()
    } else {
        raw.to_string()
    }
}

fn hub_state_label(state: &str) -> &'static str {
    match state {
        "running" | "starting" => "Working",
        "needs_input" => "Waiting for input",
        "idle" => "Idle",
        "error" => "Error",
        "not_bound" => "No chat linked",
        "closed" => "Closed",
        "archived" => "Archived",
        _ => "Unavailable",
    }
}

fn hub_state_color(state: &str, cx: &App) -> gpui::Hsla {
    match state {
        "running" | "starting" => cx.theme().success,
        "needs_input" | "error" => cx.theme().warning,
        "idle" => cx.theme().primary,
        _ => cx.theme().muted_foreground,
    }
}

fn hub_kind_label(kind: &str) -> Option<&'static str> {
    match kind {
        "assistance_request" => Some("Assistance requested"),
        "escalation" => Some("Escalation"),
        "verification_request" => Some("Independent verification requested"),
        "verification_result" => Some("Independent verification result"),
        _ => None,
    }
}

fn hub_delivery_label(status: &str) -> &'static str {
    match status {
        "delivered" => "Delivered",
        "queued" => "Queued",
        "pending" => "Pending",
        "failed" => "Failed",
        "skipped" => "Skipped",
        "uncertain" => "Unconfirmed",
        _ => "Recorded",
    }
}

fn hub_delivery_color(status: &str, cx: &App) -> gpui::Hsla {
    match status {
        "delivered" => cx.theme().success,
        "pending" | "queued" | "uncertain" => cx.theme().warning,
        "failed" => cx.theme().danger,
        _ => cx.theme().muted_foreground,
    }
}

fn hub_text(value: impl Into<SharedString>, cx: &App) -> AnyElement {
    div()
        .min_w_0()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(value.into())
        .into_any_element()
}

fn hub_badge(label: impl Into<SharedString>, color: gpui::Hsla, _cx: &App) -> AnyElement {
    div()
        .flex_none()
        .rounded_full()
        .px_2()
        .py(px(1.))
        .text_xs()
        .text_color(color)
        .bg(color.opacity(0.12))
        .child(label.into())
        .into_any_element()
}

fn hub_code_block(code: &str, cx: &App) -> AnyElement {
    // GPUI lays out plain text with normal whitespace. Non-breaking spaces keep
    // code indentation visible while still allowing normal theme-aware colors.
    let preserved = code
        .trim_end()
        .lines()
        .map(|line| line.replace(' ', "\u{00a0}"))
        .collect::<Vec<_>>()
        .join("\n");
    div()
        .w_full()
        .min_w_0()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().muted.opacity(0.45))
        .p_2()
        .child(
            div()
                .min_w_0()
                .text_xs()
                .font_family(cx.theme().mono_font_family.clone())
                .whitespace_normal()
                .child(preserved),
        )
        .into_any_element()
}

fn hub_body(body: &str, cx: &App) -> AnyElement {
    let mut blocks: Vec<AnyElement> = Vec::new();
    let mut text = String::new();
    let mut code = String::new();
    let mut fenced = false;
    let flush_text = |blocks: &mut Vec<AnyElement>, text: &mut String| {
        let value = text.trim();
        if !value.is_empty() {
            blocks.push(
                div()
                    .w_full()
                    .min_w_0()
                    .text_sm()
                    .whitespace_normal()
                    .child(value.to_owned())
                    .into_any_element(),
            );
        }
        text.clear();
    };
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            if fenced {
                blocks.push(hub_code_block(&code, cx));
                code.clear();
                fenced = false;
            } else {
                flush_text(&mut blocks, &mut text);
                fenced = true;
            }
            continue;
        }
        if fenced {
            code.push_str(line);
            code.push('\n');
        } else {
            text.push_str(line);
            text.push('\n');
        }
    }
    if fenced {
        blocks.push(hub_code_block(&code, cx));
    }
    flush_text(&mut blocks, &mut text);
    if blocks.is_empty() {
        blocks.push(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Empty message")
                .into_any_element(),
        );
    }
    v_flex().w_full().min_w_0().gap_2().children(blocks).into_any_element()
}

fn hub_reply_context(page: &HubPage, id: &str) -> Option<(String, String)> {
    page.messages.iter().find(|message| message.id == id).map(|message| {
        let sender = if message.sender_kind == "human" {
            "You".to_owned()
        } else {
            message.sender_name.clone()
        };
        let excerpt = message.body.chars().take(120).collect::<String>();
        (sender, excerpt)
    })
}

impl VibexWorkbench {
    fn comm_hub_scope_project_name(&self) -> Option<String> {
        let project_id = self
            .comm_hub
            .scope
            .as_ref()
            .map(|scope| scope.project_id.as_str())
            .or(self.comm_hub.scope_project_id.as_deref())?;
        self.workspaces
            .iter()
            .find(|(project, _)| project.id.as_str() == project_id)
            .map(|(project, _)| self.sidebar_project_display_name(project))
    }

    fn comm_hub_scope_label(&self) -> String {
        if let Some(project) = self.comm_hub_scope_project_name() {
            return project;
        }
        self.comm_hub
            .scope
            .as_ref()
            .map(|scope| {
                if scope.workspace_root.trim().is_empty() {
                    scope.workspace_id.clone()
                } else {
                    scope.workspace_root.clone()
                }
            })
            .unwrap_or_else(|| "No linked workspace".into())
    }

    fn comm_hub_selected_channel(&self) -> Option<&HubChannel> {
        let snapshot = self.comm_hub.snapshot.as_ref()?;
        let selected = self.comm_hub.channel_id.as_deref()?;
        snapshot.channels.iter().find(|channel| channel.id == selected)
    }

    /// Entry points for the standard Vibex Home. The Cryosphere dashboard has
    /// its own toolbar entries, but the hub is not a Cryosphere-theme feature:
    /// it must remain reachable under every active Vibex palette.
    pub(super) fn home_hub_actions(&self, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let project_label = self
            .new_session_workspace
            .project_id
            .as_ref()
            .and_then(|project_id| {
                self.workspaces
                    .iter()
                    .find(|(project, _)| project.id.as_str() == project_id.as_str())
                    .map(|(project, _)| self.sidebar_project_display_name(project))
            });
        let team_label = project_label
            .as_ref()
            .map(|project| format!("Team chat · {project}"))
            .unwrap_or_else(|| "Team chat".to_owned());
        let team_tooltip = project_label
            .as_ref()
            .map(|project| {
                format!(
                    "Open the Team chat for {project}. Every project has its own separate group chat."
                )
            })
            .unwrap_or_else(|| {
                "Open this project's Team chat. Every project has its own separate group chat."
                    .to_owned()
            });
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_center()
            .flex_wrap()
            .gap_2()
            .child(
                Button::new("vibex-team-chat")
                    .small()
                    .ghost()
                    .label(team_label)
                    .tooltip(team_tooltip)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_team_chat(window, cx)
                    })),
            )
            .child(
                Button::new("vibex-agent-hub")
                    .small()
                    .ghost()
                    .label("Agent Hub")
                    .tooltip("Open channels, search and live agent activity for this project")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_comm_hub(window, cx)
                    })),
            )
            .child(
                div()
                    .min_w_0()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("Each project has its own Team chat. Agent Hub adds channels and activity."),
            )
            .into_any_element()
    }

    pub(super) fn open_comm_hub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project_id = self
            .new_session_workspace
            .project_id
            .as_ref()
            .map(|project| project.as_str().to_owned());
        self.open_comm_hub_scoped(project_id, false, window, cx);
    }

    pub(super) fn open_team_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project_id = self
            .new_session_workspace
            .project_id
            .as_ref()
            .map(|project| project.as_str().to_owned());
        self.open_comm_hub_scoped(project_id, true, window, cx);
    }

    pub(super) fn open_team_chat_for_project(
        &mut self,
        project_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_comm_hub_scoped(Some(project_id), true, window, cx);
    }

    pub(in crate::app) fn is_team_chat_open_for_project(&self, project_id: &str) -> bool {
        self.comm_hub.open
            && self.comm_hub.team_only
            && self.comm_hub.scope_project_id.as_deref() == Some(project_id)
    }

    fn open_comm_hub_scoped(
        &mut self,
        project_id: Option<String>,
        team_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.local_authority().is_none() {
            return;
        }
        self.models.open = false;
        self.group.open = false;
        self.threads.open = false;
        self.hierarchy.open = false;
        self.comm_hub.open = true;
        self.comm_hub.scope_project_id = project_id;
        self.comm_hub.team_only = team_only;
        // Resolve this project's own workspace afresh so switching projects
        // never leaves the page pointed at another project's hub.
        self.comm_hub.scope = None;
        self.comm_hub.channel_id = None;
        self.comm_hub.thread_root = None;
        self.comm_hub.page = None;
        self.comm_hub.anchor_seq = None;
        self.comm_hub.search = None;
        self.comm_hub.mentions.clear();
        self.comm_hub.attachments.clear();
        self.comm_hub.attachment_task = None;
        self.comm_hub.reply_to = None;
        self.comm_hub.error = None;
        self.comm_hub.notice = None;
        self.comm_hub.confirm_full_access = None;
        self.comm_hub.generation = self.comm_hub.generation.wrapping_add(1);
        self.comm_hub.pending = None;
        self.comm_hub.monitor = None;
        self.comm_hub_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.comm_hub_search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.watch_comm_hub(cx);
        self.comm_hub_refresh(cx);
        cx.notify();
    }

    fn watch_comm_hub(&mut self, cx: &mut Context<Self>) {
        if self.comm_hub.monitor.is_some() {
            return;
        }
        let Some(runtime) = self.local_authority() else {
            return;
        };
        let mut updates = runtime.vibex_use().watch_hub();
        self.comm_hub.monitor = Some(cx.spawn(
            async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                loop {
                    let timer = cx.background_executor().timer(Duration::from_secs(2));
                    tokio::select! {
                        changed = updates.changed() => {
                            if changed.is_err() {
                                break;
                            }
                        }
                        _ = timer => {}
                    }
                    let Ok(visible) = entity.update(cx, |this, cx| {
                        if !this.comm_hub.open {
                            return false;
                        }
                        if this.comm_hub.pending.is_none() {
                            this.comm_hub_refresh(cx);
                        }
                        true
                    }) else {
                        break;
                    };
                    if !visible {
                        break;
                    }
                }
            },
        ));
    }

    fn close_comm_hub(&mut self) {
        self.comm_hub.open = false;
        self.comm_hub.monitor = None;
        self.comm_hub.pending = None;
        self.comm_hub.attachment_task = None;
    }

    /// Fetch the snapshot and the current feed. The request generation makes
    /// stale results harmless when the owner switches conversations quickly.
    fn comm_hub_refresh(&mut self, cx: &mut Context<Self>) {
        if !self.comm_hub.open {
            return;
        }
        let Some(runtime) = self.local_authority() else {
            return;
        };
        let service = runtime.vibex_use();
        let generation = self.comm_hub.generation.wrapping_add(1);
        self.comm_hub.generation = generation;
        let scope = self.comm_hub.scope.clone();
        let scope_project_id = self.comm_hub.scope_project_id.clone();
        let requested_channel = if self.comm_hub.team_only {
            None
        } else {
            self.comm_hub.channel_id.clone()
        };
        let requested_thread = self.comm_hub.thread_root.clone();
        let before = if requested_thread.is_some() {
            None
        } else {
            self.comm_hub
                .anchor_seq
                .map(|seq| seq.saturating_add(1))
        };
        let initial = self.comm_hub.snapshot.is_none();
        if initial {
            self.comm_hub.loading = true;
        }
        let runner = gpui_tokio::Tokio::spawn(cx, async move {
            let scope = match scope {
                Some(scope) => Some(scope),
                None => match scope_project_id.as_deref() {
                    Some(project_id) => service.hub_scope_for_project(project_id)?,
                    None => service.hub_preferred_scope()?,
                },
            };
            let Some(scope) = scope else {
                return Ok::<_, vibex_core::VibexError>((None, None, None, None));
            };
            let snapshot = service.hub_snapshot(&scope.project_id, &scope.workspace_id)?;
            let mut selected = requested_channel;
            let mut page = None;
            if snapshot.enabled {
                if !selected.as_ref().is_some_and(|id| {
                    snapshot
                        .channels
                        .iter()
                        .any(|channel| &channel.id == id)
                }) {
                    selected = snapshot
                        .channels
                        .iter()
                        .find(|channel| channel.kind == HubChannelKind::Team)
                        .or_else(|| {
                            snapshot
                                .channels
                                .iter()
                                .find(|channel| channel.archived_at_ms.is_none())
                        })
                        .or_else(|| snapshot.channels.first())
                        .map(|channel| channel.id.clone());
                }
                if let Some(channel) = selected.as_ref() {
                    page = Some(service.hub_read(HubReadRequest {
                        channel: channel.clone(),
                        after_seq: None,
                        before_seq: before,
                        limit: Some(60),
                        thread_root: requested_thread.clone(),
                    })?);
                }
            }
            Ok((Some(scope), Some(snapshot), page, selected))
        });
        self.comm_hub.pending = Some(cx.spawn(
            async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                let result = runner.await;
                let _ = entity.update(cx, |this, cx| {
                    if this.comm_hub.generation != generation {
                        return;
                    }
                    this.comm_hub.pending = None;
                    this.comm_hub.loading = false;
                    match result {
                        Ok(Ok((scope, snapshot, page, selected))) => {
                            let enabled =
                                snapshot.as_ref().is_some_and(|snapshot| snapshot.enabled);
                            this.comm_hub.scope = scope;
                            this.comm_hub.snapshot = snapshot;
                            if enabled {
                                this.comm_hub.channel_id = selected;
                                this.comm_hub.page = page;
                                this.comm_hub.scroll.scroll_to_bottom();
                            } else {
                                this.comm_hub.channel_id = None;
                                this.comm_hub.page = None;
                                this.comm_hub.anchor_seq = None;
                            }
                            this.comm_hub.error = None;
                        }
                        Ok(Err(error)) => {
                            this.comm_hub.error = Some(error.message);
                        }
                        Err(_) => {
                            this.comm_hub.error =
                                Some("The hub request was interrupted. Refresh to try again.".into());
                        }
                    }
                    cx.notify();
                });
            },
        ));
        cx.notify();
    }

    fn comm_hub_action(&mut self, action: HubAction, notice: String, cx: &mut Context<Self>) {
        if self.comm_hub.busy {
            return;
        }
        let Some(runtime) = self.local_authority() else {
            return;
        };
        let service = runtime.vibex_use();
        self.comm_hub.busy = true;
        self.comm_hub.error = None;
        self.comm_hub.notice = None;
        cx.notify();
        let runner = gpui_tokio::Tokio::spawn(cx, async move { service.hub_action(action) });
        cx.spawn(async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
            let outcome = runner.await;
            let _ = entity.update(cx, |this, cx| {
                this.comm_hub.busy = false;
                match outcome {
                    Ok(Ok(_)) => {
                        this.comm_hub.notice = Some(notice);
                        this.comm_hub_refresh(cx);
                    }
                    Ok(Err(error)) => this.comm_hub.error = Some(error.message),
                    Err(_) => {
                        this.comm_hub.error =
                            Some("The hub change was interrupted. Refresh to check its state.".into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn comm_hub_adjust_limit(
        &mut self,
        kind: HubLimitKind,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        let Some(snapshot) = self
            .comm_hub
            .snapshot
            .as_ref()
            .filter(|snapshot| snapshot.enabled)
        else {
            return;
        };
        let Some(scope) = self.comm_hub.scope.clone() else {
            return;
        };
        let mut settings = snapshot.settings;
        let (min, max) = kind.bounds();
        let amount = i64::from(delta) * i64::from(kind.step());
        let clamp = |value: u32| {
            (i64::from(value) + amount).clamp(i64::from(min), i64::from(max)) as u32
        };
        match kind {
            HubLimitKind::AgentMessages => {
                settings.hourly_agent_messages = clamp(settings.hourly_agent_messages)
            }
            HubLimitKind::AgentWakes => {
                settings.hourly_agent_wakes = clamp(settings.hourly_agent_wakes)
            }
            HubLimitKind::ChannelWakes => {
                settings.hourly_channel_wakes = clamp(settings.hourly_channel_wakes)
            }
            HubLimitKind::Consecutive => {
                settings.max_consecutive_agent_messages =
                    clamp(settings.max_consecutive_agent_messages)
            }
            HubLimitKind::Unproductive => {
                settings.max_unproductive_agent_messages =
                    clamp(settings.max_unproductive_agent_messages)
            }
        }
        self.comm_hub_action(
            HubAction::SetSettings {
                project_id: scope.project_id,
                workspace_id: scope.workspace_id,
                settings,
            },
            "Communication limits updated.".into(),
            cx,
        );
    }

    fn comm_hub_enable(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = self.comm_hub.scope.clone() else {
            self.comm_hub.error =
                Some("Link at least one enabled agent to a workspace in Agent Hierarchy first.".into());
            cx.notify();
            return;
        };
        self.comm_hub_action(
            HubAction::Enable {
                project_id: scope.project_id,
                workspace_id: scope.workspace_id,
                role_ids: Vec::new(),
            },
            "Agent Communication Hub enabled. Team chat is ready.".into(),
            cx,
        );
    }

    fn comm_hub_toggle_suspend(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.comm_hub.snapshot.as_ref() else {
            return;
        };
        if !snapshot.enabled {
            return;
        }
        let suspended = snapshot.suspended;
        let Some(scope) = self.comm_hub.scope.clone() else {
            return;
        };
        self.comm_hub_action(
            HubAction::SetSuspended {
                project_id: scope.project_id,
                workspace_id: scope.workspace_id,
                suspended: !suspended,
            },
            if suspended {
                "Agent communication resumed.".into()
            } else {
                "Agent communication suspended. History remains readable.".into()
            },
            cx,
        );
    }

    fn comm_hub_toggle_pause(&mut self, cx: &mut Context<Self>) {
        let Some(channel) = self.comm_hub_selected_channel().cloned() else {
            return;
        };
        let paused = channel.paused_at_ms.is_some();
        self.comm_hub_action(
            HubAction::PauseChannel {
                channel_id: channel.id.clone(),
                paused: !paused,
            },
            if paused {
                format!("Resumed #{}.", channel.name)
            } else {
                format!("Paused #{}.", channel.name)
            },
            cx,
        );
    }

    fn comm_hub_toggle_pin(&mut self, message_seq: i64, pinned: bool, cx: &mut Context<Self>) {
        self.comm_hub_action(
            HubAction::PinMessage {
                message_seq,
                pinned: !pinned,
            },
            if pinned {
                "Message unpinned.".into()
            } else {
                "Message pinned.".into()
            },
            cx,
        );
    }

    fn comm_hub_select_channel(&mut self, channel_id: String, cx: &mut Context<Self>) {
        if self.comm_hub.channel_id.as_deref() == Some(channel_id.as_str()) {
            return;
        }
        self.comm_hub.channel_id = Some(channel_id);
        self.comm_hub.thread_root = None;
        self.comm_hub.anchor_seq = None;
        self.comm_hub.page = None;
        self.comm_hub.search = None;
        self.comm_hub.mentions.clear();
        self.comm_hub.attachments.clear();
        self.comm_hub.reply_to = None;
        self.comm_hub.confirm_full_access = None;
        self.comm_hub.clear_draft = true;
        self.comm_hub.notice = None;
        self.comm_hub_refresh(cx);
    }

    fn comm_hub_show_latest(&mut self, cx: &mut Context<Self>) {
        self.comm_hub.anchor_seq = None;
        self.comm_hub.thread_root = None;
        self.comm_hub.page = None;
        self.comm_hub_refresh(cx);
    }

    fn comm_hub_open_thread(
        &mut self,
        channel_id: String,
        root_id: String,
        cx: &mut Context<Self>,
    ) {
        self.comm_hub.channel_id = Some(channel_id);
        self.comm_hub.thread_root = Some(root_id.clone());
        self.comm_hub.reply_to = Some(root_id);
        self.comm_hub.anchor_seq = None;
        self.comm_hub.page = None;
        self.comm_hub.search = None;
        self.comm_hub.confirm_full_access = None;
        self.comm_hub.notice = None;
        self.comm_hub_refresh(cx);
        cx.notify();
    }

    fn comm_hub_close_thread(&mut self, cx: &mut Context<Self>) {
        self.comm_hub.thread_root = None;
        self.comm_hub.reply_to = None;
        self.comm_hub.anchor_seq = None;
        self.comm_hub.page = None;
        self.comm_hub_refresh(cx);
        cx.notify();
    }

    fn comm_hub_toggle_thread_closed(&mut self, cx: &mut Context<Self>) {
        let Some(root_id) = self.comm_hub.thread_root.clone() else {
            return;
        };
        let closed = self
            .comm_hub
            .page
            .as_ref()
            .and_then(|page| page.thread.as_ref())
            .is_some_and(|thread| thread.closed);
        self.comm_hub_action(
            HubAction::CloseThread {
                root_id,
                closed: !closed,
            },
            if closed {
                "Discussion thread reopened.".into()
            } else {
                "Discussion thread closed to new replies.".into()
            },
            cx,
        );
    }

    fn comm_hub_toggle_mention(&mut self, role_id: String, cx: &mut Context<Self>) {
        if self.comm_hub.mentions.contains(&role_id) {
            self.comm_hub.mentions.remove(&role_id);
        } else if self.comm_hub.mentions.len() >= 16 {
            self.comm_hub.error = Some("A message can mention at most sixteen agents.".into());
        } else {
            self.comm_hub.mentions.insert(role_id);
        }
        cx.notify();
    }

    fn comm_hub_add_attachment_path(
        &mut self,
        path: &std::path::Path,
        label: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(path_text) = path.to_str() else {
            self.comm_hub.error = Some("That file path is not valid Unicode.".into());
            cx.notify();
            return false;
        };
        if !path.is_file() {
            self.comm_hub.error = Some("Only files can be attached; folders are not supported.".into());
            cx.notify();
            return false;
        }
        if path_text.len() > 512 {
            self.comm_hub.error = Some("The attached file path is too long for the hub.".into());
            cx.notify();
            return false;
        }
        if self
            .comm_hub
            .attachments
            .iter()
            .any(|attachment| attachment.value == path_text)
        {
            return false;
        }
        if self.comm_hub.attachments.len() >= HUB_MAX_REFERENCES {
            self.comm_hub.error = Some("A message can carry at most eight attachments.".into());
            cx.notify();
            return false;
        }
        let label = label
            .or_else(|| path.file_name().and_then(|name| name.to_str()).map(str::to_owned))
            .unwrap_or_else(|| "Attached file".into())
            .trim()
            .chars()
            .take(120)
            .collect::<String>();
        if label.is_empty() {
            self.comm_hub.error = Some("The attached file needs a display name.".into());
            cx.notify();
            return false;
        }
        self.comm_hub.attachments.push(HubReference {
            kind: "file".into(),
            value: path_text.to_owned(),
            label: Some(label),
        });
        self.comm_hub.error = None;
        cx.notify();
        true
    }

    fn comm_hub_add_attachment_image(&mut self, image: &Image, cx: &mut Context<Self>) -> bool {
        match self.persist_composer_image(image) {
            Ok(path) => {
                let label = format!(
                    "{}.{}",
                    locale::text("Pasted image", "粘贴的图片", "貼上的圖片"),
                    image.format().extension()
                );
                self.comm_hub_add_attachment_path(&path, Some(label), cx);
                true
            }
            Err(error) => {
                self.comm_hub.error = Some(format!("Clipboard image could not be saved: {error}"));
                cx.notify();
                true
            }
        }
    }

    fn comm_hub_capture_paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let composition_active = self.comm_hub_input.update(cx, |input, cx| {
            EntityInputHandler::marked_text_range(input, window, cx).is_some()
        });
        if composition_active {
            return;
        }
        let Some(clipboard) = cx.read_from_clipboard() else {
            return;
        };
        let mut captured = false;
        for entry in clipboard.into_entries() {
            match entry {
                ClipboardEntry::Image(image) => {
                    captured |= self.comm_hub_add_attachment_image(&image, cx);
                }
                ClipboardEntry::ExternalPaths(paths) => {
                    for path in paths.paths() {
                        self.comm_hub_add_attachment_path(path, None, cx);
                        captured = true;
                    }
                }
                ClipboardEntry::String(string) => {
                    if let Some((format, bytes)) = decode_html_data_image(&string.text) {
                        captured |= self
                            .comm_hub_add_attachment_image(&Image::from_bytes(format, bytes), cx);
                    }
                    if let Some(metadata) = string.metadata.as_deref()
                        && let Some((format, bytes)) = decode_html_data_image(metadata)
                    {
                        captured |= self
                            .comm_hub_add_attachment_image(&Image::from_bytes(format, bytes), cx);
                    }
                }
            }
        }
        if captured {
            self.comm_hub_input
                .update(cx, |input, cx| input.focus(window, cx));
            cx.stop_propagation();
        }
        cx.notify();
    }

    fn comm_hub_choose_attachments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.comm_hub.attachment_task.is_some() {
            return;
        }
        let picker = gpui_tokio::Tokio::spawn(cx, async move {
            rfd::AsyncFileDialog::new()
                .set_title(locale::text("Attach files", "添加附件", "新增附件"))
                .pick_files()
                .await
        });
        self.comm_hub.attachment_task = Some(cx.spawn_in(window, async move |entity, cx| {
            let paths = picker.await.ok().flatten();
            let _ = entity.update_in(cx, |this, _window, cx| {
                this.comm_hub.attachment_task = None;
                if let Some(paths) = paths {
                    for path in paths {
                        this.comm_hub_add_attachment_path(path.path(), None, cx);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn comm_hub_send(&mut self, cx: &mut Context<Self>) {
        if self.comm_hub.sending || self.comm_hub.busy {
            return;
        }
        let Some(scope) = self.comm_hub.scope.clone() else {
            return;
        };
        let Some(channel_id) = self.comm_hub.channel_id.clone() else {
            return;
        };
        let raw_body = self.comm_hub_input.read(cx).value().trim().to_string();
        let references = self.comm_hub.attachments.clone();
        if raw_body.is_empty() && references.is_empty() {
            self.comm_hub.error = Some("Write a message or attach a file before sending.".into());
            cx.notify();
            return;
        }
        let body = if raw_body.is_empty() {
            format!(
                "Attached files: {}",
                references
                    .iter()
                    .filter_map(|reference| reference.label.as_deref())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        } else {
            raw_body
        };
        if body.len() > 32_000 {
            self.comm_hub.error = Some("Messages can be at most 32,000 bytes.".into());
            cx.notify();
            return;
        }
        let Some(runtime) = self.local_authority() else {
            return;
        };
        let service = runtime.vibex_use();
        let request = HubHumanPostRequest {
            channel_id,
            body,
            mentions: self.comm_hub.mentions.iter().cloned().collect(),
            reply_to: self
                .comm_hub
                .reply_to
                .clone()
                .or_else(|| self.comm_hub.thread_root.clone()),
            references,
        };
        let _ = scope;
        self.comm_hub.sending = true;
        self.comm_hub.error = None;
        self.comm_hub.notice = None;
        cx.notify();
        let runner = gpui_tokio::Tokio::spawn(cx, async move { service.hub_post_human(request) });
        cx.spawn(async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
            let outcome = runner.await;
            let _ = entity.update(cx, |this, cx| {
                this.comm_hub.sending = false;
                match outcome {
                    Ok(Ok(result)) => {
                        this.comm_hub.clear_draft = true;
                        this.comm_hub.mentions.clear();
                        this.comm_hub.attachments.clear();
                        this.comm_hub.reply_to = None;
                        let attempted = result
                            .deliveries
                            .iter()
                            .filter(|delivery| delivery.status != "skipped")
                            .count();
                        let skipped = result.deliveries.len().saturating_sub(attempted);
                        let mut notice = format!(
                            "Posted to #{}. {} targeted, {} skipped.",
                            result.message.channel_name, attempted, skipped
                        );
                        if result.channel_auto_paused {
                            notice.push_str(
                                " The channel paused after the consecutive agent message limit.",
                            );
                        }
                        if result.thread_auto_closed {
                            notice.push_str(
                                " The thread closed after repeated low-novelty replies; reopen it to continue.",
                            );
                        }
                        this.comm_hub.notice = Some(notice);
                        this.comm_hub_refresh(cx);
                    }
                    Ok(Err(error)) => this.comm_hub.error = Some(error.message),
                    Err(_) => {
                        this.comm_hub.error =
                            Some("The send was interrupted. Refresh before trying again.".into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn comm_hub_search(&mut self, cx: &mut Context<Self>) {
        let query = self.comm_hub_search.read(cx).value().trim().to_string();
        if query.is_empty() {
            self.comm_hub.search = None;
            self.comm_hub.error = None;
            cx.notify();
            return;
        }
        let Some(scope) = self.comm_hub.scope.clone() else {
            return;
        };
        let Some(runtime) = self.local_authority() else {
            return;
        };
        let service = runtime.vibex_use();
        let request = HubSearchRequest {
            project_id: scope.project_id,
            workspace_id: scope.workspace_id,
            query,
            channel: if self.comm_hub.search_current_channel {
                self.comm_hub.channel_id.clone()
            } else {
                None
            },
            limit: Some(30),
        };
        self.comm_hub.searching = true;
        self.comm_hub.error = None;
        let runner = gpui_tokio::Tokio::spawn(cx, async move { service.hub_search(request) });
        cx.spawn(async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
            let outcome = runner.await;
            let _ = entity.update(cx, |this, cx| {
                this.comm_hub.searching = false;
                match outcome {
                    Ok(Ok(results)) => {
                        this.comm_hub.search = Some(results);
                        this.comm_hub.error = None;
                    }
                    Ok(Err(error)) => this.comm_hub.error = Some(error.message),
                    Err(_) => {
                        this.comm_hub.error =
                            Some("The search was interrupted. Try again.".into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn comm_hub_clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.comm_hub.search = None;
        self.comm_hub_search
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    fn comm_hub_open_hit(&mut self, channel_id: String, seq: i64, cx: &mut Context<Self>) {
        self.comm_hub.channel_id = Some(channel_id);
        self.comm_hub.thread_root = None;
        self.comm_hub.anchor_seq = Some(seq);
        self.comm_hub.page = None;
        self.comm_hub.search = None;
        self.comm_hub.mentions.clear();
        self.comm_hub.attachments.clear();
        self.comm_hub.reply_to = None;
        self.comm_hub.confirm_full_access = None;
        self.comm_hub.notice = None;
        self.comm_hub_refresh(cx);
    }

    fn comm_hub_request_full_access(&mut self, role_id: String, cx: &mut Context<Self>) {
        let Some(agent) = self
            .comm_hub
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.agents.iter().find(|agent| agent.role_id == role_id))
        else {
            return;
        };
        if agent.full_access || agent.full_access_pending {
            if agent.full_access {
                self.comm_hub_set_full_access(role_id, false, cx);
            }
        } else {
            self.comm_hub.confirm_full_access = Some(role_id);
            self.comm_hub.error = None;
            self.comm_hub.notice = None;
            cx.notify();
        }
    }

    fn comm_hub_set_full_access(
        &mut self,
        role_id: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self.comm_hub.busy {
            return;
        }
        let Some(scope) = self.comm_hub.scope.clone() else {
            return;
        };
        let Some(runtime) = self.local_authority() else {
            return;
        };
        let service = runtime.vibex_use();
        let request = HubFullAccessRequest {
            project_id: scope.project_id,
            workspace_id: scope.workspace_id,
            role_id,
            enabled,
            confirm_high_risk: enabled,
        };
        self.comm_hub.busy = true;
        self.comm_hub.error = None;
        self.comm_hub.notice = None;
        self.comm_hub.confirm_full_access = None;
        cx.notify();
        let runner = gpui_tokio::Tokio::spawn(cx, async move {
            service.hub_set_full_access(request).await
        });
        cx.spawn(async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
            let outcome = runner.await;
            let _ = entity.update(cx, |this, cx| {
                this.comm_hub.busy = false;
                match outcome {
                    Ok(Ok(_)) => {
                        this.comm_hub.notice = Some(if enabled {
                            "Full access applied through the agent's native runtime mode.".into()
                        } else {
                            "Full access turned off. The previous restricted mode was requested."
                                .into()
                        });
                        this.comm_hub_refresh(cx);
                    }
                    Ok(Err(error)) => this.comm_hub.error = Some(error.message),
                    Err(_) => {
                        this.comm_hub.error =
                            Some("The runtime mode change was interrupted. Refresh to check it.".into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn comm_hub_draft_status_request(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(team) = self
            .comm_hub
            .snapshot
            .as_ref()
            .and_then(|snapshot| {
                snapshot
                    .channels
                    .iter()
                    .find(|channel| channel.kind == HubChannelKind::Team)
            })
            .map(|channel| channel.id.clone())
        {
            self.comm_hub.channel_id = Some(team);
        }
        self.comm_hub.anchor_seq = None;
        self.comm_hub.thread_root = None;
        self.comm_hub.page = None;
        self.comm_hub.search = None;
        self.comm_hub.mentions.clear();
        self.comm_hub.reply_to = None;
        self.comm_hub.notice = Some(
            "A concise status request is in the composer. Review it and send it to the team."
                .into(),
        );
        self.comm_hub_input.update(cx, |input, cx| {
            input.set_value(
                "Please give me a concise status update: what is done, what is blocked, and what do you need from me?",
                window,
                cx,
            );
        });
        self.comm_hub_refresh(cx);
    }

    fn comm_hub_sidebar(&self, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(snapshot) = self.comm_hub.snapshot.as_ref().filter(|snapshot| snapshot.enabled)
        else {
            return div().into_any_element();
        };
        let selected = self.comm_hub.channel_id.as_deref();
        let team = snapshot
            .channels
            .iter()
            .find(|channel| channel.kind == HubChannelKind::Team);
        let mut list = v_flex().w_full().min_w_0().gap_1().p_2().child(
            div()
                .px_1()
                .pb_1()
                .text_xs()
                .font_semibold()
                .text_color(theme.muted_foreground)
                .child("GROUP CHAT"),
        );
        if let Some(team) = team {
            list = list.child(self.comm_hub_channel_row(team, selected, cx));
        }
        let mut public = snapshot
            .channels
            .iter()
            .filter(|channel| !matches!(channel.kind, HubChannelKind::Team | HubChannelKind::Direct))
            .collect::<Vec<_>>();
        public.sort_by_key(|channel| channel.name.to_ascii_lowercase());
        if !public.is_empty() {
            list = list.child(
                div()
                    .px_1()
                    .pt_2()
                    .pb_1()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child("CHANNELS"),
            );
            for channel in public {
                list = list.child(self.comm_hub_channel_row(channel, selected, cx));
            }
        }
        let mut direct = snapshot
            .channels
            .iter()
            .filter(|channel| channel.kind == HubChannelKind::Direct)
            .collect::<Vec<_>>();
        direct.sort_by_key(|channel| channel.name.to_ascii_lowercase());
        if !direct.is_empty() {
            list = list.child(
                div()
                    .px_1()
                    .pt_2()
                    .pb_1()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child("DIRECT"),
            );
            for channel in direct {
                list = list.child(self.comm_hub_channel_row(channel, selected, cx));
            }
        }
        v_flex()
            .w(px(self.comm_hub.side_width))
            .flex_none()
            .h_full()
            .min_h_0()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme::semantic_color("card", theme.is_dark()))
            .child(
                h_flex()
                    .px_2()
                    .pt_2()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().font_semibold().child("Conversations"))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("{} agents", snapshot.agents.len())),
                    ),
            )
            .child(
                div()
                    .id("comm-hub-conversations-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
            .into_any_element()
    }

    fn comm_hub_channel_row(
        &self,
        channel: &HubChannel,
        selected: Option<&str>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let id = channel.id.clone();
        let is_selected = selected == Some(channel.id.as_str());
        let meta = if channel.archived_at_ms.is_some() {
            "Archived".to_owned()
        } else if channel.paused_at_ms.is_some() {
            "Paused".to_owned()
        } else if channel.kind == HubChannelKind::Team {
            format!("Group chat · {} agents", channel.members.len())
        } else if channel.private {
            format!("Private · {} members", channel.members.len())
        } else if channel.task_ref.is_some() {
            format!("Task · {} members", channel.members.len())
        } else {
            format!("{} members", channel.members.len())
        };
        Button::new(format!("comm-hub-channel-{}", channel.id))
            .ghost()
            .w_full()
            .h(px(46.))
            .px_2()
            .selected(is_selected)
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .text_sm()
                                    .when(is_selected, |text| text.font_semibold())
                                    .child(channel.name.clone()),
                            )
                            .when(channel.kind == HubChannelKind::Private, |row| {
                                row.child(hub_badge(
                                    "Private",
                                    theme.info,
                                    cx,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(if channel.paused_at_ms.is_some()
                                || channel.archived_at_ms.is_some()
                            {
                                theme.warning
                            } else {
                                theme.muted_foreground
                            })
                            .child(meta),
                    ),
            )
            .tooltip(channel.topic.clone())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.comm_hub_select_channel(id.clone(), cx)
            }))
            .into_any_element()
    }

    fn comm_hub_activity(&self, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(snapshot) = self.comm_hub.snapshot.as_ref().filter(|snapshot| snapshot.enabled)
        else {
            return div().into_any_element();
        };
        let mut panel = v_flex()
            .w(px(self.comm_hub.side_width))
            .flex_none()
            .h_full()
            .min_h_0()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme::semantic_color("card", theme.is_dark()))
            .child(
                h_flex()
                    .px_3()
                    .pt_3()
                    .pb_2()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().font_semibold().child("Agent activity"))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Live"),
                    ),
            );
        let mut body = v_flex().w_full().min_w_0().gap_2().px_3().pb_3();
        let known_usage: Vec<u64> = snapshot
            .agents
            .iter()
            .filter_map(|agent| agent.tokens_total)
            .collect();
        if !known_usage.is_empty() {
            body = body.child(hub_text(
                format!(
                    "Known lifetime tokens across {} linked chats: {}",
                    known_usage.len(),
                    hub_token_label(known_usage.iter().sum())
                ),
                cx,
            ));
        }
        for agent in &snapshot.agents {
            let role_id = agent.role_id.clone();
            let model = hub_model_label(agent.model.as_deref());
            let effort = agent
                .effort
                .as_deref()
                .filter(|value| !value.is_empty())
                .map(|value| format!(" · {value}"))
                .unwrap_or_default();
            let mut card = v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .p_2()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.background.opacity(0.45))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_none()
                                .size(px(7.))
                                .rounded_full()
                                .bg(hub_state_color(&agent.state, cx)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_sm()
                                .font_semibold()
                                .child(agent.name.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(hub_state_color(&agent.state, cx))
                                .child(hub_state_label(&agent.state)),
                        ),
                )
                .child(hub_text(format!("{model}{effort}"), cx));
            let assigned_role = agent.role.trim();
            if !assigned_role.is_empty() {
                card = card.child(hub_text(format!("Role: {assigned_role}"), cx));
            }
            let mut usage = Vec::new();
            if let Some(total) = agent.tokens_total {
                usage.push(format!("Tokens used: {}", hub_token_label(total)));
            }
            if let (Some(used), Some(limit)) = (agent.context_used, agent.context_limit)
                && limit > 0
            {
                usage.push(format!(
                    "context {} / {} ({}%)",
                    hub_token_label(used),
                    hub_token_label(limit),
                    used.saturating_mul(100) / limit,
                ));
            }
            if !usage.is_empty() {
                card = card.child(hub_text(usage.join(" · "), cx));
            }
            if agent.standby {
                card = card.child(
                    h_flex().w_full().flex_wrap().gap_1().child(hub_badge(
                        "Standby advisor",
                        theme.warning,
                        cx,
                    )),
                );
            }
            if let Some(task) = agent.current_task.as_deref().filter(|value| !value.trim().is_empty()) {
                card = card.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(format!("Task: {task}")),
                );
            }
            if agent.full_access {
                card = card.child(hub_badge("Full access on", theme.warning, cx));
            } else if agent.full_access_pending {
                card = card.child(hub_badge("Applying Full access", theme.primary, cx));
            }
            let access_label = if agent.full_access {
                "Turn off Full access"
            } else if agent.full_access_pending {
                "Applying Full access"
            } else {
                "Enable Full access"
            };
            card = card.child(
                Button::new(format!("comm-hub-access-{}", agent.role_id))
                    .small()
                    .ghost()
                    .label(access_label)
                    .disabled(self.comm_hub.busy || agent.full_access_pending)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.comm_hub_request_full_access(role_id.clone(), cx)
                    })),
            );
            body = body.child(card);
        }
        body = body.child(
            div()
                .pt_2()
                .text_xs()
                .font_semibold()
                .child("Recent wake deliveries"),
        );
        let deliveries = snapshot
            .recent_deliveries
            .iter()
            .filter(|delivery| {
                self.comm_hub.channel_id.as_deref() == Some(delivery.channel_id.as_str())
            })
            .take(10)
            .collect::<Vec<_>>();
        if deliveries.is_empty() {
            body = body.child(hub_text("No wakes recorded for this conversation yet.", cx));
        } else {
            for delivery in deliveries {
                let name = delivery
                    .target_name
                    .clone()
                    .unwrap_or_else(|| delivery.target_role.clone());
                let mut row = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .text_xs()
                                    .child(format!("#{} · {name}", delivery.message_seq)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(hub_delivery_color(&delivery.status, cx))
                                    .child(hub_delivery_label(&delivery.status)),
                            ),
                    );
                if let Some(reason) = delivery.reason.as_deref() {
                    row = row.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(reason.to_owned()),
                    );
                }
                body = body.child(row);
            }
        }
        let limit_rows = [
            (
                HubLimitKind::AgentMessages,
                snapshot.settings.hourly_agent_messages,
            ),
            (
                HubLimitKind::AgentWakes,
                snapshot.settings.hourly_agent_wakes,
            ),
            (
                HubLimitKind::ChannelWakes,
                snapshot.settings.hourly_channel_wakes,
            ),
            (
                HubLimitKind::Consecutive,
                snapshot.settings.max_consecutive_agent_messages,
            ),
            (
                HubLimitKind::Unproductive,
                snapshot.settings.max_unproductive_agent_messages,
            ),
        ];
        body = body.child(
            v_flex()
                .pt_2()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .child("Discussion budgets"),
                )
                .children(limit_rows.into_iter().map(|(kind, value)| {
                    let (min, max) = kind.bounds();
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("{}: {value}", kind.label())),
                        )
                        .child(
                            Button::new(format!(
                                "comm-hub-limit-down-{}",
                                kind.key()
                            ))
                            .xsmall()
                            .ghost()
                            .compact()
                            .label("−")
                            .disabled(self.comm_hub.busy || value <= min)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.comm_hub_adjust_limit(kind, -1, cx)
                            })),
                        )
                        .child(
                            Button::new(format!(
                                "comm-hub-limit-up-{}",
                                kind.key()
                            ))
                            .xsmall()
                            .ghost()
                            .compact()
                            .label("+")
                            .disabled(self.comm_hub.busy || value >= max)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.comm_hub_adjust_limit(kind, 1, cx)
                            })),
                        )
                })),
        );
        panel = panel.child(
            div()
                .id("comm-hub-activity-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(body),
        );
        panel.into_any_element()
    }

    fn comm_hub_message_card(
        &self,
        message: &HubMessage,
        page: &HubPage,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let owner = message.sender_kind == "human";
        let sender = if owner {
            "You".to_owned()
        } else {
            message.sender_name.clone()
        };
        let accent = if owner {
            theme.primary
        } else {
            theme.muted_foreground
        };
        let sender_role = if owner {
            None
        } else {
            message.sender_role_id.as_ref().map(|role_id| {
                self.comm_hub
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| {
                        snapshot.agents.iter().find(|agent| agent.role_id == *role_id)
                    })
                    .map(|agent| agent.role.clone())
                    .filter(|role| !role.trim().is_empty())
                    .unwrap_or_else(|| role_id.clone())
            })
        };
        let mut card = v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .p_3()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(if owner {
                theme.primary.opacity(0.42)
            } else {
                theme.border
            })
            .bg(if owner {
                theme.primary.opacity(0.06)
            } else {
                theme.background.opacity(0.45)
            });
        let mut header = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(
                div()
                    .font_semibold()
                    .text_sm()
                    .text_color(if owner { theme.primary } else { theme.foreground })
                    .child(sender),
            )
            .when_some(sender_role, |row, role| {
                row.child(hub_text(format!("Role: {role}"), cx))
            })
            .child(hub_text(
                if owner {
                    "Owner".to_owned()
                } else {
                    hub_model_label(message.sender_model.as_deref())
                },
                cx,
            ));
        if let Some(kind) = hub_kind_label(&message.kind) {
            header = header.child(hub_badge(
                kind,
                match message.kind.as_str() {
                    "escalation" => theme.warning,
                    "verification_result" => theme.success,
                    _ => theme.info,
                },
                cx,
            ));
        }
        if message.pinned {
            header = header.child(hub_badge("Pinned", theme.primary, cx));
        }
        header = header
            .child(div().flex_1())
            .child(
                div()
                    .text_xs()
                    .text_color(accent.opacity(0.85))
                    .child(hub_time(message.created_at_ms)),
            );
        card = card.child(header);
        if let Some(reply_id) = message.reply_to.as_deref() {
            let reply = hub_reply_context(page, reply_id);
            let text = match reply {
                Some((sender, excerpt)) => format!("Replying to {sender}: {excerpt}"),
                None => format!("Replying to message {}", &reply_id[..reply_id.len().min(18)]),
            };
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .border_l_2()
                    .border_color(theme.primary.opacity(0.55))
                    .pl_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(text),
            );
        }
        card = card.child(hub_body(&message.body, cx));
        if !message.mentions.is_empty() {
            let names = message
                .mentions
                .iter()
                .map(|role| {
                    self.comm_hub
                        .snapshot
                        .as_ref()
                        .and_then(|snapshot| {
                            snapshot.agents.iter().find(|agent| agent.role_id == *role)
                        })
                        .map(|agent| format!("@{}", agent.name))
                        .unwrap_or_else(|| format!("@{role}"))
                })
                .collect::<Vec<_>>()
                .join("  ");
            card = card.child(
                div()
                    .w_full()
                    .text_xs()
                    .text_color(theme.info)
                    .child(format!("Mentions: {names}")),
            );
        }
        if !message.references.is_empty() {
            let mut row = h_flex().w_full().flex_wrap().gap_1().child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("References"),
            );
            for reference in &message.references {
                let label = reference
                    .label
                    .clone()
                    .filter(|label| !label.trim().is_empty())
                    .unwrap_or_else(|| {
                        let short = reference.value.chars().take(48).collect::<String>();
                        format!("{} {}", reference.kind, short)
                    });
                row = row.child(
                    div()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.muted.opacity(0.35))
                        .px_2()
                        .py(px(1.))
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .child(label),
                );
            }
            card = card.child(row);
        }
        let reply_id = message.id.clone();
        let thread_id = message.id.clone();
        let thread_channel = message.channel_id.clone();
        let verify_id = message.id.clone();
        let can_verify = !owner
            && !matches!(
                message.kind.as_str(),
                "verification_request" | "verification_result"
            );
        let pin_seq = message.seq;
        let pinned = message.pinned;
        let actions = h_flex()
            .w_full()
            .items_center()
            .gap_1()
            .child(
                Button::new(format!("comm-hub-reply-{}", message.id))
                    .small()
                    .ghost()
                    .label("Reply")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.comm_hub.reply_to = Some(reply_id.clone());
                        this.comm_hub.confirm_full_access = None;
                        this.comm_hub_input.update(cx, |input, cx| input.focus(window, cx));
                        cx.notify();
                    })),
            )
            .child(
                Button::new(format!("comm-hub-pin-{}", message.seq))
                    .small()
                    .ghost()
                    .label(if pinned { "Unpin" } else { "Pin" })
                    .disabled(self.comm_hub.busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.comm_hub_toggle_pin(pin_seq, pinned, cx)
                    })),
            )
            .child(
                Button::new(format!("comm-hub-thread-{}", message.id))
                    .small()
                    .ghost()
                    .label("Thread")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.comm_hub_open_thread(
                            thread_channel.clone(),
                            thread_id.clone(),
                            cx,
                        )
                    })),
            )
            .when(can_verify, |actions| {
                actions.child(
                    Button::new(format!("comm-hub-verify-{}", message.id))
                        .small()
                        .ghost()
                        .label("Verify")
                        .tooltip("Ask a different agent to independently verify this claim")
                        .disabled(self.comm_hub.busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.comm_hub_action(
                                HubAction::RequestVerification {
                                    message_id: verify_id.clone(),
                                },
                                "Independent verification requested from another agent.".into(),
                                cx,
                            )
                        })),
                )
            });
        card.child(actions).into_any_element()
    }

    fn comm_hub_search_results(&self, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(results) = self.comm_hub.search.as_ref() else {
            return div().into_any_element();
        };
        let panel = v_flex()
            .w_full()
            .min_w_0()
            .flex_none()
            .gap_1()
            .p_2()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme::semantic_color("card", theme.is_dark()))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().font_semibold().child("Search results"))
                    .child(hub_text(format!("{} matches", results.hits.len()), cx)),
            );
        if results.hits.is_empty() {
            return panel
                .child(hub_text("No matching messages in this workspace.", cx))
                .into_any_element();
        }
        let mut hits = v_flex().w_full().min_w_0().gap_1();
        for hit in &results.hits {
            let channel_id = hit.channel_id.clone();
            let seq = hit.seq;
            let channel_name = hit.channel_name.clone();
            let sender = if hit.sender_kind == "human" {
                "You".to_owned()
            } else {
                hit.sender_name.clone()
            };
            let hover_bg = theme.muted.opacity(0.28);
            let aria_label = format!(
                "Open message {} in {} from {}",
                hit.seq, channel_name, sender
            );
            hits = hits.child(
                v_flex()
                    .id(format!("comm-hub-hit-{}", hit.id))
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .gap(px(2.))
                    .px_2()
                    .py_2()
                    .rounded(theme.radius)
                    .role(gpui::Role::Button)
                    .aria_label(aria_label)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover_bg))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .text_xs()
                                    .font_semibold()
                                    .child(format!(
                                        "#{} · {channel_name} · {sender}",
                                        hit.seq
                                    )),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(hub_time(hit.created_at_ms)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .whitespace_normal()
                            .child(hit.excerpt.clone()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.comm_hub_open_hit(channel_id.clone(), seq, cx)
                    })),
            );
        }
        panel
            .child(
                div()
                    .id("comm-hub-search-results")
                    .w_full()
                    .min_w_0()
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .child(hits),
            )
            .into_any_element()
    }

    fn comm_hub_feed(&self, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(channel) = self.comm_hub_selected_channel() else {
            return div().into_any_element();
        };
        let Some(page) = self.comm_hub.page.as_ref() else {
            return v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(if self.comm_hub.loading {
                    "Loading messages"
                } else {
                    "No messages loaded"
                })
                .into_any_element();
        };
        let mut feed = v_flex()
            .id("comm-hub-feed")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.comm_hub.scroll)
            .gap_2()
            .p_2();
        if let Some(thread) = page.thread.as_ref().filter(|thread| thread.closed) {
            feed = feed.child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .p_2()
                    .rounded(theme.radius_lg)
                    .border_1()
                    .border_color(theme.warning.opacity(0.45))
                    .bg(theme.warning.opacity(0.08))
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(theme.warning)
                            .child("This discussion thread is closed"),
                    )
                    .child(hub_text(
                        thread
                            .close_reason
                            .clone()
                            .unwrap_or_else(|| "Closed for further replies.".into()),
                        cx,
                    )),
            );
        }
        if page.has_more && self.comm_hub.anchor_seq.is_none() {
            feed = feed.child(hub_text(
                "Showing the latest messages. Search to find earlier history.",
                cx,
            ));
        }
        if page.messages.is_empty() {
            feed = feed.child(
                v_flex()
                    .w_full()
                    .py_8()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().font_semibold().child("No messages yet"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(if channel.kind == HubChannelKind::Team {
                                "No messages yet. Send a message to start this project's Team chat."
                            } else {
                                "This conversation is ready. Mention an agent or reply to start it."
                            }),
                    ),
            );
        } else {
            for message in &page.messages {
                feed = feed.child(self.comm_hub_message_card(message, page, cx));
            }
        }
        feed.into_any_element()
    }

    fn comm_hub_composer(&self, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(snapshot) = self.comm_hub.snapshot.as_ref().filter(|snapshot| snapshot.enabled)
        else {
            return div().into_any_element();
        };
        let Some(channel) = self.comm_hub_selected_channel() else {
            return div().into_any_element();
        };
        if snapshot.suspended {
            return v_flex()
                .w_full()
                .p_3()
                .border_t_1()
                .border_color(theme.border)
                .text_sm()
                .text_color(theme.warning)
                .child("Agent communication is suspended. Resume it above to post or wake agents.")
                .into_any_element();
        }
        if channel.archived_at_ms.is_some() {
            return v_flex()
                .w_full()
                .p_3()
                .border_t_1()
                .border_color(theme.border)
                .text_sm()
                .text_color(theme.muted_foreground)
                .child("This channel is archived and cannot receive new messages.")
                .into_any_element();
        }
        if channel.paused_at_ms.is_some() {
            return v_flex()
                .w_full()
                .p_3()
                .border_t_1()
                .border_color(theme.border)
                .text_sm()
                .text_color(theme.warning)
                .child("This channel is paused. Resume it above before posting.")
                .into_any_element();
        }
        if self.comm_hub.thread_root.is_some()
            && self
                .comm_hub
                .page
                .as_ref()
                .and_then(|page| page.thread.as_ref())
                .is_some_and(|thread| thread.closed)
        {
            let reason = self
                .comm_hub
                .page
                .as_ref()
                .and_then(|page| page.thread.as_ref())
                .and_then(|thread| thread.close_reason.clone())
                .unwrap_or_else(|| "This thread is closed to new replies.".into());
            return v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .p_3()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    div()
                        .w_full()
                        .text_xs()
                        .text_color(theme.warning)
                        .child(format!("{reason}. Only the owner can reopen it.")),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new("comm-hub-thread-reopen")
                                .small()
                                .ghost()
                                .label("Reopen thread")
                                .disabled(self.comm_hub.busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.comm_hub_toggle_thread_closed(cx)
                                })),
                        )
                        .child(
                            Button::new("comm-hub-thread-back")
                                .small()
                                .ghost()
                                .label("Back to channel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.comm_hub_close_thread(cx)
                                })),
                        ),
                )
                .into_any_element();
        }
        let is_team = channel.kind == HubChannelKind::Team;
        let mut composer = v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .p_3()
            .border_t_1()
            .border_color(theme.border);
        if self.comm_hub.thread_root.is_some() {
            composer = composer.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Viewing one discussion thread. New messages reply here."),
                    )
                    .child(
                        Button::new("comm-hub-thread-terminate")
                            .small()
                            .ghost()
                            .label("Close thread")
                            .disabled(self.comm_hub.busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.comm_hub_toggle_thread_closed(cx)
                            })),
                    )
                    .child(
                        Button::new("comm-hub-thread-close")
                            .small()
                            .ghost()
                            .label("Back to channel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.comm_hub_close_thread(cx)
                            })),
                    ),
            );
        }
        if let Some(reply_id) = self.comm_hub.reply_to.as_deref() {
            let text = self
                .comm_hub
                .page
                .as_ref()
                .and_then(|page| hub_reply_context(page, reply_id))
                .map(|(sender, excerpt)| format!("Replying to {sender}: {excerpt}"))
                .unwrap_or_else(|| "Replying to an earlier message".into());
            composer = composer.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(text),
                    )
                    .child(
                        Button::new("comm-hub-reply-clear")
                            .small()
                            .ghost()
                            .label("Cancel reply")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.comm_hub.reply_to = None;
                                cx.notify();
                            })),
                    ),
            );
        }
        composer = composer
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .capture_action(cx.listener(|this, _: &InputPaste, window, cx| {
                        this.comm_hub_capture_paste(window, cx)
                    }))
                    .child(Textarea::new(&self.comm_hub_input)),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("comm-hub-attach-files")
                            .small()
                            .ghost()
                            .label("Attach files")
                            .tooltip("Choose one or more files from a folder")
                            .disabled(
                                self.comm_hub.sending
                                    || self.comm_hub.attachments.len() >= HUB_MAX_REFERENCES,
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.comm_hub_choose_attachments(window, cx)
                            })),
                    )
                    .child(hub_text(
                        "or paste copied files or screenshots with Ctrl+V",
                        cx,
                    )),
            );
        if !self.comm_hub.attachments.is_empty() {
            let mut chips = h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .flex_wrap()
                .gap_1()
                .child(hub_text(
                    format!(
                        "{}/{} files attached",
                        self.comm_hub.attachments.len(),
                        HUB_MAX_REFERENCES
                    ),
                    cx,
                ));
            for (index, attachment) in self.comm_hub.attachments.iter().enumerate() {
                let label = attachment
                    .label
                    .clone()
                    .unwrap_or_else(|| attachment.value.clone());
                chips = chips.child(
                    h_flex()
                        .min_w_0()
                        .max_w(px(320.))
                        .items_center()
                        .gap_1()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.muted.opacity(0.35))
                        .pl_2()
                        .pr_1()
                        .py_1()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .child(label),
                        )
                        .child(
                            Button::new(format!("comm-hub-remove-attachment-{index}"))
                                .xsmall()
                                .ghost()
                                .compact()
                                .icon(IconName::Close)
                                .tooltip("Remove attachment")
                                .disabled(self.comm_hub.sending)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if index < this.comm_hub.attachments.len() {
                                        this.comm_hub.attachments.remove(index);
                                        this.comm_hub.error = None;
                                        cx.notify();
                                    }
                                })),
                        ),
                );
            }
            composer = composer.child(chips);
        }
        composer = composer.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Mention"),
                    )
                    .children(snapshot.agents.iter().map(|agent| {
                        let role_id = agent.role_id.clone();
                        let selected = self.comm_hub.mentions.contains(&agent.role_id);
                        Button::new(format!("comm-hub-mention-{}", agent.role_id))
                            .small()
                            .ghost()
                            .selected(selected)
                            .label(agent.name.clone())
                            .disabled(self.comm_hub.sending)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.comm_hub_toggle_mention(role_id.clone(), cx)
                            }))
                    })),
            );
        let draft_empty = self
            .comm_hub_input
            .read(cx)
            .value()
            .trim()
            .is_empty();
        composer = composer
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Button::new("comm-hub-send")
                            .small()
                            .label(if self.comm_hub.sending {
                                "Sending"
                            } else if is_team {
                                "Send to team"
                            } else {
                                "Send"
                            })
                            .disabled(
                                self.comm_hub.sending
                                    || self.comm_hub.busy
                                    || (draft_empty && self.comm_hub.attachments.is_empty()),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.comm_hub_send(cx))),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(if is_team {
                                "Team chat reaches every available agent. Standby advisors wake only when mentioned or replied to. One message can start multiple billable turns."
                            } else {
                                "Agents wake on mention, reply, direct channel or their notification setting. Messages are durable and attributed to you."
                            }),
                    ),
            );
        composer.into_any_element()
    }

    pub(super) fn comm_hub_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.comm_hub.clear_draft {
            self.comm_hub.clear_draft = false;
            self.comm_hub_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        let theme = cx.theme().clone();
        let team_only = self.comm_hub.team_only;
        let scope_label = self.comm_hub_scope_label();
        let enabled = self
            .comm_hub
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.enabled);
        let suspended = self
            .comm_hub
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.suspended);
        let mut page = v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("comm-hub-home")
                            .small()
                            .ghost()
                            .icon(IconName::ChevronLeft)
                            .label("Home")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_comm_hub();
                                cx.notify()
                            })),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_lg()
                                    .font_semibold()
                                    .child(if team_only {
                                        "Team chat"
                                    } else {
                                        "Agent Collaboration Hub"
                                    }),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .max_w(px(520.))
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(if team_only {
                                        format!(
                                            "{scope_label} · Group chat for this project only"
                                        )
                                    } else {
                                        scope_label.clone()
                                    }),
                            ),
                    )
                    .child(div().flex_1())
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .size(px(7.))
                                    .rounded_full()
                                    .bg(if enabled {
                                        if suspended {
                                            theme.warning
                                        } else {
                                            theme.success
                                        }
                                    } else {
                                        theme.muted_foreground
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if enabled {
                                        if suspended {
                                            theme.warning
                                        } else {
                                            theme.success
                                        }
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(if enabled {
                                        if suspended {
                                            "Suspended"
                                        } else {
                                            "Live"
                                        }
                                    } else {
                                        "Not enabled"
                                    }),
                            ),
                    )
                    .when(enabled, |row| {
                        row.child(
                            Button::new("comm-hub-suspend")
                                .small()
                                .ghost()
                                .label(if suspended {
                                    "Resume communication"
                                } else {
                                    "Suspend communication"
                                })
                                .disabled(self.comm_hub.busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.comm_hub_toggle_suspend(cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("comm-hub-refresh")
                            .small()
                            .ghost()
                            .label("Refresh")
                            .disabled(self.comm_hub.pending.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.comm_hub_refresh(cx))),
                    )
                    .when(!team_only, |row| {
                        row.child(
                            Button::new("comm-hub-panels-narrow")
                                .small()
                                .ghost()
                                .label("Narrow panels")
                                .tooltip("Make the conversation and activity panels narrower")
                                .disabled(self.comm_hub.side_width <= 220.0)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.comm_hub.side_width =
                                        (this.comm_hub.side_width - 24.0).max(208.0);
                                    cx.notify()
                                })),
                        )
                        .child(
                            Button::new("comm-hub-panels-wide")
                                .small()
                                .ghost()
                                .label("Wide panels")
                                .tooltip("Make the conversation and activity panels wider")
                                .disabled(self.comm_hub.side_width >= 360.0)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.comm_hub.side_width =
                                        (this.comm_hub.side_width + 24.0).min(376.0);
                                    cx.notify()
                                })),
                        )
                    }),
            );
        if let Some(error) = &self.comm_hub.error {
            page = page.child(
                div()
                    .w_full()
                    .p_2()
                    .rounded(theme.radius_lg)
                    .text_sm()
                    .text_color(theme.warning)
                    .bg(theme.warning.opacity(0.10))
                    .child(error.clone()),
            );
        }
        if let Some(notice) = &self.comm_hub.notice {
            page = page.child(
                div()
                    .w_full()
                    .p_2()
                    .rounded(theme.radius_lg)
                    .text_sm()
                    .text_color(theme.success)
                    .bg(theme.success.opacity(0.08))
                    .child(notice.clone()),
            );
        }
        if let Some(role_id) = self.comm_hub.confirm_full_access.clone() {
            let name = self
                .comm_hub
                .snapshot
                .as_ref()
                .and_then(|snapshot| {
                    snapshot.agents.iter().find(|agent| agent.role_id == role_id)
                })
                .map(|agent| agent.name.clone())
                .unwrap_or_else(|| role_id.clone());
            page = page.child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .p_3()
                    .rounded(theme.radius_lg)
                    .border_1()
                    .border_color(theme.warning)
                    .bg(theme.warning.opacity(0.08))
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(theme.warning)
                            .child(format!("Enable Full access for {name}?")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .child("Full access lets this agent run commands and change files without asking for approval. It switches the agent's native runtime mode for its linked chat. Only enable it if you trust this agent with this workspace."),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                Button::new("comm-hub-access-cancel")
                                    .small()
                                    .ghost()
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.comm_hub.confirm_full_access = None;
                                        cx.notify()
                                    })),
                            )
                            .child(
                                Button::new("comm-hub-access-confirm")
                                    .small()
                                    .danger()
                                    .label("Enable Full access")
                                    .disabled(self.comm_hub.busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.comm_hub_set_full_access(role_id.clone(), true, cx)
                                    })),
                            ),
                    ),
            );
        }
        let snapshot = self.comm_hub.snapshot.as_ref();
        let is_loading = self.comm_hub.loading && snapshot.is_none();
        if is_loading {
            page = page.child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(div().text_sm().font_semibold().child("Loading the hub"))
                    .child(hub_text("Reading the current workspace roster.", cx)),
            );
            return page.into_any_element();
        }
        let Some(_snapshot) = snapshot.filter(|snapshot| snapshot.enabled) else {
            let scope = self.comm_hub.scope.as_ref();
            let mut setup = v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_center()
                .justify_center();
            let mut card = v_flex()
                .w_full()
                .max_w(px(680.))
                .gap_3()
                .p_5()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme::semantic_color("card", theme.is_dark()))
                .child(
                    div()
                        .text_xl()
                        .font_semibold()
                        .child(if team_only {
                            "Start this project's Team chat"
                        } else {
                            "A shared room for your agents"
                        }),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(if team_only {
                            "Enable the shared group chat for this project. It has its own conversation and roster, separate from every other project. Agents keep their own workspace permissions."
                        } else {
                            "Enable the Agent Communication Hub to give configured agents durable channels, direct conversations and a Team chat where you can address the whole group. Agents keep their own workspace permissions."
                        }),
                )
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .p_3()
                        .rounded(theme.radius)
                        .bg(theme.background.opacity(0.45))
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.muted_foreground)
                                .child(if team_only {
                                    "THIS PROJECT'S CHAT"
                                } else {
                                    "PROJECT AND WORKSPACE"
                                }),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .child(scope_label.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(if let Some(scope) = scope {
                                    format!(
                                        "{} · {} linked agents",
                                        if scope.workspace_root.trim().is_empty() {
                                            scope.workspace_id.clone()
                                        } else {
                                            scope.workspace_root.clone()
                                        },
                                        scope.linked_agents
                                    )
                                } else {
                                    "No workspace is available for this project yet.".into()
                                }),
                        ),
                )
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .child("What enabling sets up"),
                        )
                        .child(hub_text(
                            if team_only {
                                "Only this project's linked agents join its Team chat. The full Agent Hub also adds working channels, search and live activity. Wakes are batched briefly; duplicate messages, wake budgets, consecutive-message pause and low-novelty thread closure remain bounded."
                            } else {
                                "The configured primary agents become the hub roster. Team chat plus working channels are created, with relevance-based defaults that limit waking. Wakes are batched briefly; duplicate messages, wake budgets, consecutive-message pause and low-novelty thread closure are bounded."
                            },
                            cx,
                        ))
                        .child(hub_text(
                            "GPT-6.3 Astra is treated as a standby advisor. Ordinary traffic does not wake it; an explicit owner mention, assistance request, escalation or independent verification request can.",
                            cx,
                        )),
                );
            if scope.is_some() {
                let linked_agents = scope.map(|scope| scope.linked_agents).unwrap_or(0);
                card = card.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            Button::new("comm-hub-enable")
                                .label(if team_only {
                                    "Enable Team chat"
                                } else {
                                    "Enable Agent Communication Hub"
                                })
                                .disabled(self.comm_hub.busy || linked_agents == 0)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.comm_hub_enable(cx)
                                })),
                        )
                        .child(
                            Button::new("comm-hub-setup-hierarchy")
                                .small()
                                .ghost()
                                .label("Open Agent Hierarchy")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_hierarchy(window, cx)
                                })),
                        ),
                );
                if linked_agents == 0 {
                    card = card.child(
                        div()
                            .text_sm()
                            .text_color(theme.warning)
                            .child("Link at least one enabled agent in this project to a local chat in Agent Hierarchy, then try again."),
                    );
                }
            } else {
                card = card
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.warning)
                            .child("Link at least one enabled agent to a local chat in Agent Hierarchy, then open this page again."),
                    )
                    .child(
                        Button::new("comm-hub-setup-hierarchy")
                            .small()
                            .label("Open Agent Hierarchy")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_hierarchy(window, cx)
                            })),
                    );
            }
            setup = setup.child(card);
            page = page.child(setup);
            return page.into_any_element();
        };
        let selected = self.comm_hub_selected_channel().cloned();
        let mut center = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme::semantic_color("card", theme.is_dark()));
        center = center.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap_1()
                        .p_3()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .text_lg()
                                        .font_semibold()
                                        .child(
                                            selected
                                                .as_ref()
                                                .map(|channel| channel.name.clone())
                                                .unwrap_or_else(|| "Conversation".into()),
                                        ),
                                )
                                .when(
                                    selected
                                        .as_ref()
                                        .is_some_and(|channel| channel.paused_at_ms.is_some()),
                                    |row| row.child(hub_badge("Paused", theme.warning, cx)),
                                )
                                .when(
                                    selected.as_ref().is_some_and(|channel| {
                                        channel.kind == HubChannelKind::Private
                                    }),
                                    |row| row.child(hub_badge("Private", theme.info, cx)),
                                )
                                .when(
                                    selected
                                        .as_ref()
                                        .is_some_and(|channel| channel.task_ref.is_some()),
                                    |row| row.child(hub_badge("Task", theme.info, cx)),
                                )
                                .when(
                                    selected.as_ref().is_some_and(|channel| {
                                        channel.kind == HubChannelKind::Team
                                    }),
                                    |row| row.child(hub_badge("Group chat", theme.info, cx)),
                                )
                                .when(self.comm_hub.anchor_seq.is_some(), |row| {
                                    row.child(
                                        Button::new("comm-hub-show-latest")
                                            .small()
                                            .ghost()
                                            .label("Show latest")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.comm_hub_show_latest(cx)
                                            })),
                                    )
                                })
                                .when(
                                    selected
                                        .as_ref()
                                        .is_some_and(|channel| {
                                            channel.kind == HubChannelKind::Team
                                        }),
                                    |row| {
                                        row.child(
                                            Button::new("comm-hub-status-request")
                                                .small()
                                                .ghost()
                                                .label("Ask for concise status")
                                                .tooltip("Draft a short status request in the Team chat composer")
                                                .disabled(self.comm_hub.busy)
                                                .on_click(cx.listener(
                                                    |this, _, window, cx| {
                                                        this.comm_hub_draft_status_request(
                                                            window, cx,
                                                        )
                                                    },
                                                )),
                                        )
                                    },
                                )
                                .when(
                                    selected
                                        .as_ref()
                                        .is_some_and(|channel| {
                                            channel.archived_at_ms.is_none()
                                        }),
                                    |row| {
                                        row.child(
                                            Button::new("comm-hub-pause")
                                                .small()
                                                .ghost()
                                                .label(
                                                    if selected
                                                        .as_ref()
                                                        .is_some_and(|channel| {
                                                            channel.paused_at_ms.is_some()
                                                        })
                                                    {
                                                        "Resume channel"
                                                    } else {
                                                        "Pause channel"
                                                    },
                                                )
                                                .disabled(self.comm_hub.busy)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.comm_hub_toggle_pause(cx)
                                                })),
                                        )
                                    },
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(
                                    selected
                                        .as_ref()
                                        .map(|channel| {
                                            let mut parts = vec![if channel.kind
                                                == HubChannelKind::Team
                                            {
                                                "Shared group conversation for this project only."
                                                    .to_owned()
                                            } else {
                                                channel.topic.clone()
                                            }];
                                            if let Some(task) = channel.task_ref.as_deref() {
                                                parts.push(format!("Task: {task}"));
                                            }
                                            parts.push(format!(
                                                "{} members",
                                                channel.members.len()
                                            ));
                                            parts
                                                .into_iter()
                                                .filter(|part| !part.trim().is_empty())
                                                .collect::<Vec<_>>()
                                                .join(" · ")
                                        })
                                        .unwrap_or_default(),
                                ),
                        ),
        );
        center = center.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .pt_2()
                        .child(Input::new(&self.comm_hub_search).small().flex_1())
                        .child(
                            Button::new("comm-hub-search-run")
                                .small()
                                .label(if self.comm_hub.searching {
                                    "Searching"
                                } else {
                                    "Search"
                                })
                                .disabled(self.comm_hub.searching)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.comm_hub_search(cx)
                                })),
                        )
                        .child(
                            Button::new("comm-hub-search-clear")
                                .small()
                                .ghost()
                                .label("Clear search")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.comm_hub_clear_search(window, cx)
                                })),
                        )
                        .child(
                            Button::new("comm-hub-search-scope")
                                .small()
                                .ghost()
                                .selected(self.comm_hub.search_current_channel)
                                .label(if self.comm_hub.search_current_channel {
                                    "This chat"
                                } else {
                                    "All chats"
                                })
                                .tooltip("Search all conversations or only the selected channel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.comm_hub.search_current_channel =
                                        !this.comm_hub.search_current_channel;
                                    this.comm_hub.search = None;
                                    cx.notify();
                                })),
                        ),
        );
        if self.comm_hub.search.is_some() {
            center = center.child(
                div()
                    .px_2()
                    .pt_2()
                    .child(self.comm_hub_search_results(cx)),
            );
        }
        center = center
            .child(self.comm_hub_feed(cx))
            .child(self.comm_hub_composer(cx));
        let mut columns = h_flex()
            .w_full()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .items_start()
            .gap_2();
        if !team_only {
            columns = columns.child(self.comm_hub_sidebar(cx));
        }
        columns = columns.child(center.into_any_element());
        if !team_only {
            columns = columns.child(self.comm_hub_activity(cx));
        }
        page = page.child(columns);
        page.into_any_element()
    }
}
