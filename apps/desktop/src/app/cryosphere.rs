//! Read-only dashboard built from local projections. Selecting a row opens its source.
use super::*;
use vibex_desktop_model::AgentPlanProjection;
use vibex_desktop_runtime::thread_view::Delivery;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Section {
    #[default]
    Recent,
    Working,
    Plan,
    Waiting,
    Problems,
    Journal,
    Computer,
    Layout,
}
#[derive(Default)]
pub(super) struct HomeState {
    section: Section,
    page: usize,
    sample: Option<Sample>,
    monitor: Option<Task<()>>,
    inbox: Option<vibex_desktop_runtime::CryosphereInbox>,
    inbox_monitor: Option<Task<()>>,
}
#[derive(Clone, Copy)]
struct Sample {
    cpu: f32,
    memory: f32,
    disk: Option<(u64, u64)>,
}
struct Row<'a> {
    session: &'a AgentSession,
    state: AgentSessionState,
    unread: bool,
    plan: Option<AgentPlanProjection>,
    goal: Option<String>,
}
impl Row<'_> {
    fn working(&self) -> bool {
        matches!(
            self.state,
            AgentSessionState::Running | AgentSessionState::Initializing
        )
    }
    fn problem(&self) -> bool {
        self.state == AgentSessionState::Error
            || self
                .plan
                .as_ref()
                .is_some_and(|p| p.steps.iter().any(|s| s.status == PlanStepStatus::Failed))
    }
    fn priority(&self) -> u8 {
        if self.state == AgentSessionState::NeedsInput {
            4
        } else if self.problem() {
            3
        } else if self.working() {
            2
        } else if self.unread {
            1
        } else {
            0
        }
    }
    fn matches(&self, section: Section) -> bool {
        match section {
            Section::Working => self.working(),
            Section::Plan => self.plan.is_some(),
            Section::Waiting => self.state == AgentSessionState::NeedsInput,
            Section::Problems => self.problem(),
            _ => true,
        }
    }
}
fn plate(cx: &App) -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .p_3()
        .gap_1()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(theme::semantic_color("card", true))
}
fn meter(value: f32, cx: &App) -> Div {
    div()
        .h(px(4.))
        .rounded_full()
        .w_full()
        .bg(cx.theme().border)
        .child(
            div()
                .rounded_full()
                .h_full()
                .w(gpui::relative(value.clamp(0., 1.)))
                .bg(cx.theme().primary),
        )
}
fn time(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%b %d · %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}
impl VibexWorkbench {
    fn home_section(&mut self, next: Section, cx: &mut Context<Self>) {
        self.home.section = if self.home.section == next {
            Section::Recent
        } else {
            next
        };
        self.home.page = 0;
        self.home.monitor = None;
        if self.home.section == Section::Computer {
            self.home.sample = None;
            self.home.monitor = Some(cx.spawn(
                async move |weak: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                    let mut system = sysinfo::System::new();
                    let mut first = true;
                    loop {
                        let Ok((visible, active)) = weak.update(cx, |this, cx| {
                            (
                                this.new_session_open
                                    && !this.new_session_expanded
                                    && !this.threads.open
                                    && !this.models.open
                                    && !this.group.open
                                    && !this.comm_hub.open
                                    && theme::cryosphere(cx.theme().is_dark()),
                                !crate::motion::window_is_inactive(),
                            )
                        }) else {
                            break;
                        };
                        if !visible || !active {
                            first = true;
                            cx.background_executor()
                                .timer(std::time::Duration::from_secs(3))
                                .await;
                            continue;
                        }
                        {
                            let result = cx
                                .background_executor()
                                .spawn(async move {
                                    system.refresh_cpu_usage();
                                    system.refresh_memory();
                                    let path = std::env::current_exe().ok();
                                    let disks = sysinfo::Disks::new_with_refreshed_list();
                                    let disk = disks
                                        .iter()
                                        .filter(|d| {
                                            path.as_ref()
                                                .is_some_and(|p| p.starts_with(d.mount_point()))
                                        })
                                        .max_by_key(|d| d.mount_point().as_os_str().len())
                                        .map(|d| (d.available_space(), d.total_space()));
                                    let sample = Sample {
                                        cpu: system.global_cpu_usage() / 100.,
                                        memory: system.used_memory() as f32
                                            / system.total_memory().max(1) as f32,
                                        disk,
                                    };
                                    (system, sample)
                                })
                                .await;
                            system = result.0;
                            if !first
                                && weak
                                    .update(cx, |this, cx| {
                                        this.home.sample = Some(result.1);
                                        cx.notify()
                                    })
                                    .is_err()
                            {
                                break;
                            }
                        }
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(if first {
                                800
                            } else {
                                5000
                            }))
                            .await;

                        first = false;
                    }
                },
            ));
        }
        cx.notify();
    }
    fn home_button(
        &self,
        id: &'static str,
        title: &'static str,
        section: Section,
        cx: &Context<Self>,
    ) -> AnyElement {
        Button::new(id)
            .small()
            .ghost()
            .label(title)
            .selected(self.home.section == section)
            .on_click(cx.listener(move |this, _, _, cx| this.home_section(section, cx)))
            .into_any_element()
    }
    fn home_tools(&self, cx: &Context<Self>) -> AnyElement {
        let prefs = &self.ui_state.appearance.cryosphere_home;
        let mut controls = h_flex().w_full().items_center().flex_wrap().gap_2();
        for (i, (name, active)) in [
            ("Compact layout", prefs.compact),
            ("Show totals", !prefs.hide_counts),
            ("Show messages", !prefs.hide_messages),
            ("Messages first", prefs.messages_first),
            ("Wider activity panel", prefs.wide_activity),
            ("Write a task first", prefs.composer_first),
            (
                "Mountain view",
                !self.ui_state.appearance.hide_cryosphere_landscape,
            ),
            ("Restore layout", false),
        ]
        .into_iter()
        .enumerate()
        {
            controls = controls.child(
                Button::new(format!("cryo-option-{i}"))
                    .small()
                    .label(name)
                    .selected(active)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let appearance = &mut this.ui_state.appearance;
                        let prefs = &mut appearance.cryosphere_home;
                        match i {
                            0 => prefs.compact = !prefs.compact,
                            1 => prefs.hide_counts = !prefs.hide_counts,
                            2 => prefs.hide_messages = !prefs.hide_messages,
                            3 => prefs.messages_first = !prefs.messages_first,
                            4 => prefs.wide_activity = !prefs.wide_activity,
                            5 => prefs.composer_first = !prefs.composer_first,
                            6 => {
                                appearance.hide_cryosphere_landscape =
                                    !appearance.hide_cryosphere_landscape
                            }
                            _ => {
                                *prefs = Default::default();
                                appearance.hide_cryosphere_landscape = false;
                            }
                        }
                        if i >= 6 {
                            this.apply_background_image_change(window, cx);
                        }
                        this.queue_ui_state();
                        cx.notify()
                    })),
            );
        }
        plate(cx)
            .child(div().text_sm().font_semibold().child("Make Home yours"))
            .child(controls)
            .into_any_element()
    }
    /// The owner inbox shown on Home: pending approvals and agent questions
    /// first, then the latest completed message from each chat. Every row opens
    /// its source chat, so nothing needs hunting through several pages.
    fn home_inbox(
        &self,
        inbox: &vibex_desktop_runtime::CryosphereInbox,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let mut panel = plate(cx).gap_2().child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(div().text_sm().font_semibold().child("Agent inbox"))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("Pending requests and the latest message from every chat."),
                ),
        );
        if inbox.requests.is_empty() {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No pending permission requests or agent questions."),
            );
        } else {
            panel = panel.child(
                div()
                    .pt_1()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.warning)
                    .child(format!(
                        "Needs your attention · {} pending",
                        inbox.requests.len()
                    )),
            );
            for (index, item) in inbox.requests.iter().take(8).enumerate() {
                panel = panel.child(self.home_inbox_row(index, item, true, cx));
            }
        }
        if !inbox.messages.is_empty() {
            panel = panel.child(
                div()
                    .pt_2()
                    .text_xs()
                    .font_semibold()
                    .child("Latest agent messages"),
            );
            for (index, item) in inbox.messages.iter().take(6).enumerate() {
                panel = panel.child(self.home_inbox_row(index, item, false, cx));
            }
        }
        panel.into_any_element()
    }

    fn home_inbox_row(
        &self,
        index: usize,
        item: &vibex_desktop_runtime::CryosphereInboxItem,
        is_request: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let agent = vibex_core::AgentId::parse(item.agent_id.clone())
            .ok()
            .map(|id| runtime_agent_label(&self.agent_snapshots, &id).to_string())
            .unwrap_or_else(|| item.agent_id.clone());
        let open_id = item.session_id.clone();
        let key = if is_request { "request" } else { "message" };
        let body = if is_request {
            format!("{} — {}", item.title, item.detail)
        } else {
            item.detail.clone()
        };
        Button::new(format!("cryosphere-inbox-{key}-{index}"))
            .ghost()
            .w_full()
            .px_2()
            .py_1()
            .tooltip("Open this chat")
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .when(is_request, |row| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .rounded_full()
                                        .px_2()
                                        .text_xs()
                                        .text_color(theme.warning)
                                        .bg(theme.warning.opacity(0.12))
                                        .child(if item.kind == "permission" {
                                            "Approval"
                                        } else {
                                            "Question"
                                        }),
                                )
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .text_xs()
                                    .font_semibold()
                                    .child(if is_request {
                                        item.session_title.clone()
                                    } else {
                                        format!("{} · {}", item.title, agent)
                                    }),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(time(item.at_ms)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(body),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Ok(id) = vibex_core::VibexSessionId::parse(open_id.clone()) {
                    this.select_session(id, cx);
                }
            }))
            .into_any_element()
    }

    fn home_computer(&self, cx: &App) -> AnyElement {
        let mut panel = plate(cx)
            .gap_2()
            .child(div().text_sm().font_semibold().child("This computer"));
        if let Some(s) = self.home.sample {
            let mut values = vec![
                ("Processor", s.cpu, format!("{:.0}% in use", 100. * s.cpu)),
                (
                    "Memory",
                    s.memory,
                    format!("{:.0}% in use", 100. * s.memory),
                ),
            ];
            if let Some((free, total)) = s.disk.filter(|(_, total)| *total > 0) {
                values.push((
                    "App drive",
                    1. - free as f32 / total as f32,
                    format!("{:.1} GB free", free as f64 / 1e9),
                ));
            }
            for (name, value, detail) in values {
                panel = panel
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .text_sm()
                            .child(name)
                            .child(
                                div()
                                    .text_color(if value >= 0.9 {
                                        cx.theme().warning
                                    } else {
                                        cx.theme().muted_foreground
                                    })
                                    .child(if value >= 0.9 {
                                        format!("High use · {detail}")
                                    } else {
                                        detail
                                    }),
                            ),
                    )
                    .child(meter(value, cx));
            }
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Updates every 5 seconds while visible. Graphics use is unavailable."),
            );
        } else {
            panel = panel.child(div().text_sm().child("Measuring processor and memory use…"));
        }
        panel.into_any_element()
    }
    fn home_rows(&self) -> Vec<Row<'_>> {
        let mut rows = Vec::new();
        if !self.sessions_loaded || self.runtime_switch_pending.is_some() {
            return rows;
        }
        let mut seen = std::collections::HashSet::new();
        let project = self.new_session_workspace.project_id.as_ref();
        for s in self.sessions.iter().chain(self.delegated_sessions.values()) {
            let id = s.id.as_str();
            if project.is_some_and(|p| *p != s.project_id)
                || s.archived_at_ms.is_some()
                || s.deleted_at_ms.is_some()
                || s.state == AgentSessionState::Archived
                || self.session_hidden_from_sidebar(id)
                || self.is_side_chat_session_id(id)
                || !seen.insert(id)
            {
                continue;
            }
            let state = self.sidebar_session_row_state(s);
            let unread = !session_display_state_suppresses_unread(state)
                && self.unread_agent_completion_session_ids.contains(id);
            let items = self
                .cryosphere_view(id)
                .map(|v| v.timeline.items.as_slice())
                .unwrap_or_default();
            let tail = &items[items.len().saturating_sub(64)..];
            let plan = current_agent_plan(tail).filter(|p| !p.steps.is_empty());
            let goal = current_active_goal(tail)
                .filter(|g| g.goal.phase.is_open() && !g.goal.objective.trim().is_empty())
                .map(|g| g.goal.objective.clone());
            rows.push(Row {
                session: s,
                state,
                unread,
                plan,
                goal,
            });
        }
        rows
    }

    pub(super) fn cryosphere_activity(
        &mut self,
        width: f32,
        selector: Option<AnyElement>,
        cx: &Context<Self>,
    ) -> AnyElement {
        // One small background reader keeps the owner inbox current on Home:
        // pending permission cards and agent questions from every chat plus the
        // latest completed report of each chat. It stops when the entity goes
        // away and re-reads every four seconds; the query is read-only and
        // bounded, so it cannot grow with the history.
        if self.home.inbox_monitor.is_none()
            && let Some(runtime) = self.local_authority()
        {
            self.home.inbox_monitor = Some(cx.spawn(
                async move |weak: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                    loop {
                        let inbox = runtime.vibex_use().cryosphere_inbox();
                        if weak
                            .update(cx, |this, cx| {
                                this.home.inbox = inbox.ok();
                                cx.notify()
                            })
                            .is_err()
                        {
                            break;
                        }
                        cx.background_executor()
                            .timer(std::time::Duration::from_secs(4))
                            .await;
                    }
                },
            ));
        }
        let theme = cx.theme();
        let prefs = &self.ui_state.appearance.cryosphere_home;
        let compact = prefs.compact;
        let view = self.home.section;
        let mut rows = self.home_rows();
        let loaded = self.sessions_loaded && self.runtime_switch_pending.is_none();
        let online = matches!(self.runtime_status, RuntimeStatus::Ready);
        let project = self.new_session_workspace.project_id.as_ref();
        let selected = self
            .workspaces
            .iter()
            .filter(|(p, _)| Some(&p.id) == project)
            .max_by_key(|(_, w)| {
                Some(&w.id) == self.new_session_workspace.origin_workspace_id.as_ref()
                    || self
                        .new_session_workspace
                        .fixed_workspace
                        .as_ref()
                        .is_some_and(|fixed| fixed.id == w.id)
            });
        let name = selected
            .map(|(p, _)| self.sidebar_project_display_name(p))
            .unwrap_or_else(|| {
                if project.is_some() {
                    "Selected project".to_string()
                } else {
                    "All projects".to_string()
                }
            });
        let context = selected.and_then(|(_, w)| self.workspace_contexts.get(w.id.as_str()));
        let repo = context.filter(|w| w.git_available).map(|w| {
            format!(
                "{}  ·  {}",
                w.branch.as_deref().unwrap_or("Repository"),
                if w.git_dirty {
                    "Changes to review"
                } else {
                    "No local changes"
                }
            )
        });
        let workspace = selected.map(|(_, w)| w.id.clone());
        let working = rows.iter().filter(|r| r.working()).count();
        let model_requests = rows
            .iter()
            .filter(|r| self.models.book.pending(&r.session.id).is_some())
            .count();
        let needs = rows.iter().filter(|r| r.matches(Section::Waiting)).count();
        let issues = rows.iter().filter(|r| r.problem()).count();
        let notes = if self.threads_available() && self.threads.ledger.enabled {
            self.threads
                .ledger
                .threads
                .iter()
                .filter(|t| {
                    project.is_none_or(|p| p.as_str() == t.project)
                        && self.threads.ledger.projects.contains_key(&t.project)
                        && t.messages
                            .last()
                            .is_some_and(|m| m.state == Delivery::Review)
                })
                .count()
        } else {
            0
        };
        let (done, total) = rows
            .iter()
            .filter_map(|r| r.plan.as_ref())
            .fold((0, 0), |(d, n), p| {
                (d + p.completed_step_count(), n + p.steps.len())
            });
        let objective = rows
            .iter()
            .filter(|r| r.goal.is_some())
            .max_by_key(|r| (r.working(), r.session.updated_at_ms))
            .and_then(|r| r.goal.clone())
            .or_else(|| {
                rows.iter()
                    .filter(|r| r.working())
                    .max_by_key(|r| r.session.updated_at_ms)
                    .map(|r| r.session.title.clone())
            });
        let hint = if !online {
            "Reconnect to see the latest updates."
        } else if !loaded {
            "Loading your conversations…"
        } else if needs + notes + model_requests > 0 {
            "You have requests to review. Select Needs review to see them."
        } else if issues > 0 {
            "Open Problems to see what stopped."
        } else if rows.is_empty() {
            "Choose a project or start a temporary chat."
        } else if working > 0 {
            "Your agents are working. Open any chat for details."
        } else {
            "Pick up a recent chat or start a new task."
        };
        let mut page = v_flex().w_full().min_w_0().flex_none().gap_2();
        let controls = h_flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap_2()
            .flex_wrap()
            .child(
                sidebar_icon("icons/vibex/cryosphere.svg")
                    .size(px(21.))
                    .text_color(theme.primary),
            )
            .child(div().font_semibold().child("Cryosphere"))
            .child(div().flex_1())
            .child(
                div()
                    .rounded_full()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(if online { theme.success } else { theme.warning })
                    .bg(if online {
                        theme.success.opacity(0.12)
                    } else {
                        theme.warning.opacity(0.12)
                    })
                    .child(if online { "Connected" } else { "Not connected" }),
            )
            .when(self.threads_available(), |bar| {
                bar.child(
                    Button::new("cryo-models")
                        .small()
                        .ghost()
                        .label(if model_requests > 0 {
                            format!("Models · {model_requests} to review")
                        } else {
                            "Models & reasoning".into()
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.open_models(None, cx))),
                )
            })
            .when(self.threads_available(), |bar| {
                bar.child(
                    Button::new("cryo-hierarchy")
                        .small()
                        .ghost()
                        .label("Agent Hierarchy")
                        .on_click(cx.listener(|this, _, window, cx| this.open_hierarchy(window, cx))),
                )
            })
            .when(self.threads_available(), |bar| {
                bar.child(
                    Button::new("cryo-hub")
                        .small()
                        .ghost()
                        .label("Agent Hub")
                        .on_click(cx.listener(|this, _, window, cx| this.open_comm_hub(window, cx))),
                )
            })
            .child(self.home_button("cryo-layout", "Customize", Section::Layout, cx));
        page = page.child(controls);
        if let Some(inbox) = self.home.inbox.clone() {
            page = page.child(self.home_inbox(&inbox, cx));
        }
        if view == Section::Layout {
            page = page.child(self.home_tools(cx));
        }
        let mut hero = v_flex()
            .w_full()
            .relative()
            .overflow_hidden()
            .min_w_0()
            .flex_none()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .when(
                theme::show_landscape(&self.ui_state.appearance, true),
                |h| h.child(crate::appearance_background::landscape_layer()),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(theme.background.opacity(0.30)),
            );
        let title = h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_xl()
                    .font_semibold()
                    .child(name),
            )
            .when_some(selector, |h, button| {
                h.child(
                    div()
                        .rounded(theme.radius)
                        .bg(theme.background.opacity(0.86))
                        .child(button),
                )
            });
        let hero_text = v_flex()
            .w_full()
            .relative()
            .min_w_0()
            .p_4()
            .gap_1()
            .when(!compact, |e| e.py_5().min_h(px(118.)).justify_center())
            .child(title)
            .child(
                div()
                    .text_sm()
                    .truncate()
                    .child(objective.unwrap_or_else(|| hint.to_string())),
            )
            .when_some(repo, |e, detail| {
                e.child(
                    div()
                        .text_xs()
                        .text_color(theme.primary)
                        .truncate()
                        .child(detail),
                )
            });
        hero = hero.child(hero_text);
        page = page.child(hero);
        let cards = [
            (
                "cryo-active",
                "icons/vibex/activity.svg",
                "Working now",
                working.to_string(),
                Section::Working,
                "See chats where an agent is working or starting.",
            ),
            (
                "cryo-plan",
                "icons/vibex/list-checks.svg",
                "Steps done",
                if total > 0 {
                    format!("{done} / {total}")
                } else {
                    "—".to_string()
                },
                Section::Plan,
                "Show the latest plans in loaded chats. A dash means no plan has been reported.",
            ),
            (
                "cryo-needs",
                "icons/vibex/shield-alert.svg",
                "Needs review",
                (needs + notes + model_requests).to_string(),
                Section::Waiting,
                "See agent questions, permission requests and messages to review.",
            ),
            (
                "cryo-problems",
                "icons/vibex/layers.svg",
                "Problems",
                issues.to_string(),
                Section::Problems,
                "Show chats with an error or a failed plan step.",
            ),
        ];
        if !prefs.hide_counts {
            let mut grid = v_flex().w_full().gap_2();
            for group in cards.chunks(if width < 510. { 2 } else { 4 }) {
                let mut strip = h_flex().w_full().gap_2();
                for (id, icon, name, count, mode, help) in group.iter().cloned() {
                    let tint = match mode {
                        Section::Waiting if needs + notes + model_requests > 0 => theme.warning,
                        Section::Problems if issues > 0 => theme.danger,
                        _ => theme.primary,
                    };
                    let number = if !loaded || !online {
                        "—".to_string()
                    } else {
                        count
                    };
                    let text = format!("{name}, {number}. {help}");
                    let content = v_flex()
                        .w_full()
                        .min_w_0()
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap_2()
                                .child(sidebar_icon(icon).text_color(tint))
                                .child(div().text_xl().font_semibold().child(number)),
                        )
                        .child(
                            div()
                                .w_full()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(name),
                        );
                    strip = strip.child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .rounded(theme.radius_lg)
                            .border_1()
                            .border_color(if view == mode { tint } else { theme.border })
                            .bg(theme::semantic_color("card", true))
                            .child(button_with_aria_label(
                                Button::new(id)
                                    .ghost()
                                    .w_full()
                                    .h(px(if compact { 54. } else { 66. }))
                                    .tooltip(help)
                                    .child(content)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.home_section(mode, cx)
                                    })),
                                text,
                            )),
                    );
                }
                grid = grid.child(strip);
            }
            page = page.child(grid);
        }
        let mut nav = h_flex()
            .gap_1()
            .flex_wrap()
            .w_full()
            .items_center()
            .child(self.home_button("cryo-overview", "Activity", Section::Recent, cx))
            .child(self.home_button("cryo-journal", "Recent updates", Section::Journal, cx))
            .child(self.home_button("cryo-resources", "Computer", Section::Computer, cx));
        if prefs.hide_counts {
            nav = nav
                .child(self.home_button("cryo-steps", "Plan", Section::Plan, cx))
                .child(self.home_button("cryo-review", "Requests", Section::Waiting, cx))
                .child(self.home_button("cryo-errors", "Problems", Section::Problems, cx));
        }
        let hub = self.forge_hub_view.read(cx);
        let cached = workspace.is_some()
            && hub.current_workspace_id() == workspace
            && !hub.is_loading()
            && online;
        let checks = if cached {
            hub.cached_ci_runs()
                .iter()
                .filter(|r| {
                    context
                        .is_none_or(|ctx| ctx.branch.as_ref().is_none_or(|b| *b == r.head_branch))
                })
                .max_by_key(|r| r.updated_at_ms)
                .map(|r| match r.status {
                    vibex_core::CheckRollupState::Passing => "Checks passed",
                    vibex_core::CheckRollupState::Failing => "Checks failed",
                    vibex_core::CheckRollupState::Pending => "Checks running",
                    vibex_core::CheckRollupState::Cancelled => "Checks cancelled",
                    _ => "Checks",
                })
                .unwrap_or("Checks")
        } else {
            "Checks"
        };
        let reviews = if cached && !hub.cached_prs().is_empty() {
            let pending = hub
                .cached_prs()
                .iter()
                .filter(|p| {
                    p.state == vibex_core::ChangeRequestState::Open
                        && p.review_decision
                            .as_deref()
                            .is_some_and(|d| d.eq_ignore_ascii_case("review_required"))
                })
                .count();
            if pending > 0 {
                format!("Reviews · {pending}")
            } else {
                "Code reviews".into()
            }
        } else {
            "Code reviews".into()
        };
        let ci_workspace = workspace.clone();
        nav = nav
            .child(div().flex_1())
            .child(
                Button::new("cryo-ci")
                    .small()
                    .ghost()
                    .label(checks)
                    .tooltip("See repository checks and their results in Repo Hub")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_forge_hub(ci_workspace.clone(), None, false, cx);
                        this.forge_hub_view.update(cx, |hub, cx| {
                            hub.activate_tab(ci_workspace.clone(), vibex_ui::RepoHubTab::CiRuns, cx)
                        });
                    })),
            )
            .child(
                Button::new("cryo-repo")
                    .small()
                    .ghost()
                    .icon(sidebar_icon("icons/vibex/git-branch.svg"))
                    .label(reviews)
                    .tooltip("Open Repo Hub to inspect pull requests and checks")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_forge_hub(workspace.clone(), None, false, cx);
                        this.forge_hub_view.update(cx, |hub, cx| {
                            hub.activate_tab(
                                workspace.clone(),
                                vibex_ui::RepoHubTab::ChangeRequests,
                                cx,
                            )
                        });
                    })),
            )
            .child(
                Button::new("cryosphere-usage")
                    .small()
                    .ghost()
                    .icon(sidebar_icon("icons/vibex/chart-column.svg"))
                    .label("Usage")
                    .on_click(cx.listener(|this, _, _, cx| this.open_usage(None, cx))),
            )
            .child(
                Button::new("cryosphere-search")
                    .small()
                    .ghost()
                    .icon(IconName::Search)
                    .tooltip("Search projects and chats")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_command_palette(window, cx)),
                    ),
            );
        page = page.child(nav);
        let limit = if compact { 2 } else { 3 };
        let heading = match view {
            Section::Recent | Section::Layout => "Agent activity",
            Section::Working => "Working now",
            Section::Plan => "Project steps",
            Section::Waiting => "Needs your attention",
            Section::Problems => "Problems",
            Section::Journal => "Recent updates",
            Section::Computer => "This computer",
        };
        rows.retain(|row| row.matches(view));
        let current = self.home.page.min(rows.len().saturating_sub(1) / limit);
        let start = current * limit;
        let rank = |r: &Row<'_>| {
            std::cmp::Reverse((
                if view == Section::Journal {
                    0
                } else {
                    r.priority()
                },
                r.session.updated_at_ms,
            ))
        };
        let end = (start + limit).min(rows.len());
        if end < rows.len() {
            rows.select_nth_unstable_by_key(end, rank);
        }
        rows[..end].sort_by_key(rank);
        let mut title = h_flex().w_full().items_center().gap_1().child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_sm()
                .font_semibold()
                .child(heading),
        );
        if rows.len() > limit {
            title = title
                .child(
                    Button::new("home-previous")
                        .small()
                        .ghost()
                        .disabled(current == 0)
                        .icon(IconName::ChevronLeft)
                        .tooltip("Previous chats")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.home.page = current.saturating_sub(1);
                            cx.notify()
                        })),
                )
                .child(div().text_xs().child(format!(
                    "{} / {}",
                    current + 1,
                    rows.len().div_ceil(limit)
                )))
                .child(
                    Button::new("home-more")
                        .small()
                        .ghost()
                        .disabled(end == rows.len())
                        .icon(IconName::ChevronRight)
                        .tooltip("More chats")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.home.page = current + 1;
                            cx.notify()
                        })),
                );
        }
        let mut panel = plate(cx).child(title);
        if view == Section::Waiting && notes > 0 {
            panel = panel.child(self.home_threads_link(
                format!("Review messages ({notes})"),
                "home-pending",
                cx,
            ));
        }
        if view == Section::Waiting && model_requests > 0 {
            panel = panel.child(
                Button::new("review-models")
                    .small()
                    .label(format!("Review model changes ({model_requests})"))
                    .on_click(cx.listener(|this, _, _, cx| this.open_models(None, cx))),
            );
        }
        if view == Section::Journal {
            for event in self
                .models
                .book
                .events
                .iter()
                .rev()
                .filter(|event| rows.iter().any(|r| r.session.id == event.session))
                .take(2)
            {
                let id = event.session.clone();
                panel = panel.child(
                    Button::new(format!("home-{}", event.id))
                        .small()
                        .ghost()
                        .label(format!(
                            "{} · {} · {}",
                            time(event.at),
                            event.status,
                            event.after
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_models(Some(id.clone()), cx)
                        })),
                );
            }
        }
        if rows.is_empty() {
            let empty = if !loaded || !online {
                hint
            } else {
                match view {
                    Section::Waiting if notes + model_requests > 0 => "No other requests.",
                    Section::Waiting => "You’re all caught up.",
                    Section::Working => "No agents are working right now.",
                    Section::Plan => "When an agent shares a plan, its steps will appear here.",
                    Section::Problems => "No chat errors or failed plan steps reported.",
                    _ => "Start a chat. Your agent’s updates will appear here.",
                }
            };
            panel = panel.child(
                div()
                    .p_2()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(empty),
            );
        }
        for row in &rows[start..end] {
            panel = panel.child(self.cryosphere_session(row, view, cx));
        }
        let activity = if view == Section::Computer {
            self.home_computer(cx)
        } else {
            panel.into_any_element()
        };
        let messages = if self.threads_available() && !prefs.hide_messages {
            Some(self.conversation_window(cx).unwrap_or_else(||plate(cx).gap_2()
                .child(div().text_sm().font_semibold().child("Agent conversations"))
                .child(div().text_sm().text_color(theme.muted_foreground).child("Pair two chats to let agents ask each other questions. You approve every message."))
                .child(self.home_threads_link("Set up Agent Threads".into(),"home-pair",cx)).into_any_element()))
        } else {
            None
        };
        if prefs.hide_messages && self.threads_available() {
            page = page.child(self.home_threads_link("Agent Threads".into(), "home-hidden", cx));
        }
        if let Some(messages) = messages {
            let (a, b) = if prefs.messages_first {
                (messages, activity)
            } else {
                (activity, messages)
            };
            if width >= 610. {
                let portion = if prefs.wide_activity { 0.64 } else { 0.54 };
                page = page.child(
                    h_flex()
                        .items_start()
                        .gap_2()
                        .w_full()
                        .child(
                            div()
                                .w(gpui::relative(if prefs.messages_first {
                                    1. - portion
                                } else {
                                    portion
                                }))
                                .min_w_0()
                                .child(a),
                        )
                        .child(div().min_w_0().flex_1().child(b)),
                );
            } else {
                page = page.child(a).child(b);
            }
        } else {
            page = page.child(activity);
        }
        page.into_any_element()
    }
    fn home_threads_link(&self, title: String, id: &'static str, cx: &Context<Self>) -> AnyElement {
        Button::new(id)
            .small()
            .ghost()
            .icon(sidebar_icon("icons/vibex/workflow.svg"))
            .label(title)
            .on_click(cx.listener(|this, _, _, cx| {
                this.threads.open = true;
                this.threads.audit = false;
                this.threads.featured = None;
                cx.notify()
            }))
            .into_any_element()
    }
    pub(super) fn cryosphere_view(&self, id: &str) -> Option<&SessionView> {
        if self.view_session_id.as_ref().map(VibexSessionId::as_str) == Some(id) {
            Some(&self.view)
        } else {
            self.session_views.get(id)
        }
    }

    fn cryosphere_workspace(&self, session: &AgentSession) -> String {
        let mut workspace = project_name_from_root(self.resolved_locale(), &session.workspace_root);
        if let Some(branch) = self
            .workspace_contexts
            .get(session.workspace_id.as_str())
            .and_then(|context| context.branch.as_deref())
        {
            workspace.push_str("  /  ");
            workspace.push_str(branch);
        }
        workspace
    }

    /// Keep the lead's objective and the hand-off visible in a worker pane.
    /// An unrelated split must never inherit a neighbour's goal.
    pub(super) fn cryosphere_pane_context(
        &self,
        id: &str,
        focused: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let session = self.registered_session(id)?;
        let workspace = self.cryosphere_workspace(session);
        let node = self.delegated_tree.get(id);
        let parent = node
            .and_then(|node| node.parent_session_ref.as_ref())
            .filter(|parent| !self.session_hidden_from_sidebar(&parent.id));
        let mut handoff = self.session_agent_label(id);
        if let Some(parent) = parent {
            handoff = format!("{} → {handoff}", self.session_agent_label(&parent.id));
        }
        if let Some(task) = node.and_then(|node| node.task_title.as_deref()) {
            handoff.push_str("  ·  ");
            handoff.push_str(task);
        }
        let lead = parent.map_or(id, |parent| parent.id.as_str());
        let goal = self
            .cryosphere_view(lead)
            .and_then(|view| {
                let items = &view.timeline.items;
                current_active_goal(&items[items.len().saturating_sub(64)..])
            })
            .filter(|active| {
                active.goal.phase.is_open() && !active.goal.objective.trim().is_empty()
            });
        let theme = cx.theme();
        Some(
            v_flex()
                .flex_none()
                .w_full()
                .min_w_0()
                .px_3()
                .py_1()
                .text_xs()
                .bg(theme::semantic_color("card", true))
                .border_b_1()
                .border_color(if focused { theme.primary } else { theme.border })
                .child(
                    h_flex()
                        .min_w_0()
                        .w_full()
                        .gap_3()
                        .items_center()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_color(theme.foreground)
                                .child(handoff),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .max_w(gpui::relative(0.46))
                                .truncate()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(workspace),
                        )
                        .when(self.threads_available(), |bar| {
                            let session_id = session.id.clone();
                            bar.child(
                                Button::new(format!("pane-models-{id}"))
                                    .small()
                                    .ghost()
                                    .label(if self.models.book.pending(&session_id).is_some() {
                                        "Review model"
                                    } else {
                                        "Model"
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_new_session(None, window, cx);
                                        this.open_models(Some(session_id.clone()), cx);
                                    })),
                            )
                        }),
                )
                .when_some(goal, |pane, active| {
                    pane.child(
                        div()
                            .w_full()
                            .truncate()
                            .text_color(theme.primary)
                            .child(format!(
                                "{} · {}",
                                locale::text("Goal", "目标", "目標"),
                                active.goal.objective
                            )),
                    )
                })
                .into_any_element(),
        )
    }

    fn cryosphere_session(
        &self,
        row: &Row<'_>,
        section: Section,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let s = row.session;
        let id = s.id.clone();
        let (status, color) = match row.state {
            AgentSessionState::NeedsInput => ("Needs you", theme.warning),
            AgentSessionState::Running => ("Working", theme.success),
            AgentSessionState::Initializing => ("Starting", theme.primary),
            AgentSessionState::Error => ("Error", theme.danger),
            AgentSessionState::Closed => ("Closed", theme.muted_foreground),
            _ if row.unread => ("New reply", theme.primary),
            _ => ("Ready", theme.muted_foreground),
        };
        let title = self
            .pending_scheduled_session_title(s)
            .or_else(|| self.typed_session_title(s))
            .unwrap_or_else(|| s.title.clone());
        let agent = self
            .session_desired_agent_id(id.as_str())
            .unwrap_or(&s.agent_id);
        let mut identity = runtime_agent_label(&self.agent_snapshots, agent).to_string();
        let view = self.cryosphere_view(id.as_str());
        if let Some(model) = view
            .and_then(|v| v.runtime_selection.as_ref())
            .and_then(|r| r.effective.model_id())
        {
            identity.push_str(&format!(" · {model}"));
            if let Some(effort) = view
                .and_then(|v| v.runtime_selection.as_ref())
                .and_then(|r| r.effective.reasoning_effort.as_deref())
            {
                identity.push_str(&format!(
                    " · {}",
                    vibex_desktop_runtime::adaptive::effort_label(effort)
                ));
            }
        }
        let mut detail = self.cryosphere_workspace(s);
        if let Some(n) = view
            .and_then(|v| v.token_usage.as_ref())
            .and_then(|u| u.total_tokens)
        {
            detail.push_str(&format!(" · {} tokens", format_compact_tokens(n)));
        }
        let mut label = format!("{identity}, {status}, {title}, {detail}");
        let when = time(s.updated_at_ms);
        let mut body = v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .font_semibold()
                            .text_sm()
                            .child(identity),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .rounded_full()
                            .px_2()
                            .text_color(color)
                            .bg(color.opacity(0.12))
                            .child(status),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(title),
            );
        let mut height = 58.;
        if section == Section::Journal {
            height += 20.;
            body = body.child(
                div()
                    .w_full()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("{when} · {detail}")),
            );
        }
        if let Some(plan) = &row.plan {
            let done = plan.completed_step_count();
            let total = plan.steps.len();
            label.push_str(&format!(", {done} of {total} steps complete"));
            body = body.child(meter(done as f32 / total as f32, cx));
            height += 8.;
            if section == Section::Plan {
                let start = plan
                    .steps
                    .iter()
                    .position(|p| p.status != PlanStepStatus::Completed)
                    .unwrap_or(total)
                    .min(total.saturating_sub(3));
                for (i, step) in plan.steps.iter().enumerate().skip(start).take(3) {
                    let (state, tint) = match step.status {
                        PlanStepStatus::Pending => ("Next", theme.muted_foreground),
                        PlanStepStatus::Running => ("Now", theme.primary),
                        PlanStepStatus::Completed => ("Done", theme.success),
                        PlanStepStatus::Failed => ("Failed", theme.danger),
                    };
                    body = body.child(
                        div()
                            .w_full()
                            .truncate()
                            .text_xs()
                            .text_color(tint)
                            .child(format!("{}/{} · {state} · {}", i + 1, total, step.title)),
                    );
                    height += 22.;
                }
            }
        }
        let content = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap_2()
            .child(
                div()
                    .rounded(theme.radius)
                    .p_2()
                    .bg(theme.primary.opacity(0.10))
                    .child(runtime_agent_icon(agent.as_str())),
            )
            .child(body);
        button_with_aria_label(
            Button::new(format!("cryosphere-session-{}", id.as_str()))
                .ghost()
                .w_full()
                .h(px(height))
                .px_1()
                .tooltip(label.clone())
                .child(content)
                .on_click(cx.listener(move |this, _, _, cx| this.select_session(id.clone(), cx))),
            label,
        )
        .into_any_element()
    }
    pub(super) fn home_composer_actions(&self, cx: &Context<Self>) -> AnyElement {
        let mut bar = h_flex()
            .items_center()
            .gap_1()
            .w_full()
            .flex_wrap()
            .child(div().text_sm().font_semibold().child("New chat"))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Send to one agent"),
            )
            .when(self.threads_available(), |bar| {
                bar.child(
                    Button::new("cryo-group")
                        .small()
                        .ghost()
                        .label("Group chat")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.group.open = true;
                            cx.notify()
                        })),
                )
            })
            .when(self.threads_available(), |bar| {
                bar.child(
                    Button::new("cryo-team-chat")
                        .small()
                        .ghost()
                        .label("Team chat")
                        .tooltip("Open the Agent Communication Hub Team chat")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_comm_hub(window, cx)
                        })),
                )
            })
            .child(div().flex_1());
        if self.new_session_input.read(cx).value().is_empty()
            && self.new_session_input.read(cx).tokens().is_empty()
        {
            for (id, title, prompt) in [
                (
                    "cryo-brief",
                    "Catch me up",
                    "Summarize recent changes in this project in plain language. Include dates and links to the commits or files. What is finished, what needs my attention and what should we do next?",
                ),
                (
                    "cryo-draft",
                    "Make a plan",
                    "Make a short plan for my agents. Describe each task, who should do it and what needs to happen first. Wait for my approval before assigning work or making changes. My goal is ",
                ),
                (
                    "cryo-check",
                    "Check tests",
                    "Find this project's test instructions. Explain which tests you can run safely, run those checks and summarize any failures. Do not change the code.",
                ),
            ] {
                bar = bar.child(
                    Button::new(id)
                        .small()
                        .ghost()
                        .label(title)
                        .tooltip(format!("Draft a message (review before sending)\n{prompt}"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if !this.new_session_input.read(cx).value().is_empty()
                                || !this.new_session_input.read(cx).tokens().is_empty()
                            {
                                return;
                            }
                            this.new_session_input.update(cx, |input, cx| {
                                input.set_value(prompt.to_owned(), window, cx);
                                let end = input.value().len();
                                input.set_selected_range(end..end, cx);
                                input.focus(window, cx);
                            });
                            this.sync_composer_command_entry(ComposerTarget::NewSession, cx);
                            this.refresh_active_suggestions(ComposerTarget::NewSession, cx);
                            cx.notify()
                        })),
                );
            }
        }
        bar.into_any_element()
    }
}
