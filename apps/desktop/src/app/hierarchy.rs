//! Agent Hierarchy: owner-facing page over the runtime-owned workforce ledger.
//! Every edit is local until Preview/Apply; the backend validates structure,
//! authority, models, efforts and revisions before anything is saved.
use super::*;
use std::collections::BTreeSet;
use vibex_desktop_runtime::{
    FallbackAction, HierarchyAction, HierarchyAuditEntry, HierarchyLiveAgent, RoleKind, SwitchPolicy,
    HierarchyPreset, WorkforceAgent, WorkforceBook, WorkforceDraft, WorkforceValidation,
    compatibility::Registry,
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum EditField {
    #[default]
    Name,
    Role,
    Responsibilities,
    Workspace,
}

#[derive(Default)]
struct ModelGuideRow {
    label: String,
    context: Option<u64>,
    vision: Option<bool>,
    efforts: Vec<String>,
    available: bool,
    roles: Vec<String>,
}

pub(super) struct HierarchyPanel {
    pub open: bool,
    book: Option<WorkforceBook>,
    draft: Option<WorkforceDraft>,
    live: Vec<HierarchyLiveAgent>,
    audit: Vec<HierarchyAuditEntry>,
    validation: Option<WorkforceValidation>,
    registry: Option<Registry>,
    selected: Option<String>,
    selected_preset: Option<String>,
    field: EditField,
    advanced: bool,
    zoom: u8,
    collapsed: BTreeSet<String>,
    error: Option<String>,
    notice: Option<String>,
    busy: bool,
    query: Option<Task<()>>,
    generation: u64,
}

impl Default for HierarchyPanel {
    fn default() -> Self {
        Self {
            open: false,
            book: None,
            draft: None,
            live: Vec::new(),
            audit: Vec::new(),
            validation: None,
            registry: None,
            selected: None,
            selected_preset: None,
            field: EditField::default(),
            advanced: false,
            zoom: 100,
            collapsed: BTreeSet::new(),
            error: None,
            notice: None,
            busy: false,
            query: None,
            generation: 0,
        }
    }
}

fn hcard(cx: &App) -> Div {
    v_flex()
        .w_full()
        .gap_2()
        .p_3()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(theme::semantic_color("card", true))
}
fn htext(value: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(value.into())
}
fn htitle(value: impl Into<SharedString>) -> Div {
    div().text_sm().font_semibold().child(value.into())
}
fn status_color(status: &str, cx: &App) -> gpui::Hsla {
    match status {
        "running" | "starting" => cx.theme().success,
        "needs_input" | "error" => cx.theme().warning,
        "not_bound" | "missing" => cx.theme().muted_foreground,
        _ => cx.theme().primary,
    }
}
fn live_row<'a>(live: &'a [HierarchyLiveAgent], id: &str) -> Option<&'a HierarchyLiveAgent> {
    live.iter().find(|row| row.agent_id == id)
}

const TOKEN_BUDGET_STEPS: [u64; 8] = [
    50_000,
    100_000,
    250_000,
    500_000,
    1_000_000,
    2_000_000,
    5_000_000,
    10_000_000,
];
const MAX_CONCURRENT_STEPS: [u8; 6] = [1, 2, 3, 4, 6, 8];

/// Cycles a token budget through a short list of readable values and back to
/// "No limit". Values that were set outside the page (a hand-edited ledger)
/// are preserved until the next step above them.
fn next_token_budget(current: Option<u64>) -> Option<u64> {
    match current {
        None | Some(0) => Some(TOKEN_BUDGET_STEPS[0]),
        Some(value) => TOKEN_BUDGET_STEPS
            .iter()
            .copied()
            .find(|step| *step > value),
    }
}

fn token_budget_label(value: Option<u64>) -> String {
    match value {
        None | Some(0) => "No limit".into(),
        Some(value) if value % 1_000_000 == 0 => format!("{}M tokens", value / 1_000_000),
        Some(value) if value % 1_000 == 0 => format!("{}k tokens", value / 1_000),
        Some(value) => format!("{value} tokens"),
    }
}

fn next_provider_limit(current: Option<u8>) -> Option<u8> {
    match current {
        None => Some(1),
        Some(value) => MAX_CONCURRENT_STEPS
            .iter()
            .copied()
            .find(|step| *step > value),
    }
}

fn provider_limit_label(value: Option<u8>) -> String {
    match value {
        None | Some(0) => "No cap".into(),
        Some(value) => format!("{value} at a time"),
    }
}

impl VibexWorkbench {
    pub(super) fn open_hierarchy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.comm_hub.open = false;
        self.comm_hub.monitor = None;
        self.comm_hub.pending = None;
        self.models.open = false;
        self.group.open = false;
        self.threads.open = false;
        self.hierarchy.open = true;
        self.hierarchy.draft = None;
        self.hierarchy.selected = None;
        self.hierarchy.error = None;
        self.hierarchy.notice = None;
        self.hierarchy_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.hierarchy_preset
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.refresh_hierarchy(cx);
        cx.notify();
    }

    fn refresh_hierarchy(&mut self, cx: &mut Context<Self>) {
        let Some(runtime) = self.local_authority() else {
            return;
        };
        let service = runtime.vibex_use();
        let draft = self.hierarchy.draft.clone();
        self.hierarchy.generation = self.hierarchy.generation.wrapping_add(1);
        let generation = self.hierarchy.generation;
        self.hierarchy.busy = true;
        let runner = gpui_tokio::Tokio::spawn(cx, async move {
            let book = service.hierarchy_snapshot();
            let live = service.hierarchy_live();
            let registry = service.compatibility().await;
            let validation = match &draft {
                Some(draft) => Some(service.hierarchy_preview(draft).await),
                None => None,
            };
            let audit = service.hierarchy_audit(6).unwrap_or_default();
            (book, live, registry, validation, audit)
        });
        self.hierarchy.query = Some(cx.spawn(
            async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                let result = runner.await;
                let _ = entity.update(cx, |this, cx| {
                    if this.hierarchy.generation != generation {
                        return;
                    }
                    this.hierarchy.busy = false;
                    this.hierarchy.query = None;
                    match result {
                        Ok((Ok(book), Ok(live), Ok(registry), validation, audit)) => {
                            if this.hierarchy.draft.is_none() {
                                this.hierarchy.draft = Some(WorkforceDraft {
                                    agents: book.agents.clone(),
                                    settings: book.settings.clone(),
                                    label: Some(book.active_name.clone()),
                                });
                            }
                            if let Some(selected) = &this.hierarchy.selected
                                && !book.agents.iter().any(|a| &a.id == selected)
                            {
                                this.hierarchy.selected = None;
                            }
                            if let Some(preset) = &this.hierarchy.selected_preset
                                && !book.presets.iter().any(|p| &p.id == preset)
                            {
                                this.hierarchy.selected_preset = None;
                            }
                            this.hierarchy.book = Some(book);
                            this.hierarchy.live = live;
                            this.hierarchy.audit = audit;
                            this.hierarchy.registry = Some(registry);
                            if let Some(Ok(validation)) = validation {
                                this.hierarchy.validation = Some(validation);
                            }
                            this.hierarchy.error = None;
                        }
                        _ => {
                            this.hierarchy.error = Some(
                                "Could not load the agent hierarchy. Check the local runtime and try Refresh."
                                    .into(),
                            )
                        }
                    }
                    cx.notify()
                });
            },
        ));
        cx.notify();
    }

    fn preview_hierarchy(&mut self, cx: &mut Context<Self>) {
        let Some(runtime) = self.local_authority() else {
            return;
        };
        let Some(draft) = self.hierarchy.draft.clone() else {
            return;
        };
        let service = runtime.vibex_use();
        self.hierarchy.generation = self.hierarchy.generation.wrapping_add(1);
        let generation = self.hierarchy.generation;
        self.hierarchy.busy = true;
        let runner = gpui_tokio::Tokio::spawn(cx, async move { service.hierarchy_preview(&draft).await });
        self.hierarchy.query = Some(cx.spawn(
            async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                let result = runner.await;
                let _ = entity.update(cx, |this, cx| {
                    if this.hierarchy.generation != generation {
                        return;
                    }
                    this.hierarchy.busy = false;
                    this.hierarchy.query = None;
                    match result {
                        Ok(Ok(validation)) => {
                            this.hierarchy.notice = Some(if validation.ok {
                                "Preview valid. Apply to save these changes.".into()
                            } else {
                                "Preview found problems. Fix them before applying.".into()
                            });
                            this.hierarchy.validation = Some(validation);
                            this.hierarchy.error = None;
                        }
                        Ok(Err(error)) => this.hierarchy.error = Some(error.message),
                        Err(_) => this.hierarchy.error = Some("Preview was interrupted.".into()),
                    }
                    cx.notify()
                });
            },
        ));
        cx.notify();
    }

    fn apply_hierarchy(&mut self, cx: &mut Context<Self>) {
        let Some(runtime) = self.local_authority() else {
            return;
        };
        let Some(book) = self.hierarchy.book.clone() else {
            return;
        };
        let Some(draft) = self.hierarchy.draft.clone() else {
            return;
        };
        let service = runtime.vibex_use();
        self.hierarchy.generation = self.hierarchy.generation.wrapping_add(1);
        let generation = self.hierarchy.generation;
        self.hierarchy.busy = true;
        let runner = gpui_tokio::Tokio::spawn(cx, async move {
            let result = service.hierarchy_apply(book.revision, draft).await;
            let live = service.hierarchy_live().ok();
            (result, live)
        });
        self.hierarchy.query = Some(cx.spawn(
            async move |entity: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                let result = runner.await;
                let _ = entity.update(cx, |this, cx| {
                    if this.hierarchy.generation != generation {
                        return;
                    }
                    this.hierarchy.busy = false;
                    this.hierarchy.query = None;
                    match result {
                        Ok((Ok(book), live)) => {
                            this.hierarchy.draft = Some(WorkforceDraft {
                                agents: book.agents.clone(),
                                settings: book.settings.clone(),
                                label: Some(book.active_name.clone()),
                            });
                            this.hierarchy.book = Some(book);
                            if let Some(live) = live {
                                this.hierarchy.live = live;
                            }
                            this.hierarchy.notice = Some("Hierarchy applied.".into());
                            this.hierarchy.error = None;
                            this.refresh_hierarchy(cx);
                        }
                        Ok((Err(error), _)) => this.hierarchy.error = Some(error.message),
                        Err(_) => this.hierarchy.error = Some("Apply was interrupted.".into()),
                    }
                    cx.notify()
                });
            },
        ));
        cx.notify();
    }

    fn hierarchy_action(&mut self, action: HierarchyAction, cx: &mut Context<Self>) {
        let Some(runtime) = self.local_authority() else {
            return;
        };
        let service = runtime.vibex_use();
        match service.hierarchy_action(action) {
            Ok(book) => {
                this_set_draft(&mut self.hierarchy, &book);
                self.hierarchy.notice = Some("Hierarchy updated. Previous state is available with Undo.".into());
                self.hierarchy.error = None;
                self.refresh_hierarchy(cx);
            }
            Err(error) => self.hierarchy.error = Some(error.message),
        }
        cx.notify();
    }

    fn sync_hierarchy_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.hierarchy.selected.clone() else {
            return;
        };
        let Some(agent) = self
            .hierarchy
            .draft
            .as_ref()
            .and_then(|d| d.agents.iter().find(|a| a.id == id))
            .cloned()
        else {
            return;
        };
        let value = match self.hierarchy.field {
            EditField::Name => agent.name,
            EditField::Role => agent.role,
            EditField::Responsibilities => agent.responsibilities.join("; "),
            EditField::Workspace => agent.workspace.unwrap_or_default(),
        };
        self.hierarchy_input
            .update(cx, |input, cx| input.set_value(value, window, cx));
    }

    fn with_selected_agent(&mut self, change: impl FnOnce(&mut WorkforceAgent)) {
        let Some(id) = self.hierarchy.selected.clone() else {
            return;
        };
        if let Some(draft) = &mut self.hierarchy.draft
            && let Some(agent) = draft.agents.iter_mut().find(|a| a.id == id)
        {
            change(agent);
            self.hierarchy.notice = None;
        }
    }

    fn add_hierarchy_agent(&mut self) {
        let Some(draft) = &mut self.hierarchy.draft else {
            return;
        };
        let mut n = draft.agents.len() + 1;
        let id = loop {
            let candidate = format!("agent-{n}");
            if !draft.agents.iter().any(|a| a.id == candidate) {
                break candidate;
            }
            n += 1;
        };
        let supervisor = draft
            .agents
            .iter()
            .find(|a| {
                matches!(
                    a.role_kind,
                    RoleKind::ChiefOrchestrator | RoleKind::ChiefOrchestratorAndAdvisor
                )
            })
            .map(|a| a.id.clone());
        draft.agents.push(WorkforceAgent {
            id: id.clone(),
            name: format!("New agent {n}"),
            role: "Specialist".into(),
            role_kind: RoleKind::Specialist,
            tier: 3,
            supervisor,
            ..WorkforceAgent::default()
        });
        self.hierarchy.selected = Some(id);
        self.hierarchy.notice = Some("Agent added to the draft. Choose its provider and model, then Apply.".into());
    }

    pub(super) fn hierarchy_panel(&self, cx: &Context<Self>) -> AnyElement {
        let Some(draft) = self.hierarchy.draft.as_ref() else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .child(htitle("Agent Hierarchy"))
                .child(htext(
                    if self.hierarchy.error.is_some() {
                        "The hierarchy could not be loaded. Use Refresh."
                    } else {
                        "Loading the workforce…"
                    },
                    cx,
                ))
                .into_any_element();
        };
        let book = self.hierarchy.book.as_ref();
        let selected = self.hierarchy.selected.as_ref();
        let zoom = f32::from(self.hierarchy.zoom.max(70).min(140)) / 100.0;
        let mut page = v_flex()
            .w_full()
            .max_w(px(980.))
            .gap_3()
            .flex_none()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(
                        Button::new("hierarchy-home")
                            .small()
                            .ghost()
                            .icon(IconName::ChevronLeft)
                            .label("Home")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.hierarchy.open = false;
                                cx.notify()
                            })),
                    )
                    .child(htitle("Agent Hierarchy"))
                    .child(div().flex_1())
                    .child(
                        Button::new("hierarchy-refresh")
                            .small()
                            .ghost()
                            .label(if self.hierarchy.busy { "Working" } else { "Refresh" })
                            .disabled(self.hierarchy.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_hierarchy(cx))),
                    ),
            )
            .child(htext(
                "Agents are the roles that do the work. Each keeps its identity and permissions when its model changes. Preview before applying; applying saves this workforce configuration.",
                cx,
            ));
        if let Some(error) = &self.hierarchy.error {
            page = page.child(
                div()
                    .p_2()
                    .rounded(cx.theme().radius_lg)
                    .text_sm()
                    .text_color(cx.theme().warning)
                    .bg(cx.theme().warning.opacity(0.10))
                    .child(error.clone()),
            );
        }
        if let Some(notice) = &self.hierarchy.notice {
            page = page.child(htext(notice.clone(), cx));
        }
        // Live overview and draft controls.
        let live = &self.hierarchy.live;
        let active = live.iter().filter(|l| l.state == "running" || l.state == "starting").count();
        let idle = live.iter().filter(|l| l.state == "idle").count();
        let queued = live.iter().filter(|l| l.queued).count();
        let unbound = live.iter().filter(|l| l.state == "not_bound").count();
        let revision = book.map(|b| b.revision).unwrap_or(draft.settings.max_concurrent_agents as u64);
        let mut toolbar = h_flex().gap_2().flex_wrap().items_center()
            .child(htext(format!("Revision {revision}"), cx))
            .child(htext(format!("Active {active} · Idle {idle} · Queued {queued} · Not linked {unbound}"), cx))
            .child(div().flex_1());
        toolbar = toolbar
            .child(Button::new("hierarchy-undo").small().ghost().label("Undo").disabled(self.hierarchy.busy || book.is_none_or(|b| b.undo.is_empty())).on_click(cx.listener(|this, _, _, cx| this.hierarchy_action(HierarchyAction::Undo, cx))))
            .child(Button::new("hierarchy-redo").small().ghost().label("Redo").disabled(self.hierarchy.busy || book.is_none_or(|b| b.redo.is_empty())).on_click(cx.listener(|this, _, _, cx| this.hierarchy_action(HierarchyAction::Redo, cx))))
            .child(Button::new("hierarchy-preview").small().label("Preview changes").disabled(self.hierarchy.busy).on_click(cx.listener(|this, _, _, cx| this.preview_hierarchy(cx))))
            .child(Button::new("hierarchy-apply").small().label("Apply hierarchy").disabled(self.hierarchy.busy).on_click(cx.listener(|this, _, _, cx| this.apply_hierarchy(cx))))
            .child(Button::new("hierarchy-add").small().ghost().label("Add agent").disabled(self.hierarchy.busy).on_click(cx.listener(|this, _, _, cx| { this.add_hierarchy_agent(); cx.notify(); })))
            .child(Button::new("hierarchy-mode").small().ghost().label(if self.hierarchy.advanced { "Basic mode" } else { "Advanced mode" }).on_click(cx.listener(|this, _, _, cx| { this.hierarchy.advanced = !this.hierarchy.advanced; cx.notify(); })))
            .child(Button::new("hierarchy-zoom-out").small().ghost().label("−").disabled(self.hierarchy.zoom <= 70).on_click(cx.listener(|this, _, _, cx| { this.hierarchy.zoom = this.hierarchy.zoom.saturating_sub(10).max(70); cx.notify(); })))
            .child(Button::new("hierarchy-zoom-in").small().ghost().label("+").disabled(self.hierarchy.zoom >= 140).on_click(cx.listener(|this, _, _, cx| { this.hierarchy.zoom = this.hierarchy.zoom.saturating_add(10).min(140); cx.notify(); })));
        page = page.child(toolbar);

        // Presets.
        let presets = book.map(|b| b.presets.clone()).unwrap_or_default();
        let selected_preset = self.hierarchy.selected_preset.clone();
        let mut preset_card = hcard(cx).child(htitle("Workforce presets"));
        let mut preset_rows = h_flex().gap_2().flex_wrap();
        for preset in &presets {
            let id = preset.id.clone();
            let preset_name = preset.name.clone();
            let is_selected = selected_preset.as_deref() == Some(id.as_str());
            preset_rows = preset_rows.child(
                Button::new(format!("hierarchy-preset-{}", preset.id))
                    .small()
                    .selected(is_selected)
                    .label(preset.name.clone())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.hierarchy.selected_preset = Some(id.clone());
                        this.hierarchy_preset
                            .update(cx, |input, cx| input.set_value(preset_name.clone(), window, cx));
                        cx.notify()
                    })),
            );
        }
        preset_card = preset_card.child(preset_rows);
        if let Some(preset) = presets.iter().find(|p| selected_preset.as_deref() == Some(p.id.as_str())) {
            let use_id = preset.id.clone();
            preset_card = preset_card
                .child(htext(format!("{} — {}", preset.name, preset.description), cx))
                .child(h_flex().gap_2().flex_wrap()
                    .child(Button::new("hierarchy-preset-use").small().label("Use preset").disabled(self.hierarchy.busy).on_click(cx.listener(move |this, _, _, cx| {
                        this.hierarchy_action(HierarchyAction::ResetToPreset { preset_id: use_id.clone() }, cx);
                        this.hierarchy.selected = None;
                    })))
                    .child(Button::new("hierarchy-preset-duplicate").small().ghost().label("Duplicate").disabled(self.hierarchy.busy).on_click(cx.listener(|this, _, window, cx| {
                        let Some(id) = this.hierarchy.selected_preset.clone() else { return; };
                        let Some(book) = this.hierarchy.book.as_ref() else { return; };
                        let base = book.presets.iter().find(|p| p.id == id).map(|p| p.name.clone()).unwrap_or_else(|| "Hierarchy".into());
                        let input = this.hierarchy_preset.read(cx).value().trim().to_string();
                        let name = if input.is_empty() { format!("{base} copy") } else { input };
                        this.hierarchy_action(HierarchyAction::DuplicatePreset { preset_id: id, name }, cx);
                        let _ = window;
                    })))
                    .child(Button::new("hierarchy-preset-delete").small().ghost().label("Delete").disabled(self.hierarchy.busy || presets.len() <= 1).on_click(cx.listener(|this, _, _, cx| {
                        let Some(id) = this.hierarchy.selected_preset.take() else { return; };
                        this.hierarchy_action(HierarchyAction::DeletePreset { preset_id: id }, cx);
                    })))
                    .child(Button::new("hierarchy-preset-copy").small().ghost().label("Copy preset").on_click(cx.listener(|this, _, _, cx| {
                        let Some(id) = this.hierarchy.selected_preset.clone() else { return; };
                        let Some(preset) = this.hierarchy.book.as_ref().and_then(|book| book.presets.iter().find(|p| p.id == id)) else { return; };
                        match serde_json::to_string_pretty(preset) {
                            Ok(text) => {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                                this.hierarchy.notice = Some(format!("Copied preset '{}' to the clipboard. Click Import preset in another profile to add it there.", preset.name));
                                this.hierarchy.error = None;
                            }
                            Err(_) => this.hierarchy.error = Some("The preset could not be copied.".into()),
                        }
                        cx.notify();
                    })))
                );
        }
        preset_card = preset_card.child(htext("Select a preset above; its name appears in the box below. Type a new name to Duplicate or Rename it; Save current stores the draft as a new preset. Copy preset puts it on the clipboard and Import preset adds one copied from another profile.", cx));
        preset_card = preset_card.child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .items_center()
                .child(div().w(px(280.)).child(Input::new(&self.hierarchy_preset)))
                .child(
                    Button::new("hierarchy-preset-save")
                        .small()
                        .label("Save current as preset")
                        .disabled(self.hierarchy.busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let typed = this.hierarchy_preset.read(cx).value().trim().to_string();
                            let name = if typed.is_empty() {
                                "My hierarchy".to_string()
                            } else {
                                typed
                            };
                            let Some(draft) = this.hierarchy.draft.clone() else {
                                return;
                            };
                            this.hierarchy_action(
                                HierarchyAction::SavePreset {
                                    preset_id: None,
                                    name,
                                    draft,
                                },
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("hierarchy-preset-rename")
                        .small()
                        .ghost()
                        .label("Rename selected")
                        .disabled(
                            self.hierarchy.busy || self.hierarchy.selected_preset.is_none(),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            let Some(preset_id) = this.hierarchy.selected_preset.clone() else {
                                return;
                            };
                            let name = this.hierarchy_preset.read(cx).value().trim().to_string();
                            if name.is_empty() {
                                this.hierarchy.error =
                                    Some("Enter a preset name in the text box first.".into());
                                cx.notify();
                                return;
                            }
                            this.hierarchy_action(
                                HierarchyAction::RenamePreset { preset_id, name },
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("hierarchy-preset-import")
                        .small()
                        .ghost()
                        .label("Import preset")
                        .disabled(self.hierarchy.busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let Some(clipboard) = cx.read_from_clipboard() else {
                                this.hierarchy.error = Some("The clipboard is empty. Use Copy preset on a hierarchy preset first.".into());
                                cx.notify();
                                return;
                            };
                            let text = clipboard.into_entries().into_iter().find_map(|entry| match entry {
                                ClipboardEntry::String(string) => Some(string.text),
                                _ => None,
                            });
                            let Some(text) = text else {
                                this.hierarchy.error = Some("The clipboard does not contain text from Copy preset.".into());
                                cx.notify();
                                return;
                            };
                            match serde_json::from_str::<HierarchyPreset>(&text) {
                                Ok(preset) => {
                                    this.hierarchy_action(HierarchyAction::ImportPreset { preset }, cx);
                                }
                                Err(_) => {
                                    this.hierarchy.error = Some("The clipboard does not contain an exported hierarchy preset. Use Copy preset on a hierarchy preset first.".into());
                                    cx.notify();
                                }
                            }
                        })),
                ),
        );
        page = page.child(preset_card);

        // Validation summary.
        if let Some(validation) = &self.hierarchy.validation {
            let mut card = hcard(cx).child(htitle(if validation.ok { "Draft is valid" } else { "Fix these before applying" }));
            for error in &validation.errors {
                card = card.child(div().text_sm().text_color(cx.theme().warning).child(format!("• {error}")));
            }
            for warning in validation.warnings.iter().take(10) {
                card = card.child(htext(format!("• {warning}"), cx));
            }
            if validation.warnings.len() > 10 {
                card = card.child(htext(format!("…and {} more warnings", validation.warnings.len() - 10), cx));
            }
            page = page.child(card);
        }

        // Org chart: tiers with reporting indentation, collapse controls and live state.
        let mut chart = hcard(cx).child(htitle("Organisation chart"));
        let mut ordered: Vec<&WorkforceAgent> = draft.agents.iter().collect();
        ordered.sort_by_key(|a| (a.tier, a.supervisor.clone().unwrap_or_default(), a.name.clone()));
        let hidden = |agent: &WorkforceAgent, agents: &[WorkforceAgent], collapsed: &BTreeSet<String>| -> bool {
            let mut cursor = agent.supervisor.clone();
            while let Some(id) = cursor {
                if collapsed.contains(&id) {
                    return true;
                }
                cursor = agents.iter().find(|a| a.id == id).and_then(|a| a.supervisor.clone());
            }
            false
        };
        for agent in ordered {
            if hidden(agent, &draft.agents, &self.hierarchy.collapsed) {
                continue;
            }
            let depth = agent.tier.saturating_sub(1).min(5) as f32;
            let children = draft.agents.iter().filter(|a| a.supervisor.as_deref() == Some(agent.id.as_str())).count();
            let row_live = live_row(live, &agent.id);
            let supervisor_name = agent.supervisor.as_deref().and_then(|id| draft.agents.iter().find(|a| a.id == id)).map(|a| a.name.clone()).unwrap_or_else(|| "Owner".into());
            let model_text = match (agent.default_model.as_deref(), agent.preferred_model.as_deref()) {
                (Some(model), _) => format!("Default model {model}"),
                (None, Some(preferred)) => format!("Preferred model {preferred} (not available yet)"),
                _ => "No model chosen".into(),
            };
            let is_selected = selected.is_some_and(|id| id == &agent.id);
            let mut card = v_flex()
                .w_full()
                .gap_1()
                .p_3()
                .ml(px(depth * 28.0 * zoom))
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(if is_selected { cx.theme().primary } else { cx.theme().border })
                .bg(theme::semantic_color("card", true))
                .child(
                    h_flex().gap_2().items_center().flex_wrap()
                        .child(htitle(format!("{} · {}", agent.name, agent.role)))
                        .child(div().text_xs().text_color(if agent.enabled { cx.theme().success } else { cx.theme().muted_foreground }).child(if agent.enabled { "Enabled" } else { "Disabled" }))
                        .child(div().text_xs().text_color(row_live.map(|l| status_color(&l.state, cx)).unwrap_or(cx.theme().muted_foreground)).child(row_live.map(|l| l.state.clone()).unwrap_or_else(|| "not loaded".into())))
                        .child(div().flex_1())
                        .child(Button::new(format!("hierarchy-pick-{}", agent.id)).small().ghost().label(if is_selected { "Selected" } else { "Edit" }).on_click(cx.listener({
                            let id = agent.id.clone();
                            move |this, _, window, cx| {
                                this.hierarchy.selected = Some(id.clone());
                                this.hierarchy.field = EditField::Name;
                                this.sync_hierarchy_input(window, cx);
                                cx.notify();
                            }
                        })))
                )
                .child(htext(format!("Reports to {supervisor_name} · Tier {}", agent.tier), cx))
                .child(htext(format!("Provider {} · {} · Current model {} · Effort {}", agent.provider_agent.as_deref().unwrap_or("not chosen"), model_text, agent.current_model.as_deref().unwrap_or("not chosen"), agent.default_effort.as_deref().unwrap_or("default")), cx))
                .child(htext(format!("Switch policy {} · Adaptive reasoning {} · {}", match agent.switching { SwitchPolicy::Disabled => "Disabled", SwitchPolicy::Manual => "Manual", SwitchPolicy::Approval => "Approval", SwitchPolicy::Automatic => "Automatic" }, if agent.adaptive_reasoning { "on" } else { "off" }, agent.responsibilities.join("; ")), cx));
            if let Some(row) = row_live {
                if let Some(task) = &row.current_task {
                    card = card.child(htext(format!("Current task: {task}"), cx));
                }
                if row.model_switch_pending || row.queued {
                    card = card.child(htext(format!("{}{}", if row.queued { "Message queued. " } else { "" }, if row.model_switch_pending { "Model change awaiting review." } else { "" }), cx));
                }
            }
            if children > 0 {
                let id = agent.id.clone();
                let collapsed = self.hierarchy.collapsed.contains(&id);
                card = card.child(Button::new(format!("hierarchy-collapse-{}", agent.id)).small().ghost().label(if collapsed { format!("Expand {children} reports") } else { format!("Collapse {children} reports") }).on_click(cx.listener(move |this, _, _, cx| {
                    if this.hierarchy.collapsed.contains(&id) { this.hierarchy.collapsed.remove(&id); } else { this.hierarchy.collapsed.insert(id.clone()); }
                    cx.notify();
                })));
            }
            chart = chart.child(card);
        }
        // Execution backends are providers, not roles. The catalog tells the
        // owner which backends are currently signed in and available.
        let backend_providers: BTreeSet<String> = self
            .hierarchy
            .registry
            .as_ref()
            .map(|registry| {
                registry
                    .models
                    .iter()
                    .filter(|model| {
                        model.state != vibex_desktop_runtime::compatibility::Verification::Unavailable
                    })
                    .map(|model| model.option.selection.agent_id.as_str().to_owned())
                    .collect()
            })
            .unwrap_or_default();
        let backend_text = if backend_providers.is_empty() {
            "No execution backend catalog is available yet.".to_string()
        } else {
            backend_providers.into_iter().collect::<Vec<_>>().join(" · ")
        };
        page = page.child(
            hcard(cx)
                .child(htitle("Execution backends"))
                .child(htext("Agents are logical roles. Codex and DeepSeek Harness are execution backends below them; a role's provider and model are only where its work runs. Only models and reasoning levels reported by the signed-in backend are offered.", cx))
                .child(htext(format!("Available now: {backend_text}"), cx)),
        );
        // Model guide: the organised list of which model is which. It is built
        // from the live catalog (never from assumptions about a name) and from
        // the current draft's role assignments, so the owner can see at a
        // glance what each model is called, where it runs, what it reports
        // about itself and which roles are configured to use it.
        if let Some(registry) = self.hierarchy.registry.as_ref() {
            let mut providers: std::collections::BTreeMap<String, std::collections::BTreeMap<String, ModelGuideRow>> =
                std::collections::BTreeMap::new();
            for model in &registry.models {
                let provider = model.option.agent_label.clone();
                let model_id = model
                    .option
                    .selection
                    .model_id()
                    .unwrap_or("(provider default)")
                    .to_owned();
                let row = providers
                    .entry(provider)
                    .or_default()
                    .entry(model_id)
                    .or_insert_with(|| ModelGuideRow {
                        label: model.option.model_label.clone(),
                        context: model.context,
                        vision: model.vision,
                        efforts: model.option.reasoning_efforts.iter().map(|effort| effort.value.clone()).collect(),
                        available: model.state != vibex_desktop_runtime::compatibility::Verification::Unavailable,
                        roles: Vec::new(),
                    });
                row.available |= model.state != vibex_desktop_runtime::compatibility::Verification::Unavailable;
            }
            {
                for agent in draft.agents.iter().filter(|agent| agent.enabled) {
                    let Some(provider) = agent.provider_agent.as_deref() else { continue; };
                    let Some(models) = providers.get_mut(provider) else { continue; };
                    let primary = agent
                        .default_model
                        .as_deref()
                        .or(agent.preferred_model.as_deref())
                        .or(agent.current_model.as_deref());
                    if let Some(model_id) = primary
                        && let Some(row) = models.get_mut(model_id)
                    {
                        let effort = agent.default_effort.as_deref().or(agent.current_effort.as_deref()).unwrap_or("model default");
                        row.roles.push(format!("{} ({})", agent.name, effort));
                    }
                    for alternative in &agent.allowed_alternatives {
                        if Some(alternative.as_str()) == primary {
                            continue;
                        }
                        if let Some(row) = models.get_mut(alternative) {
                            row.roles.push(format!("{} (allowed alternative)", agent.name));
                        }
                    }
                }
            }
            let mut guide = hcard(cx)
                .child(htitle("Model guide"))
                .child(htext("Every model the signed-in backends report, grouped by backend. Roles lists the configured agents that use each model and their reasoning level. Capabilities appear only when the catalog reports them; a model name is never a role or an authority.", cx));
            for (provider, models) in &providers {
                guide = guide.child(htext(format!("{provider} · {} model(s)", models.len()), cx));
                for (model_id, row) in models {
                    let mut detail = Vec::new();
                    if let Some(context) = row.context {
                        detail.push(format!("{context} context tokens"));
                    }
                    if row.vision == Some(true) {
                        detail.push("vision".to_string());
                    }
                    if !row.efforts.is_empty() {
                        detail.push(format!("reasoning: {}", row.efforts.join(", ")));
                    }
                    if !row.available {
                        detail.push("not available right now".to_string());
                    }
                    let roles = if row.roles.is_empty() {
                        "Unassigned in this workforce".to_string()
                    } else {
                        row.roles.join(" · ")
                    };
                    guide = guide.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(cx.theme().border.opacity(0.25))
                            .child(div().text_xs().font_semibold().child(format!("{} — {}", row.label, model_id)))
                            .child(div().text_xs().child(roles))
                            .when(!detail.is_empty(), |this| {
                                this.child(div().text_xs().text_color(cx.theme().muted_foreground).child(detail.join(" · ")))
                            }),
                    );
                }
            }
            page = page.child(guide);
        }
        // Selected agent editor is placed above the organisation chart so the
        // controls open right below the toolbar instead of after five cards.
        if let Some(agent) = selected.and_then(|id| draft.agents.iter().find(|a| &a.id == id)) {
            let mut editor = hcard(cx).child(htitle(format!("Configure {} · {}", agent.name, agent.id)));
            editor = editor.child(
                h_flex().gap_2().flex_wrap().items_center()
                    .child(htext("Edit field:", cx))
                    .child(Button::new("hierarchy-field-name").small().selected(self.hierarchy.field == EditField::Name).label("Name").on_click(cx.listener(|this, _, window, cx| { this.hierarchy.field = EditField::Name; this.sync_hierarchy_input(window, cx); cx.notify(); })))
                    .child(Button::new("hierarchy-field-role").small().selected(self.hierarchy.field == EditField::Role).label("Role").on_click(cx.listener(|this, _, window, cx| { this.hierarchy.field = EditField::Role; this.sync_hierarchy_input(window, cx); cx.notify(); })))
                    .child(Button::new("hierarchy-field-resp").small().selected(self.hierarchy.field == EditField::Responsibilities).label("Responsibilities").on_click(cx.listener(|this, _, window, cx| { this.hierarchy.field = EditField::Responsibilities; this.sync_hierarchy_input(window, cx); cx.notify(); })))
                    .child(Button::new("hierarchy-field-workspace").small().selected(self.hierarchy.field == EditField::Workspace).label("Workspace").on_click(cx.listener(|this, _, window, cx| { this.hierarchy.field = EditField::Workspace; this.sync_hierarchy_input(window, cx); cx.notify(); }))),
            )
            .child(Textarea::new(&self.hierarchy_input))
            .child(
                h_flex().gap_2().flex_wrap()
                    .child(Button::new("hierarchy-set-field").small().label("Set field").on_click(cx.listener(|this, _, _, cx| {
                        let value = this.hierarchy_input.read(cx).value().trim().to_string();
                        let field = this.hierarchy.field;
                        this.with_selected_agent(|agent| match field {
                            EditField::Name => agent.name = value,
                            EditField::Role => agent.role = value,
                            EditField::Responsibilities => agent.responsibilities = value.split(';').map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned).collect(),
                            EditField::Workspace => agent.workspace = (!value.is_empty()).then_some(value),
                        });
                        cx.notify();
                    })))
                    .child(Button::new("hierarchy-toggle-enabled").small().ghost().label(if agent.enabled { "Disable agent" } else { "Enable agent" }).on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.enabled = !a.enabled); cx.notify(); })))
                    .child(Button::new("hierarchy-toggle-adaptive").small().ghost().label(if agent.adaptive_reasoning { "Adaptive reasoning: on" } else { "Adaptive reasoning: off" }).on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.adaptive_reasoning = !a.adaptive_reasoning); cx.notify(); })))
                    .child(Button::new("hierarchy-duplicate").small().ghost().label("Duplicate agent").on_click(cx.listener(|this, _, _, cx| {
                        let Some(selected) = this.hierarchy.selected.clone() else { return; };
                        let Some(draft) = &mut this.hierarchy.draft else { return; };
                        let Some(source) = draft.agents.iter().find(|a| a.id == selected).cloned() else { return; };
                        let mut n = draft.agents.len() + 1;
                        let id = loop { let c = format!("agent-{n}"); if !draft.agents.iter().any(|a| a.id == c) { break c; } n += 1; };
                        let mut copy = source; copy.id = id.clone(); copy.name = format!("{} copy", copy.name); copy.session_id = None; copy.performance = Default::default();
                        draft.agents.push(copy); this.hierarchy.selected = Some(id);
                        cx.notify();
                    })))
                    .child(Button::new("hierarchy-remove").small().ghost().label("Remove agent").disabled(self.hierarchy.busy).on_click(cx.listener(|this, _, _, cx| {
                        let Some(selected) = this.hierarchy.selected.clone() else { return; };
                        if let Some(draft) = &mut this.hierarchy.draft { draft.agents.retain(|a| a.id != selected); }
                        this.hierarchy.selected = None;
                        this.hierarchy.notice = Some("Agent removed from the draft. Apply will reject removing an essential role.".into());
                        cx.notify();
                    }))),
            );

            // Chat binding sits at the top of the editor: linking a chat is the
            // first setup step for a role, and it must not need scrolling past
            // the model, effort and alternative-model controls.
            let mut chat_row = h_flex().gap_1().flex_wrap().child(htext("Linked chat:", cx));
            chat_row = chat_row.child(Button::new("hierarchy-unlink").small().selected(agent.session_id.is_none()).label("None").on_click(cx.listener(|this, _, _, cx| { let Some(id) = this.hierarchy.selected.clone() else { return; }; let Some(runtime) = this.local_authority() else { return; }; match runtime.vibex_use().hierarchy_action(HierarchyAction::BindSession { agent_id: id, session_id: None }) { Ok(book) => { this_set_draft(&mut this.hierarchy, &book); this.hierarchy.notice = Some("Chat unlinked.".into()); } Err(e) => this.hierarchy.error = Some(e.message) } cx.notify(); })));
            for s in self.sessions.iter().chain(self.delegated_sessions.values()) {
                if s.transport != vibex_core::SessionTransport::Acp || s.deleted_at_ms.is_some() || s.archived_at_ms.is_some() { continue; }
                if let Some(provider) = agent.provider_agent.as_deref() && provider != s.agent_id.as_str() { continue; }
                let chosen = agent.session_id.as_ref() == Some(&s.id);
                let sid = s.id.clone();
                let label = format!("{} · {}", s.agent_id, s.title);
                chat_row = chat_row.child(Button::new(format!("hierarchy-chat-{}", s.id)).small().selected(chosen).label(label).on_click(cx.listener(move |this, _, _, cx| { let Some(id) = this.hierarchy.selected.clone() else { return; }; let Some(runtime) = this.local_authority() else { return; }; match runtime.vibex_use().hierarchy_action(HierarchyAction::BindSession { agent_id: id, session_id: Some(sid.clone()) }) { Ok(book) => { this_set_draft(&mut this.hierarchy, &book); this.hierarchy.notice = Some("Chat linked to this agent.".into()); } Err(e) => this.hierarchy.error = Some(e.message) } cx.notify(); })));
            }
            editor = editor.child(chat_row);

            // Role kind and switching policy.
            let mut role_row = h_flex().gap_1().flex_wrap().child(htext("Role kind:", cx));
            for (label, kind) in [("Chief Orchestrator", RoleKind::ChiefOrchestrator), ("Technical Advisor", RoleKind::ChiefTechnicalAdvisor), ("Chief Orchestrator & Technical Advisor", RoleKind::ChiefOrchestratorAndAdvisor), ("Manager", RoleKind::Manager), ("Specialist", RoleKind::Specialist), ("Custom", RoleKind::Custom)] {
                role_row = role_row.child(Button::new(format!("hierarchy-kind-{kind:?}")).small().selected(agent.role_kind == kind).label(label).on_click(cx.listener(move |this, _, _, cx| { this.with_selected_agent(|a| a.role_kind = kind); cx.notify(); })));
            }
            editor = editor.child(role_row);
            let mut switch_row = h_flex().gap_1().flex_wrap().child(htext("Model switching:", cx));
            for (label, policy) in [("Manual", SwitchPolicy::Manual), ("Approval", SwitchPolicy::Approval), ("Automatic", SwitchPolicy::Automatic)] {
                switch_row = switch_row.child(Button::new(format!("hierarchy-switch-{policy:?}")).small().selected(agent.switching == policy).label(label).on_click(cx.listener(move |this, _, _, cx| { this.with_selected_agent(|a| { a.switching = policy; a.approval_required = policy != SwitchPolicy::Automatic; }); cx.notify(); })));
            }
            editor = editor.child(switch_row);
            editor = editor.child(htext("Manual: only you change the model or reasoning level. Approval: the system may recommend a change and must get your approval. Automatic: the system may change reasoning and allowed models inside the range and limits below; every automatic model switch records its reason.", cx));

            // Supervisor / tier controls.
            let mut boss_row = h_flex().gap_1().flex_wrap().child(htext("Reports to:", cx));
            let none_selected = agent.supervisor.is_none();
            boss_row = boss_row.child(Button::new("hierarchy-boss-none").small().selected(none_selected).label("Owner (independent)").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.supervisor = None); cx.notify(); })));
            for other in draft.agents.iter().filter(|a| a.id != agent.id) {
                let other_id = other.id.clone();
                let other_tier = other.tier;
                let other_name = other.name.clone();
                let chosen = agent.supervisor.as_deref() == Some(other.id.as_str());
                boss_row = boss_row.child(Button::new(format!("hierarchy-boss-{}", other.id)).small().selected(chosen).label(other_name).on_click(cx.listener(move |this, _, _, cx| { let tier = (other_tier + 1).min(6); this.with_selected_agent(|a| { a.supervisor = Some(other_id.clone()); a.tier = tier; }); cx.notify(); })));
            }
            editor = editor.child(boss_row);
            let mut tier_row = h_flex().gap_1().flex_wrap().child(htext("Tier:", cx));
            for tier in 1..=4u8 {
                tier_row = tier_row.child(Button::new(format!("hierarchy-tier-{tier}")).small().selected(agent.tier == tier).label(format!("Tier {tier}")).on_click(cx.listener(move |this, _, _, cx| { this.with_selected_agent(|a| a.tier = tier); cx.notify(); })));
            }
            editor = editor.child(tier_row);

            // Provider and model pickers from the real catalog.
            let registry = self.hierarchy.registry.as_ref();
            let providers: BTreeSet<String> = registry
                .map(|reg| reg.models.iter().filter(|m| m.state != vibex_desktop_runtime::compatibility::Verification::Unavailable).filter_map(|m| Some(m.option.selection.agent_id.as_str().to_owned())).collect())
                .unwrap_or_default();
            let mut provider_row = h_flex().gap_1().flex_wrap().child(htext("Provider:", cx));
            for provider in providers {
                let chosen = agent.provider_agent.as_deref() == Some(provider.as_str());
                let provider_id = provider.clone();
                provider_row = provider_row.child(Button::new(format!("hierarchy-provider-{provider}")).small().selected(chosen).label(provider).on_click(cx.listener(move |this, _, _, cx| { let p = provider_id.clone(); this.with_selected_agent(|a| { if a.provider_agent.as_deref() != Some(p.as_str()) { a.provider_agent = Some(p.clone()); a.default_model = None; a.current_model = None; a.preferred_model = None; a.default_effort = None; a.current_effort = None; a.allowed_alternatives.clear(); } }); cx.notify(); })));
            }
            editor = editor.child(provider_row);
            if let Some(reg) = registry {
                let Some(provider) = agent.provider_agent.as_deref() else {
                    editor = editor.child(htext("Choose a provider to see its verified models.", cx));
                    return finish_hierarchy_page(page.child(editor).child(chart), cx);
                };
                let options: Vec<_> = reg.models.iter().filter(|m| m.state != vibex_desktop_runtime::compatibility::Verification::Unavailable && m.option.selection.agent_id.as_str() == provider).collect();
                let mut model_row = h_flex().gap_1().flex_wrap().child(htext("Default model:", cx));
                for m in &options {
                    let Some(model_id) = m.option.selection.model_id().map(str::to_owned) else { continue; };
                    let chosen = agent.default_model.as_deref() == Some(model_id.as_str()) || (agent.default_model.is_none() && agent.preferred_model.as_deref() == Some(model_id.as_str()));
                    let model_label = m.option.model_label.clone();
                    let model_for_click = model_id.clone();
                    model_row = model_row.child(Button::new(format!("hierarchy-model-{model_id}")).small().selected(chosen).label(model_label).on_click(cx.listener(move |this, _, _, cx| { let mid = model_for_click.clone(); this.with_selected_agent(|a| { a.default_model = Some(mid.clone()); a.preferred_model = Some(mid.clone()); a.current_model = Some(mid.clone()); a.default_effort = None; a.current_effort = None; a.allowed_alternatives.clear(); }); cx.notify(); })));
                }
                editor = editor.child(model_row);
                let current_option = agent.default_model.as_deref().or(agent.preferred_model.as_deref()).and_then(|target| options.iter().find(|m| m.option.selection.model_id() == Some(target) || m.option.model_label.eq_ignore_ascii_case(target)));
                if let Some(m) = current_option {
                    let mut effort_row = h_flex().gap_1().flex_wrap().child(htext("Default reasoning:", cx));
                    effort_row = effort_row.child(Button::new("hierarchy-effort-default").small().selected(agent.default_effort.is_none()).label("Model default").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| { a.default_effort = None; a.current_effort = None; }); cx.notify(); })));
                    for effort in &m.option.reasoning_efforts {
                        let value = effort.value.clone();
                        let chosen = agent.default_effort.as_deref() == Some(value.as_str());
                        let label = effort.label.clone().unwrap_or_else(|| value.clone());
                        effort_row = effort_row.child(Button::new(format!("hierarchy-effort-{}", value)).small().selected(chosen).label(label).on_click(cx.listener(move |this, _, _, cx| { let v = value.clone(); this.with_selected_agent(|a| { a.default_effort = Some(v.clone()); a.current_effort = Some(v); }); cx.notify(); })));
                    }
                    editor = editor.child(effort_row);
                    let range_levels: Vec<(String, String)> = m
                        .option
                        .reasoning_efforts
                        .iter()
                        .filter(|effort| matches!(effort.value.as_str(), "low" | "medium" | "high" | "xhigh" | "max"))
                        .map(|effort| (effort.value.clone(), effort.label.clone().unwrap_or_else(|| effort.value.clone())))
                        .collect();
                    let mut range_row = h_flex().gap_1().flex_wrap().items_center().child(htext("Automatic reasoning range — from:", cx));
                    range_row = range_row.child(Button::new("hierarchy-effort-min-default").small().selected(agent.effort_min.is_none()).label("Provider minimum").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.effort_min = None); cx.notify(); })));
                    for (value, label) in &range_levels {
                        let value = value.clone();
                        let label = label.clone();
                        let chosen = agent.effort_min.as_deref() == Some(value.as_str());
                        range_row = range_row.child(Button::new(format!("hierarchy-effort-min-{value}")).small().selected(chosen).label(label).on_click(cx.listener(move |this, _, _, cx| { let v = value.clone(); this.with_selected_agent(|a| a.effort_min = Some(v)); cx.notify(); })));
                    }
                    editor = editor.child(range_row);
                    let mut range_row = h_flex().gap_1().flex_wrap().items_center().child(htext("to:", cx));
                    range_row = range_row.child(Button::new("hierarchy-effort-max-default").small().selected(agent.effort_max.is_none()).label("Provider maximum").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.effort_max = None); cx.notify(); })));
                    for (value, label) in &range_levels {
                        let value = value.clone();
                        let label = label.clone();
                        let chosen = agent.effort_max.as_deref() == Some(value.as_str());
                        range_row = range_row.child(Button::new(format!("hierarchy-effort-max-{value}")).small().selected(chosen).label(label).on_click(cx.listener(move |this, _, _, cx| { let v = value.clone(); this.with_selected_agent(|a| a.effort_max = Some(v)); cx.notify(); })));
                    }
                    editor = editor.child(range_row);
                    let mut alt_row = h_flex().gap_1().flex_wrap().child(htext("Allowed alternatives:", cx));
                    for m in &options {
                        let Some(model_id) = m.option.selection.model_id().map(str::to_owned) else { continue; };
                        if agent.default_model.as_deref() == Some(model_id.as_str()) { continue; }
                        let chosen = agent.allowed_alternatives.contains(&model_id);
                        let model_label = m.option.model_label.clone();
                        let value = model_id.clone();
                        alt_row = alt_row.child(Button::new(format!("hierarchy-alt-{model_id}")).small().selected(chosen).label(model_label).on_click(cx.listener(move |this, _, _, cx| { let v = value.clone(); this.with_selected_agent(|a| { if a.allowed_alternatives.contains(&v) { a.allowed_alternatives.retain(|x| x != &v); } else if a.allowed_alternatives.len() < 12 { a.allowed_alternatives.push(v); } }); cx.notify(); })));
                    }
                    editor = editor.child(alt_row);
                }
            }

            if self.hierarchy.advanced {
                editor = editor.child(htext("Advanced permissions and limits", cx));
                let mut perm_row = h_flex().gap_1().flex_wrap();
                for (label, on, key) in [
                    ("Can delegate", agent.permissions.can_delegate, "delegate"),
                    ("Can edit files", agent.permissions.can_edit_files, "edit"),
                    ("Can run commands", agent.permissions.can_run_commands, "commands"),
                    ("Can use network", agent.permissions.can_use_network, "network"),
                ] {
                    let value = on;
                    perm_row = perm_row.child(Button::new(format!("hierarchy-perm-{key}")).small().selected(on).label(label).on_click(cx.listener(move |this, _, _, cx| { let key = key; this.with_selected_agent(|a| match key { "delegate" => a.permissions.can_delegate = !value, "edit" => a.permissions.can_edit_files = !value, "commands" => a.permissions.can_run_commands = !value, _ => a.permissions.can_use_network = !value }); cx.notify(); })));
                }
                editor = editor.child(perm_row);
                let mut limit_row = h_flex().gap_2().flex_wrap().items_center();
                limit_row = limit_row.child(htext(format!("Task limit {}", agent.limits.max_concurrent_tasks), cx))
                    .child(Button::new("hierarchy-task-minus").small().ghost().label("−").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.limits.max_concurrent_tasks = a.limits.max_concurrent_tasks.saturating_sub(1).max(1)); cx.notify(); })))
                    .child(Button::new("hierarchy-task-plus").small().ghost().label("+").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.limits.max_concurrent_tasks = (a.limits.max_concurrent_tasks + 1).min(16)); cx.notify(); })))
                    .child(htext(format!("Switches/task {}", agent.limits.max_switches_per_task), cx))
                    .child(Button::new("hierarchy-switches-minus").small().ghost().label("−").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.limits.max_switches_per_task = a.limits.max_switches_per_task.saturating_sub(1)); cx.notify(); })))
                    .child(Button::new("hierarchy-switches-plus").small().ghost().label("+").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.limits.max_switches_per_task = (a.limits.max_switches_per_task + 1).min(8)); cx.notify(); })))
                    .child(htext(format!("Cooldown {} min", agent.limits.cooldown_minutes), cx))
                    .child(Button::new("hierarchy-cooldown-cycle").small().ghost().label("Change").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.limits.cooldown_minutes = match a.limits.cooldown_minutes { 0 => 5, 5 => 10, 10 => 30, 30 => 60, _ => 0 }); cx.notify(); })));
                editor = editor.child(limit_row);
                let mut fallback_row = h_flex().gap_1().flex_wrap().child(htext("If a model is unavailable:", cx));
                for (label, action) in [("Pause", FallbackAction::Pause), ("Ask the owner", FallbackAction::AskUser), ("Use next allowed model", FallbackAction::NextAllowedModel)] {
                    fallback_row = fallback_row.child(Button::new(format!("hierarchy-fallback-{action:?}")).small().selected(agent.fallback.on_unavailable == action).label(label).on_click(cx.listener(move |this, _, _, cx| { this.with_selected_agent(|a| a.fallback.on_unavailable = action); cx.notify(); })));
                }
                editor = editor.child(fallback_row);
                let mut depth_row = h_flex().gap_2().flex_wrap().items_center();
                depth_row = depth_row
                    .child(htext(format!("Max delegation depth {}", agent.permissions.max_child_depth), cx))
                    .child(Button::new("hierarchy-depth-minus").small().ghost().label("−").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.permissions.max_child_depth = a.permissions.max_child_depth.saturating_sub(1)); cx.notify(); })))
                    .child(Button::new("hierarchy-depth-plus").small().ghost().label("+").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.permissions.max_child_depth = (a.permissions.max_child_depth + 1).min(6)); cx.notify(); })))
                    .child(htext(format!("Agent concurrency cap {}", agent.permissions.max_concurrent), cx))
                    .child(Button::new("hierarchy-maxconc-minus").small().ghost().label("−").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.permissions.max_concurrent = a.permissions.max_concurrent.saturating_sub(1).max(1)); cx.notify(); })))
                    .child(Button::new("hierarchy-maxconc-plus").small().ghost().label("+").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.permissions.max_concurrent = (a.permissions.max_concurrent + 1).min(16)); cx.notify(); })));
                editor = editor.child(depth_row);
                let mut token_row = h_flex().gap_2().flex_wrap().items_center();
                token_row = token_row
                    .child(htext(format!("Daily token budget: {}", token_budget_label(agent.limits.daily_tokens)), cx))
                    .child(Button::new("hierarchy-daily-tokens").small().ghost().label("Change").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.limits.daily_tokens = next_token_budget(a.limits.daily_tokens)); cx.notify(); })))
                    .child(htext(format!("Monthly token budget: {}", token_budget_label(agent.limits.monthly_tokens)), cx))
                    .child(Button::new("hierarchy-monthly-tokens").small().ghost().label("Change").on_click(cx.listener(|this, _, _, cx| { this.with_selected_agent(|a| a.limits.monthly_tokens = next_token_budget(a.limits.monthly_tokens)); cx.notify(); })));
                editor = editor.child(token_row);
            }
            page = page.child(editor);
        }
        if self.hierarchy.advanced {
            let mut limits = hcard(cx).child(htitle("Workforce limits"));
            limits = limits.child(htext("Limits apply when a linked agent delegates work. They are saved with Apply hierarchy and checked against reported usage.", cx));
            let settings = &draft.settings;
            let mut concurrency_row = h_flex().gap_2().flex_wrap().items_center();
            concurrency_row = concurrency_row
                .child(htext(format!("Max concurrent agents {}", settings.max_concurrent_agents), cx))
                .child(Button::new("hierarchy-workers-minus").small().ghost().label("−").on_click(cx.listener(|this, _, _, cx| { if let Some(draft) = &mut this.hierarchy.draft { draft.settings.max_concurrent_agents = draft.settings.max_concurrent_agents.saturating_sub(1).max(1); } cx.notify(); })))
                .child(Button::new("hierarchy-workers-plus").small().ghost().label("+").on_click(cx.listener(|this, _, _, cx| { if let Some(draft) = &mut this.hierarchy.draft { draft.settings.max_concurrent_agents = (draft.settings.max_concurrent_agents + 1).min(64); } cx.notify(); })))
                .child(htext(format!("Daily token budget: {}", token_budget_label(settings.daily_token_budget)), cx))
                .child(Button::new("hierarchy-workforce-daily").small().ghost().label("Change").on_click(cx.listener(|this, _, _, cx| { if let Some(draft) = &mut this.hierarchy.draft { draft.settings.daily_token_budget = next_token_budget(draft.settings.daily_token_budget); } cx.notify(); })))
                .child(htext(format!("Monthly token budget: {}", token_budget_label(settings.monthly_token_budget)), cx))
                .child(Button::new("hierarchy-workforce-monthly").small().ghost().label("Change").on_click(cx.listener(|this, _, _, cx| { if let Some(draft) = &mut this.hierarchy.draft { draft.settings.monthly_token_budget = next_token_budget(draft.settings.monthly_token_budget); } cx.notify(); })));
            limits = limits.child(concurrency_row);
            let providers: BTreeSet<String> = self
                .hierarchy
                .registry
                .as_ref()
                .map(|registry| {
                    registry
                        .models
                        .iter()
                        .filter(|m| m.state != vibex_desktop_runtime::compatibility::Verification::Unavailable)
                        .map(|m| m.option.selection.agent_id.as_str().to_owned())
                        .collect()
                })
                .unwrap_or_default();
            let mut provider_row = h_flex().gap_2().flex_wrap().items_center().child(htext("Provider concurrency:", cx));
            let mut has_providers = false;
            for provider in providers {
                has_providers = true;
                let current = draft.settings.provider_concurrency.get(&provider).copied();
                let label = format!("{provider}: {}", provider_limit_label(current));
                let provider_for_click = provider.clone();
                provider_row = provider_row
                    .child(htext(label, cx))
                    .child(Button::new(format!("hierarchy-provider-cap-{provider}")).small().ghost().label("Change").on_click(cx.listener(move |this, _, _, cx| {
                        let provider = provider_for_click.clone();
                        if let Some(draft) = &mut this.hierarchy.draft {
                            let current = draft.settings.provider_concurrency.get(&provider).copied();
                            match next_provider_limit(current) {
                                Some(value) => { draft.settings.provider_concurrency.insert(provider, value); }
                                None => { draft.settings.provider_concurrency.remove(&provider); }
                            }
                        }
                        cx.notify();
                    })));
            }
            if has_providers {
                limits = limits.child(provider_row);
            }
            page = page.child(limits);
        }
        // Audit entries sit between the editor and the chart so the selected
        // agent is configured first and recent delegation decisions are easy
        // to reach without scrolling through five agent cards.
        if !self.hierarchy.audit.is_empty() {
            let mut card = hcard(cx).child(htitle("Recent delegation audit"));
            for entry in &self.hierarchy.audit {
                card = card.child(htext(format!("{} · {}", entry.kind, entry.detail), cx));
            }
            page = page.child(card);
        }
        // The chart follows the editor so the selected agent is configured first.
        page = page.child(chart);
        finish_hierarchy_page(page, cx)
    }
}

fn this_set_draft(panel: &mut HierarchyPanel, book: &WorkforceBook) {
    panel.draft = Some(WorkforceDraft {
        agents: book.agents.clone(),
        settings: book.settings.clone(),
        label: Some(book.active_name.clone()),
    });
    panel.book = Some(book.clone());
}

fn finish_hierarchy_page(page: impl IntoElement, _cx: &App) -> AnyElement {
    v_flex()
        .id("agent-hierarchy")
        .size_full()
        .min_h_0()
        .overflow_y_scroll()
        .px_5()
        .py_4()
        .items_center()
        .child(page)
        .into_any_element()
}
