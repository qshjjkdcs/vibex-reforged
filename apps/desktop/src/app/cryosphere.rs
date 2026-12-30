//! A bounded view of the active runtime. Never hydrate a conversation for home.
use super::*;

const HOME_ROWS: usize = 3;

fn priority(state: AgentSessionState, unread: bool) -> u8 {
    match state {
        AgentSessionState::NeedsInput => 3,
        AgentSessionState::Running | AgentSessionState::Initializing => 2,
        _ if unread => 1,
        _ => 0,
    }
}

impl VibexWorkbench {
    pub(super) fn cryosphere_heading(&self, cx: &App) -> AnyElement {
        h_flex()
            .items_center()
            .gap_3()
            .child(
                sidebar_icon("icons/vibex/vibex-mark.svg")
                    .size(gpui::rems(1.75))
                    .text_color(cx.theme().primary),
            )
            .child(div().text_xl().font_semibold().child("Cryosphere"))
            .into_any_element()
    }

    pub(super) fn cryosphere_activity(&self, width: f32, cx: &Context<Self>) -> AnyElement {
        let mut recent: Vec<((u8, i64), &AgentSession, AgentSessionState, bool)> =
            Vec::with_capacity(HOME_ROWS + 1);
        if self.sessions_loaded && self.runtime_switch_pending.is_none() {
            for session in self.sessions.iter().chain(self.delegated_sessions.values()) {
                let id = session.id.as_str();
                if session.archived_at_ms.is_some()
                    || session.deleted_at_ms.is_some()
                    || session.state == AgentSessionState::Archived
                    || self.session_hidden_from_sidebar(id)
                    || self.is_side_chat_session_id(id)
                {
                    continue;
                }
                let state = self.sidebar_session_row_state(session);
                let unread = !session_display_state_suppresses_unread(state)
                    && self.unread_agent_completion_session_ids.contains(id);
                let rank = (priority(state, unread), session.updated_at_ms);
                let at = recent.partition_point(|(key, ..)| *key >= rank);
                if at < HOME_ROWS {
                    recent.insert(at, (rank, session, state, unread));
                    recent.truncate(HOME_ROWS);
                }
            }
        }
        let theme = cx.theme();
        let conversations = self.conversation_window(cx);
        let split = conversations.is_some() && width >= 560.;
        let session_width = if split { (width - 8.) / 2. } else { width };
        let header = h_flex()
            .items_center()
            .gap_2()
            .w_full()
            .when(!recent.is_empty(), |row| {
                row.child(div().text_sm().font_medium().truncate().child(locale::text(
                    "Session activity",
                    "会话动态",
                    "工作階段動態",
                )))
            })
            .child(div().flex_1())
            .child(
                Button::new("cryosphere-search")
                    .small()
                    .ghost()
                    .icon(IconName::Search)
                    .tooltip(locale::text("Search", "搜索", "搜尋"))
                    .when(!split, |b| b.label(locale::text("Search", "搜索", "搜尋")))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_command_palette(window, cx)),
                    ),
            )
            .child(
                Button::new("cryosphere-usage")
                    .small()
                    .ghost()
                    .icon(sidebar_icon("icons/vibex/activity.svg"))
                    .tooltip(locale::text("Usage", "用量", "用量"))
                    .when(!split, |b| b.label(locale::text("Usage", "用量", "用量")))
                    .on_click(cx.listener(|this, _, _, cx| this.open_usage(None, cx))),
            );
        let cards = self.thread_cards(width, cx);
        let panel = v_flex()
            .p_2()
            .gap_1()
            .w_full()
            .min_w_0()
            .rounded(theme.radius_lg)
            .when(!recent.is_empty(), |panel| {
                panel
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme::semantic_color("card", true).alpha(
                        if theme::show_landscape(&self.ui_state.appearance, true) {
                            0.90
                        } else {
                            1.0
                        },
                    ))
            })
            .child(header)
            .children(recent.into_iter().map(|(_, session, state, unread)| {
                self.cryosphere_session(session, state, unread, session_width, cx)
            }))
            .into_any_element();
        let windows = match conversations {
            Some(feed) if split => h_flex()
                .w_full()
                .items_start()
                .gap_2()
                .child(div().min_w_0().flex_1().child(feed))
                .child(div().min_w_0().flex_1().child(panel))
                .into_any_element(),
            Some(feed) => v_flex()
                .w_full()
                .gap_2()
                .child(feed)
                .child(panel)
                .into_any_element(),
            None => panel,
        };
        v_flex()
            .mt_3()
            .gap_2()
            .w_full()
            .min_w_0()
            .children(cards)
            .child(windows)
            .into_any_element()
    }

    fn cryosphere_view(&self, id: &str) -> Option<&SessionView> {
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
        cx: &App,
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
                        ),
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
        session: &AgentSession,
        state: AgentSessionState,
        unread: bool,
        width: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id = session.id.clone();
        let theme = cx.theme();
        let (status, color) = match state {
            AgentSessionState::NeedsInput => (
                locale::text("Needs input", "待处理", "待處理"),
                theme.warning,
            ),
            AgentSessionState::Running => {
                (locale::text("Running", "运行中", "執行中"), theme.success)
            }
            AgentSessionState::Initializing => {
                (locale::text("Starting", "启动中", "啟動中"), theme.primary)
            }
            AgentSessionState::Error => (locale::text("Error", "错误", "錯誤"), theme.danger),
            _ if unread => (locale::text("Unread", "未读", "未讀"), theme.primary),
            AgentSessionState::Closed => (
                locale::text("Closed", "已关闭", "已關閉"),
                theme.muted_foreground,
            ),
            _ => (locale::text("Idle", "空闲", "閒置"), theme.muted_foreground),
        };
        let title = self
            .pending_scheduled_session_title(session)
            .or_else(|| self.typed_session_title(session))
            .unwrap_or_else(|| session.title.clone());
        let agent = self
            .session_desired_agent_id(id.as_str())
            .unwrap_or(&session.agent_id);
        let agent = runtime_agent_label(&self.agent_snapshots, agent);
        let mut details = format!("{agent}  ·  {}", self.cryosphere_workspace(session));
        let view = self.cryosphere_view(id.as_str());
        if let Some(view) = view {
            // Limit projections to the recent tail of already loaded histories.
            let items = &view.timeline.items;
            let tail = &items[items.len().saturating_sub(64)..];
            if let Some(plan) = current_agent_plan(tail) {
                details.push_str("  ·  ");
                details.push_str(&composer_plan_completed_steps_label(
                    self.resolved_locale(),
                    plan.completed_step_count(),
                    plan.steps.len(),
                ));
            }
        }
        let tokens = view
            .and_then(|view| view.token_usage.as_ref())
            .and_then(|usage| usage.total_tokens)
            .map(|n| {
                format!(
                    "{} {}",
                    format_compact_tokens(n),
                    locale::text("tokens", "令牌", "權杖")
                )
            });
        let mut label = format!("{title}, {details}, {status}");
        if let Some(value) = &tokens {
            label.push_str(", ");
            label.push_str(value);
        }
        let row = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap_3()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .truncate()
                            .text_color(theme.foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(theme.muted_foreground)
                            .child(details),
                    ),
            )
            .when_some(tokens.filter(|_| width > 540.0), |row, value| {
                row.child(
                    div()
                        .flex_none()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(value),
                )
            })
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(color)
                    .when(state == AgentSessionState::Running, |row| {
                        row.child(
                            ActivityIndicator::sidebar(format!(
                                "cryosphere-running-{}",
                                id.as_str()
                            ))
                            .color(color),
                        )
                    })
                    .child(status),
            );
        button_with_aria_label(
            Button::new(format!("cryosphere-session-{}", id.as_str()))
                .ghost()
                .w_full()
                .h_12()
                .px_2()
                .tooltip(label.clone())
                .child(row)
                .on_click(cx.listener(move |this, _, _, cx| this.select_session(id.clone(), cx))),
            label,
        )
        .into_any_element()
    }
}
