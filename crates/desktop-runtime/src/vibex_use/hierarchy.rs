//! Persistent, owner-controlled workforce hierarchy for Cryosphere.
//!
//! Logical agents are stored separately from model selections and chats: a
//! model or provider change never renames an agent, moves it in the hierarchy
//! or widens its permissions. Every mutation is a durable, revisioned
//! transaction with undo/redo and an audit trail. Agent-facing tools cannot
//! reach these operations; the owner's desktop page is the only entry point.
use super::*;
use super::adaptive::{self, Mode, Policy};
use chrono::{Datelike, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use vibex_core::{
    MessageProvenance, RuntimeModelSelection, RuntimeOptionAvailability,
    RuntimeSelectionInteraction, SessionRuntimeOption, SessionRuntimeOptionCatalog,
    SessionRuntimeSelection, SessionRuntimeSelectionStatus,
    SetDesiredAgentSessionRuntimeRequest, TimelinePayload, TimelinePayloadDepth, VibexError,
    VibexResult, VibexSessionId, unix_timestamp_ms,
};

pub const AGENT_LIMIT: usize = 64;
pub const PRESET_LIMIT: usize = 32;
pub const HISTORY_LIMIT: usize = 120;
pub const UNDO_LIMIT: usize = 20;
const TABLE: &str = "cryosphere_workforce_v1";

fn unavailable() -> VibexError {
    VibexError::conflict(
        "hierarchy_unavailable",
        "The agent hierarchy could not be read or saved. Try again.",
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleKind {
    ChiefOrchestrator,
    ChiefTechnicalAdvisor,
    ChiefOrchestratorAndAdvisor,
    Manager,
    #[default]
    Specialist,
    Custom,
}

impl RoleKind {
    fn has_orchestrator_authority(self) -> bool {
        matches!(
            self,
            Self::ChiefOrchestrator | Self::ChiefOrchestratorAndAdvisor
        )
    }

    fn covers_technical_advisory(self) -> bool {
        matches!(
            self,
            Self::ChiefTechnicalAdvisor | Self::ChiefOrchestratorAndAdvisor
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchPolicy {
    Disabled,
    Manual,
    #[default]
    Approval,
    Automatic,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackAction {
    Pause,
    #[default]
    AskUser,
    NextAllowedModel,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentPermissions {
    pub can_delegate: bool,
    pub can_edit_files: bool,
    pub can_run_commands: bool,
    pub can_use_network: bool,
    pub max_child_depth: u8,
    pub max_concurrent: u8,
}
impl Default for AgentPermissions {
    fn default() -> Self {
        Self {
            can_delegate: false,
            can_edit_files: false,
            can_run_commands: false,
            can_use_network: false,
            max_child_depth: 1,
            max_concurrent: 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentLimits {
    pub max_concurrent_tasks: u8,
    pub max_switches_per_task: u8,
    pub cooldown_minutes: u16,
    pub daily_tokens: Option<u64>,
    pub monthly_tokens: Option<u64>,
}
impl Default for AgentLimits {
    fn default() -> Self {
        Self {
            max_concurrent_tasks: 2,
            max_switches_per_task: 2,
            cooldown_minutes: 10,
            daily_tokens: None,
            monthly_tokens: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FallbackPolicy {
    pub on_unavailable: FallbackAction,
    pub fallback_models: Vec<String>,
}
impl Default for FallbackPolicy {
    fn default() -> Self {
        Self {
            on_unavailable: FallbackAction::AskUser,
            fallback_models: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Performance {
    pub completed: u32,
    pub failed: u32,
    pub model_switches: u32,
    pub reasoning_adjustments: u32,
}

/// A logical worker. Provider/model/effort fields are preferences or resolved
/// runtime values; they never replace the agent's identity or authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkforceAgent {
    pub id: String,
    pub name: String,
    pub role: String,
    pub role_kind: RoleKind,
    pub tier: u8,
    pub supervisor: Option<String>,
    pub enabled: bool,
    pub responsibilities: Vec<String>,
    pub provider_agent: Option<String>,
    /// The model name the owner asked for. It is matched exactly (case
    /// insensitive) against runtime model ids or labels; never guessed.
    pub preferred_model: Option<String>,
    /// The resolved runtime model id. `None` means the agent cannot run tasks
    /// until the owner selects a model that the connected provider exposes.
    pub default_model: Option<String>,
    pub current_model: Option<String>,
    pub default_effort: Option<String>,
    pub current_effort: Option<String>,
    /// Lowest reasoning level automatic switching may choose. `None` means the
    /// provider catalog's lowest rankable level. The level names are the
    /// provider's own (never assumed to be identical across providers).
    pub effort_min: Option<String>,
    /// Highest reasoning level automatic switching may choose. `None` means the
    /// provider catalog's highest rankable level.
    pub effort_max: Option<String>,
    pub adaptive_reasoning: bool,
    pub allowed_alternatives: Vec<String>,
    pub switching: SwitchPolicy,
    pub approval_required: bool,
    pub permissions: AgentPermissions,
    pub workspace: Option<String>,
    pub limits: AgentLimits,
    pub fallback: FallbackPolicy,
    pub session_id: Option<VibexSessionId>,
    pub performance: Performance,
    pub recent_tasks: Vec<String>,
}
impl Default for WorkforceAgent {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            role: String::new(),
            role_kind: RoleKind::Specialist,
            tier: 3,
            supervisor: None,
            enabled: true,
            responsibilities: Vec::new(),
            provider_agent: None,
            preferred_model: None,
            default_model: None,
            current_model: None,
            default_effort: None,
            current_effort: None,
            effort_min: None,
            effort_max: None,
            adaptive_reasoning: true,
            allowed_alternatives: Vec::new(),
            switching: SwitchPolicy::Approval,
            approval_required: true,
            permissions: AgentPermissions::default(),
            workspace: None,
            limits: AgentLimits::default(),
            fallback: FallbackPolicy::default(),
            session_id: None,
            performance: Performance::default(),
            recent_tasks: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkforceSettings {
    pub max_concurrent_agents: u8,
    pub daily_token_budget: Option<u64>,
    pub monthly_token_budget: Option<u64>,
    pub provider_concurrency: BTreeMap<String, u8>,
    pub auto_queue: bool,
}
impl Default for WorkforceSettings {
    fn default() -> Self {
        Self {
            max_concurrent_agents: 6,
            daily_token_budget: None,
            monthly_token_budget: None,
            provider_concurrency: BTreeMap::new(),
            auto_queue: true,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorkforceDraft {
    pub agents: Vec<WorkforceAgent>,
    #[serde(default)]
    pub settings: WorkforceSettings,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HierarchyPreset {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub agents: Vec<WorkforceAgent>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HierarchyHistoryEntry {
    pub revision: u64,
    pub at: i64,
    pub action: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkforceSnapshot {
    pub agents: Vec<WorkforceAgent>,
    pub settings: WorkforceSettings,
    pub active_name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkforceBook {
    pub revision: u64,
    pub active_name: String,
    pub agents: Vec<WorkforceAgent>,
    pub presets: Vec<HierarchyPreset>,
    pub settings: WorkforceSettings,
    #[serde(default)]
    pub history: Vec<HierarchyHistoryEntry>,
    #[serde(default)]
    pub undo: Vec<WorkforceSnapshot>,
    #[serde(default)]
    pub redo: Vec<WorkforceSnapshot>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct WorkforceValidation {
    pub ok: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub agents: Vec<AgentAvailability>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AgentAvailability {
    pub agent_id: String,
    pub available: bool,
    pub provider_connected: bool,
    pub resolved_default_model: Option<String>,
    pub resolved_current_model: Option<String>,
    pub approval: Option<String>,
    pub effort_levels: Vec<String>,
    pub available_models: Vec<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HierarchyLiveAgent {
    pub agent_id: String,
    pub state: String,
    pub session_id: Option<VibexSessionId>,
    pub session_title: Option<String>,
    pub current_task: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub queued: bool,
    pub model_switch_pending: bool,
}

fn base_agent(
    id: &str,
    name: &str,
    role: &str,
    kind: RoleKind,
    tier: u8,
    supervisor: Option<&str>,
    provider: &str,
    preferred_model: &str,
    responsibilities: &[&str],
) -> WorkforceAgent {
    WorkforceAgent {
        id: id.into(),
        name: name.into(),
        role: role.into(),
        role_kind: kind,
        tier,
        supervisor: supervisor.map(str::to_owned),
        enabled: true,
        responsibilities: responsibilities.iter().map(|v| (*v).into()).collect(),
        provider_agent: Some(provider.into()),
        preferred_model: Some(preferred_model.into()),
        approval_required: true,
        ..WorkforceAgent::default()
    }
}

/// The recommended nine-role orchestration team. These are editable defaults,
/// not hardcoded execution rules: everything is stored in the owner's database
/// and can be renamed, moved, disabled or replaced from the Agent Hierarchy
/// page. Codex and DeepSeek Harness are execution backends here, never roles or
/// hierarchical authorities. Preferred models are exact catalog ids so they
/// resolve on the owner's real connections and are never silently substituted.
pub fn recommended_agents() -> Vec<WorkforceAgent> {
    let mut orchestrator = base_agent(
        "chief-orchestrator",
        "Orchestrator",
        "Chief Orchestrator",
        RoleKind::ChiefOrchestrator,
        1,
        None,
        "codex",
        "gpt-6.2-sol",
        &[
            "Interpret the owner's objective and write the implementation plan",
            "Route work through the Technical Advisor to the right specialists",
            "Track dependencies, shared context and resource use",
            "Consolidate results and escalate risks or change proposals to the owner",
        ],
    );
    orchestrator.default_effort = Some("high".into());
    orchestrator.switching = SwitchPolicy::Approval;
    orchestrator.approval_required = true;
    orchestrator.adaptive_reasoning = true;
    orchestrator.permissions = AgentPermissions {
        can_delegate: true,
        can_edit_files: false,
        can_run_commands: false,
        can_use_network: false,
        max_child_depth: 4,
        max_concurrent: 4,
    };
    orchestrator.limits.max_concurrent_tasks = 4;

    let mut advisor = base_agent(
        "chief-technical-advisor",
        "Technical Advisor",
        "Chief Technical Advisor",
        RoleKind::ChiefTechnicalAdvisor,
        2,
        Some("chief-orchestrator"),
        "codex",
        "gpt-6.3-astra",
        &[
            "Review architecture and critical technical decisions",
            "Translate the Orchestrator's plan into specialist assignments",
            "Require independent review for critical changes",
            "Escalate unresolved risks and disagreements to the owner",
        ],
    );
    advisor.default_effort = Some("xhigh".into());
    advisor.switching = SwitchPolicy::Approval;
    advisor.approval_required = true;
    advisor.adaptive_reasoning = true;
    advisor.permissions = AgentPermissions {
        can_delegate: true,
        can_edit_files: false,
        can_run_commands: true,
        can_use_network: false,
        max_child_depth: 2,
        max_concurrent: 4,
    };
    advisor.limits.max_concurrent_tasks = 4;

    let mut lead = base_agent(
        "lead-developer",
        "Lead Developer",
        "Lead Developer",
        RoleKind::Manager,
        3,
        Some("chief-technical-advisor"),
        "deepseek-harness",
        "deepseek-official::deepseek-flash",
        &[
            "Implement the main product changes assigned by the Technical Advisor",
            "Break work into small, testable changes and report blockers precisely",
            "Keep the shared project context current for dependent work",
        ],
    );
    lead.default_effort = Some("high".into());
    lead.switching = SwitchPolicy::Automatic;
    lead.approval_required = false;
    lead.adaptive_reasoning = true;
    lead.allowed_alternatives = vec!["deepseek-official::deepseek-v4-pro".into()];
    lead.permissions = AgentPermissions {
        can_delegate: false,
        can_edit_files: true,
        can_run_commands: true,
        can_use_network: false,
        max_child_depth: 0,
        max_concurrent: 2,
    };
    lead.limits.max_concurrent_tasks = 2;

    let mut algorithm = base_agent(
        "algorithm-ml-specialist",
        "Algorithm & ML Specialist",
        "Algorithm and Machine Learning Specialist",
        RoleKind::Specialist,
        3,
        Some("chief-technical-advisor"),
        "codex",
        "gpt-6.3-astra",
        &[
            "Design algorithms and machine-learning components",
            "Evaluate model quality, data handling and performance",
            "Provide analysis and safeguards for risky or complex changes",
        ],
    );
    algorithm.default_effort = Some("max".into());
    algorithm.switching = SwitchPolicy::Automatic;
    algorithm.approval_required = false;
    algorithm.adaptive_reasoning = true;
    algorithm.permissions = AgentPermissions {
        can_delegate: false,
        can_edit_files: true,
        can_run_commands: true,
        can_use_network: false,
        max_child_depth: 0,
        max_concurrent: 2,
    };
    algorithm.limits.max_concurrent_tasks = 2;

    let mut frontend = base_agent(
        "frontend-ui-ux-specialist",
        "Frontend & UI/UX Specialist",
        "Frontend and UI/UX Specialist",
        RoleKind::Specialist,
        3,
        Some("chief-technical-advisor"),
        "codex",
        "gpt-6.3-astra",
        &[
            "Design and implement user-facing interfaces",
            "Own accessibility, layout and interaction quality",
            "Check visual consistency and usability",
        ],
    );
    frontend.default_effort = Some("high".into());
    frontend.switching = SwitchPolicy::Automatic;
    frontend.approval_required = false;
    frontend.adaptive_reasoning = true;
    frontend.permissions = AgentPermissions {
        can_delegate: false,
        can_edit_files: true,
        can_run_commands: true,
        can_use_network: true,
        max_child_depth: 0,
        max_concurrent: 2,
    };
    frontend.limits.max_concurrent_tasks = 2;

    let mut general = base_agent(
        "general-software-engineer",
        "General Software Engineer",
        "General Software Engineer",
        RoleKind::Specialist,
        3,
        Some("chief-technical-advisor"),
        "codex",
        "gpt-6.2-sol",
        &[
            "Implement everyday coding and integration work",
            "Follow existing project conventions and keep changes scoped",
            "Report verification results and any follow-up risks",
        ],
    );
    general.default_effort = Some("medium".into());
    general.switching = SwitchPolicy::Automatic;
    general.approval_required = false;
    general.adaptive_reasoning = true;
    general.allowed_alternatives = vec!["gpt-6.3-astra".into()];
    general.permissions = AgentPermissions {
        can_delegate: false,
        can_edit_files: true,
        can_run_commands: true,
        can_use_network: false,
        max_child_depth: 0,
        max_concurrent: 2,
    };
    general.limits.max_concurrent_tasks = 2;

    let mut visual = base_agent(
        "visual-gui-testing-specialist",
        "Visual & GUI Testing Specialist",
        "Visual and GUI Testing Specialist",
        RoleKind::Specialist,
        3,
        Some("chief-technical-advisor"),
        "codex",
        "gpt-6.1-terra",
        &[
            "Plan and run visual and GUI checks",
            "Inspect screenshots, layout and interaction regressions",
            "Report reproducible findings with evidence",
        ],
    );
    visual.default_effort = Some("medium".into());
    visual.switching = SwitchPolicy::Automatic;
    visual.approval_required = false;
    visual.adaptive_reasoning = true;
    visual.allowed_alternatives = vec!["gpt-6.2-sol".into(), "gpt-6.3-astra".into()];
    visual.permissions = AgentPermissions {
        can_delegate: false,
        can_edit_files: true,
        can_run_commands: true,
        can_use_network: true,
        max_child_depth: 0,
        max_concurrent: 2,
    };
    visual.limits.max_concurrent_tasks = 2;

    let mut maintenance = base_agent(
        "routine-maintenance-specialist",
        "Routine Maintenance Specialist",
        "Routine Maintenance Specialist",
        RoleKind::Specialist,
        3,
        Some("chief-technical-advisor"),
        "codex",
        "gpt-6-luna",
        &[
            "Handle routine, repetitive maintenance and cleanup tasks",
            "Keep changes small, low-risk and easy to verify",
            "Escalate unfamiliar failures instead of guessing",
        ],
    );
    maintenance.default_effort = Some("low".into());
    maintenance.switching = SwitchPolicy::Automatic;
    maintenance.approval_required = false;
    maintenance.adaptive_reasoning = true;
    maintenance.allowed_alternatives = vec!["gpt-6.2-sol".into(), "gpt-6.3-astra".into()];
    maintenance.permissions = AgentPermissions {
        can_delegate: false,
        can_edit_files: true,
        can_run_commands: true,
        can_use_network: false,
        max_child_depth: 0,
        max_concurrent: 2,
    };
    maintenance.limits.max_concurrent_tasks = 2;

    let mut reviewer = base_agent(
        "independent-reviewer",
        "Independent Reviewer",
        "Independent Reviewer",
        RoleKind::Specialist,
        4,
        Some("chief-technical-advisor"),
        "codex",
        "gpt-6.3-astra",
        &[
            "Independently review critical changes before completion",
            "Check correctness, security, maintainability and test evidence",
            "Report blocking findings and approve or reject the change",
        ],
    );
    reviewer.default_effort = Some("xhigh".into());
    reviewer.switching = SwitchPolicy::Automatic;
    reviewer.approval_required = false;
    reviewer.adaptive_reasoning = true;
    reviewer.permissions = AgentPermissions {
        can_delegate: false,
        can_edit_files: false,
        can_run_commands: true,
        can_use_network: false,
        max_child_depth: 0,
        max_concurrent: 2,
    };
    reviewer.limits.max_concurrent_tasks = 2;

    vec![
        orchestrator,
        advisor,
        lead,
        algorithm,
        frontend,
        general,
        visual,
        maintenance,
        reviewer,
    ]
}

fn preset(
    id: &str,
    name: &str,
    description: &str,
    mutate: impl FnOnce(&mut Vec<WorkforceAgent>, &mut WorkforceSettings),
) -> HierarchyPreset {
    let mut agents = recommended_agents();
    let mut settings = WorkforceSettings::default();
    mutate(&mut agents, &mut settings);
    HierarchyPreset {
        id: id.into(),
        name: name.into(),
        description: description.into(),
        builtin: true,
        agents,
    }
}

pub fn builtin_presets() -> Vec<HierarchyPreset> {
    vec![
        preset(
            "recommended",
            "Recommended — Balanced workforce",
            "Nine-role orchestration team. Sol for everyday agentic work, Astra for complex engineering and design, Terra for visual testing, Luna for routine maintenance, and DeepSeek Harness V4.1 Flash for the Lead Developer.",
            |_, _| {},
        ),
        preset(
            "max-quality",
            "Maximum quality",
            "Runs every role at its highest permitted reasoning level and requires owner approval for changes.",
            |agents, _| {
                for agent in agents.iter_mut() {
                    agent.adaptive_reasoning = true;
                    agent.switching = SwitchPolicy::Approval;
                    agent.approval_required = true;
                    agent.default_effort = Some("max".into());
                    agent.allowed_alternatives.clear();
                }
            },
        ),
        preset(
            "max-efficiency",
            "Maximum efficiency",
            "Non-essential roles adjust reasoning and switch models automatically within their own provider; budgets are bounded.",
            |agents, settings| {
                for agent in agents.iter_mut() {
                    agent.adaptive_reasoning = true;
                    agent.limits.daily_tokens = Some(500_000);
                    agent.limits.monthly_tokens = Some(5_000_000);
                    if !agent.role_kind.has_orchestrator_authority()
                        && !agent.role_kind.covers_technical_advisory()
                    {
                        agent.switching = SwitchPolicy::Automatic;
                        agent.approval_required = false;
                    }
                }
                settings.daily_token_budget = Some(2_000_000);
                settings.monthly_token_budget = Some(20_000_000);
            },
        ),
        preset(
            "rapid-development",
            "Rapid development",
            "Adds a second Lead Developer for parallel DeepSeek Harness implementation.",
            |agents, settings| {
                if let Some(mut second) = agents.iter().find(|a| a.id == "lead-developer").cloned() {
                    second.id = "lead-developer-2".into();
                    second.name = "Lead Developer II".into();
                    second.session_id = None;
                    second.performance = Performance::default();
                    agents.push(second);
                }
                settings.max_concurrent_agents = 8;
            },
        ),
        preset(
            "independent-review",
            "Independent code review",
            "Every role outside the Orchestrator requires owner approval for changes; the Technical Advisor keeps a fixed model.",
            |agents, _| {
                for agent in agents.iter_mut() {
                    if agent.role_kind.covers_technical_advisory() {
                        agent.switching = SwitchPolicy::Manual;
                        agent.adaptive_reasoning = false;
                        agent.approval_required = true;
                    } else {
                        agent.switching = SwitchPolicy::Approval;
                        agent.approval_required = true;
                    }
                }
            },
        ),
        preset(
            "single-provider",
            "Single-provider operation",
            "Every role uses the Codex connection; the DeepSeek Harness Lead Developer maps to GPT-6.2 Sol. Unavailable preferences are shown, never substituted.",
            |agents, _| {
                for agent in agents.iter_mut() {
                    if agent.provider_agent.as_deref() != Some("codex") {
                        agent.provider_agent = Some("codex".into());
                        agent.preferred_model = Some("gpt-6.2-sol".into());
                        agent.allowed_alternatives = vec!["gpt-6.3-astra".into()];
                    }
                }
            },
        ),
        preset(
            "custom",
            "Custom configuration",
            "Start from the recommended nine roles and edit freely.",
            |agents, _| {
                for agent in agents.iter_mut() {
                    agent.session_id = None;
                }
            },
        ),
    ]
}

fn seed_book() -> WorkforceBook {
    let presets = builtin_presets();
    let agents = presets
        .iter()
        .find(|p| p.id == "recommended")
        .map(|p| p.agents.clone())
        .unwrap_or_default();
    WorkforceBook {
        revision: 0,
        active_name: "Recommended — Balanced workforce".into(),
        agents,
        presets,
        settings: WorkforceSettings::default(),
        history: Vec::new(),
        undo: Vec::new(),
        redo: Vec::new(),
    }
}

fn snapshot(book: &WorkforceBook) -> WorkforceSnapshot {
    WorkforceSnapshot {
        agents: book.agents.clone(),
        settings: book.settings.clone(),
        active_name: book.active_name.clone(),
    }
}

impl WorkforceBook {
    fn bounds_ok(&self) -> bool {
        self.agents.len() <= AGENT_LIMIT
            && self.presets.len() <= PRESET_LIMIT
            && self.history.len() <= HISTORY_LIMIT
            && self.undo.len() <= UNDO_LIMIT
            && self.redo.len() <= UNDO_LIMIT
            && self
                .presets
                .iter()
                .all(|p| p.agents.len() <= AGENT_LIMIT)
    }
    pub(super) fn load(db: &DbConnection) -> VibexResult<Self> {
        if !db
            .table_exists(None, TABLE)
            .map_err(|_| unavailable())?
        {
            return Ok(seed_book());
        }
        let data: String = db
            .query_row(
                "SELECT data FROM cryosphere_workforce_v1 WHERE id=1",
                [],
                |r| r.get(0),
            )
            .map_err(|_| unavailable())?;
        let book: Self = serde_json::from_str(&data).map_err(|_| unavailable())?;
        if !book.bounds_ok() {
            return Err(unavailable());
        }
        Ok(book)
    }
    fn update<T>(
        db: &mut DbConnection,
        change: impl FnOnce(&DbConnection, &mut Self) -> VibexResult<T>,
    ) -> VibexResult<T> {
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|_| unavailable())?;
        let mut book = Self::load(&tx)?;
        let result = change(&tx, &mut book)?;
        if !book.bounds_ok() {
            return Err(unavailable());
        }
        let next_revision = book.revision.checked_add(1).ok_or_else(unavailable)?;
        book.revision = next_revision;
        if let Some(last) = book.history.last_mut()
            && last.revision + 1 == next_revision
        {
            last.revision = next_revision;
        }
        tx.execute_batch("CREATE TABLE IF NOT EXISTS cryosphere_workforce_v1(id INTEGER PRIMARY KEY CHECK(id=1),data TEXT NOT NULL)").map_err(|_|unavailable())?;
        tx.execute(
            "INSERT OR REPLACE INTO cryosphere_workforce_v1 VALUES(1,?1)",
            [serde_json::to_string(&book).map_err(|_| unavailable())?],
        )
        .map_err(|_| unavailable())?;
        tx.commit().map_err(|_| unavailable())?;
        Ok(result)
    }
    fn log(&mut self, action: String) {
        self.history.push(HierarchyHistoryEntry {
            revision: self.revision,
            at: unix_timestamp_ms(),
            action,
        });
        if self.history.len() > HISTORY_LIMIT {
            let excess = self.history.len() - HISTORY_LIMIT;
            self.history.drain(0..excess);
        }
    }
}

fn resolve_option<'a>(
    catalog: &'a SessionRuntimeOptionCatalog,
    provider: &str,
    model: &str,
) -> Option<&'a SessionRuntimeOption> {
    let wanted = model.trim();
    if wanted.is_empty() {
        return None;
    }
    catalog.options.iter().find(|option| {
        option.availability == RuntimeOptionAvailability::Available
            && option.selection.agent_id.as_str() == provider
            && (option
                .selection
                .model_id()
                .is_some_and(|id| id.eq_ignore_ascii_case(wanted))
                || option.model_label.eq_ignore_ascii_case(wanted))
    })
}

fn availability_for(
    agent: &WorkforceAgent,
    catalog: Option<&SessionRuntimeOptionCatalog>,
) -> AgentAvailability {
    let mut result = AgentAvailability {
        agent_id: agent.id.clone(),
        ..AgentAvailability::default()
    };
    let Some(catalog) = catalog else {
        return result;
    };
    let Some(provider) = agent.provider_agent.as_deref() else {
        result.reason = Some("Choose an agent provider for this role.".into());
        return result;
    };
    let mut options = catalog.options.iter().filter(|option| {
        option.availability == RuntimeOptionAvailability::Available
            && option.selection.agent_id.as_str() == provider
    });
    let mut models = BTreeMap::new();
    for option in options.by_ref() {
        if let Some(id) = option.selection.model_id() {
            models.entry(option.model_label.clone()).or_insert(id.to_owned());
        }
    }
    result.provider_connected = !models.is_empty();
    result.available_models = models.keys().cloned().collect();
    if !result.provider_connected {
        result.reason = Some(format!(
            "Provider '{provider}' has no available models. Connect it first."
        ));
        return result;
    }
    let target = agent
        .default_model
        .as_deref()
        .or(agent.preferred_model.as_deref());
    let Some(target) = target else {
        result.reason = Some("Choose a default model for this role.".into());
        return result;
    };
    let Some(option) = resolve_option(catalog, provider, target) else {
        result.reason = Some(format!(
            "Model '{target}' is not available on '{provider}'. Choose an available model."
        ));
        return result;
    };
    let id = option.selection.model_id().map(str::to_owned);
    result.resolved_default_model = id.clone();
    result.resolved_current_model = id.clone();
    result.effort_levels = option
        .reasoning_efforts
        .iter()
        .map(|value| value.value.clone())
        .collect();
    result.available = id.is_some() && result.provider_connected;
    result.approval = Some(match agent.switching {
        SwitchPolicy::Disabled => "Disabled".into(),
        SwitchPolicy::Manual => "Manual".into(),
        SwitchPolicy::Approval => "Owner approval".into(),
        SwitchPolicy::Automatic => "Automatic within policy".into(),
    });
    result
}

/// Structural, authority and provider checks. Missing preferred models are
/// warnings (the role can still be configured); an explicit default model that
/// the provider does not expose, a cycle or a missing essential role is an
/// error and blocks saving/running.
pub fn validate_agents(
    agents: &[WorkforceAgent],
    settings: &WorkforceSettings,
    catalog: Option<&SessionRuntimeOptionCatalog>,
) -> WorkforceValidation {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    if agents.len() > AGENT_LIMIT {
        errors.push(format!("A hierarchy can hold at most {AGENT_LIMIT} agents."));
    }
    if agents.is_empty() {
        errors.push("A hierarchy needs at least one agent.".into());
    }
    if settings.max_concurrent_agents == 0 || settings.max_concurrent_agents > 64 {
        errors.push("Maximum concurrent agents must be between 1 and 64.".into());
    }
    if settings.provider_concurrency.values().any(|v| *v == 0 || *v > 64) {
        errors.push("Each provider concurrency limit must be between 1 and 64.".into());
    }
    let mut ids = BTreeSet::new();
    for agent in agents {
        if agent.id.trim().is_empty()
            || agent.id.len() > 96
            || !agent
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            errors.push(format!(
                "Agent id '{}' must be 1–96 letters, digits, '-' or '_'.",
                agent.id
            ));
        }
        if !ids.insert(agent.id.as_str()) {
            errors.push(format!("Agent id '{}' is used more than once.", agent.id));
        }
        if agent.name.trim().is_empty() || agent.name.len() > 96 {
            errors.push(format!(
                "Agent '{}' needs a name of 1–96 characters.",
                agent.id
            ));
        }
        if agent.role.trim().is_empty() || agent.role.len() > 120 {
            errors.push(format!(
                "Agent '{}' needs a role of 1–120 characters.",
                agent.name
            ));
        }
        if !(1..=6).contains(&agent.tier) {
            errors.push(format!(
                "Agent '{}' tier must be between 1 and 6 (Tier 0 is the owner).",
                agent.name
            ));
        }
        if agent.supervisor.as_deref() == Some(agent.id.as_str()) {
            errors.push(format!("Agent '{}' cannot supervise itself.", agent.name));
        }
        if let Some(supervisor) = &agent.supervisor
            && !ids.contains(supervisor.as_str())
            && agents.iter().all(|other| other.id != *supervisor)
        {
            errors.push(format!(
                "Agent '{}' reports to an unknown supervisor '{supervisor}'.",
                agent.name
            ));
        }
        if agent.permissions.max_concurrent == 0 || agent.permissions.max_concurrent > 16 {
            errors.push(format!(
                "Agent '{}' concurrent-task limit must be between 1 and 16.",
                agent.name
            ));
        }
        if agent.limits.max_concurrent_tasks == 0 || agent.limits.max_concurrent_tasks > 16 {
            errors.push(format!(
                "Agent '{}' task limit must be between 1 and 16.",
                agent.name
            ));
        }
        if agent.limits.max_switches_per_task > 8 {
            errors.push(format!(
                "Agent '{}' allows at most 8 model switches per task.",
                agent.name
            ));
        }
        if agent.limits.cooldown_minutes > 1440 {
            errors.push(format!(
                "Agent '{}' cooldown cannot exceed 1440 minutes.",
                agent.name
            ));
        }
        let range_min = agent.effort_min.as_deref().map(adaptive::rank);
        let range_max = agent.effort_max.as_deref().map(adaptive::rank);
        if agent.effort_min.is_some() && range_min.is_none() {
            errors.push(format!(
                "Agent '{}': minimum reasoning level '{}' is not a recognized switchable level.",
                agent.name,
                agent.effort_min.as_deref().unwrap_or_default()
            ));
        }
        if agent.effort_max.is_some() && range_max.is_none() {
            errors.push(format!(
                "Agent '{}': maximum reasoning level '{}' is not a recognized switchable level.",
                agent.name,
                agent.effort_max.as_deref().unwrap_or_default()
            ));
        }
        if let (Some(Some(lo)), Some(Some(hi))) = (range_min, range_max) {
            if lo > hi {
                errors.push(format!(
                    "Agent '{}': reasoning range minimum '{}' is above its maximum '{}'.",
                    agent.name,
                    agent.effort_min.as_deref().unwrap_or_default(),
                    agent.effort_max.as_deref().unwrap_or_default()
                ));
            }
            if let Some(preferred) = agent.default_effort.as_deref().and_then(adaptive::rank)
                && (preferred < lo || preferred > hi)
            {
                errors.push(format!(
                    "Agent '{}': default reasoning level '{}' must be inside its allowed range '{}' to '{}'.",
                    agent.name,
                    agent.default_effort.as_deref().unwrap_or_default(),
                    agent.effort_min.as_deref().unwrap_or_default(),
                    agent.effort_max.as_deref().unwrap_or_default()
                ));
            }
        }
        if agent.id == "chief-orchestrator" && agent.role_kind != RoleKind::ChiefOrchestrator {
            // Identity does not pin the role; only the role kind determines
            // authority. This branch intentionally does nothing.
        }
    }
    let by_id: BTreeMap<&str, &WorkforceAgent> =
        agents.iter().map(|a| (a.id.as_str(), a)).collect();
    for agent in agents {
        if let Some(supervisor) = &agent.supervisor {
            if let Some(boss) = by_id.get(supervisor.as_str()) {
                if boss.tier >= agent.tier {
                    errors.push(format!(
                        "Agent '{}' (tier {}) must report to a supervisor in a lower tier than {}.",
                        agent.name, agent.tier, boss.tier
                    ));
                }
            }
            if agent.enabled && by_id.get(supervisor.as_str()).is_some_and(|boss| !boss.enabled) {
                errors.push(format!(
                    "Agent '{}' is enabled but its supervisor is disabled.",
                    agent.name
                ));
            }
        }
        let mut cursor = agent.supervisor.clone();
        let mut seen = BTreeSet::new();
        while let Some(id) = cursor {
            if !seen.insert(id.clone()) {
                errors.push(format!(
                    "Reporting relationship for '{}' contains a cycle.",
                    agent.name
                ));
                break;
            }
            cursor = by_id.get(id.as_str()).and_then(|a| a.supervisor.clone());
        }
    }
    if !agents
        .iter()
        .any(|a| a.enabled && a.role_kind.has_orchestrator_authority())
    {
        errors.push("Keep at least one enabled Chief Orchestrator.".into());
    }
    if !agents
        .iter()
        .any(|a| a.enabled && a.role_kind.covers_technical_advisory())
    {
        errors.push("Keep at least one enabled Chief Technical Advisor for independent review.".into());
    }
    for agent in agents {
        if !agent.permissions.can_delegate
            && agents
                .iter()
                .any(|child| child.enabled && child.supervisor.as_deref() == Some(agent.id.as_str()))
        {
            warnings.push(format!(
                "Agent '{}' has enabled direct reports but delegation is disabled.",
                agent.name
            ));
        }
        let availability = availability_for(agent, catalog);
        if let Some(catalog) = catalog {
            if agent.enabled && !availability.available {
                warnings.push(format!(
                    "{}: {}",
                    agent.name,
                    availability
                        .reason
                        .clone()
                        .unwrap_or_else(|| "No executable model is selected.".into())
                ));
            }
            if agent.enabled && agent.default_model.is_some() && !availability.available {
                errors.push(format!(
                    "{}: model '{}' is not available on '{}' (the provider may not be connected).",
                    agent.name,
                    agent.default_model.as_deref().unwrap_or_default(),
                    agent.provider_agent.as_deref().unwrap_or("unknown provider")
                ));
            }
            if let Some(effort) = &agent.default_effort
                && availability.available
                && !availability.effort_levels.contains(effort)
            {
                errors.push(format!(
                    "Agent '{}': reasoning level '{}' is not supported by its model.",
                    agent.name, effort
                ));
            }
            if let Some(effort) = &agent.effort_min
                && availability.available
                && !availability.effort_levels.contains(effort)
            {
                errors.push(format!(
                    "Agent '{}': minimum reasoning level '{}' is not supported by its model.",
                    agent.name, effort
                ));
            }
            if let Some(effort) = &agent.effort_max
                && availability.available
                && !availability.effort_levels.contains(effort)
            {
                errors.push(format!(
                    "Agent '{}': maximum reasoning level '{}' is not supported by its model.",
                    agent.name, effort
                ));
            }
            for alternative in &agent.allowed_alternatives {
                if resolve_option(
                    catalog,
                    agent.provider_agent.as_deref().unwrap_or_default(),
                    alternative,
                )
                .is_none()
                {
                    warnings.push(format!(
                        "Agent '{}': allowed alternative '{}' is not available on its provider.",
                        agent.name, alternative
                    ));
                }
            }
        }
    }
    WorkforceValidation {
        ok: errors.is_empty(),
        errors,
        warnings,
        agents: agents
            .iter()
            .map(|agent| availability_for(agent, catalog))
            .collect(),
    }
}

#[derive(Clone)]
pub enum HierarchyAction {
    Undo,
    Redo,
    ResetToPreset { preset_id: String },
    SavePreset {
        preset_id: Option<String>,
        name: String,
        draft: WorkforceDraft,
    },
    RenamePreset { preset_id: String, name: String },
    DuplicatePreset { preset_id: String, name: String },
    DeletePreset { preset_id: String },
    ImportPreset { preset: HierarchyPreset },
    BindSession {
        agent_id: String,
        session_id: Option<VibexSessionId>,
    },
}

fn valid_preset_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 80 && !name.chars().any(char::is_control)
}

fn desired_selection_for_agent(
    catalog: &SessionRuntimeOptionCatalog,
    agent: &WorkforceAgent,
    current: &SessionRuntimeSelection,
) -> Option<SessionRuntimeSelection> {
    let provider = agent.provider_agent.as_deref()?;
    if provider != current.agent_id.as_str() {
        return None;
    }
    let model = agent.default_model.as_deref()?;
    let wanted_effort = agent.default_effort.as_deref();
    let supported = catalog.options.iter().any(|option| {
        option.availability == RuntimeOptionAvailability::Available
            && option.selection.agent_id.as_str() == provider
            && option.selection.auth_source == current.auth_source
            && option.selection.model_id() == Some(model)
            && current
                .mode_id
                .as_ref()
                .is_none_or(|mode| option.modes.iter().any(|value| value.value == *mode))
            && current.config_values.iter().all(|(key, value)| {
                option
                    .features
                    .iter()
                    .any(|feature| feature.id == *key && feature.accepts_value(value))
            })
            && wanted_effort.is_none_or(|effort| {
                option
                    .reasoning_efforts
                    .iter()
                    .any(|value| value.value == effort)
            })
    });
    if !supported {
        return None;
    }
    let mut desired = current.clone();
    desired.model = RuntimeModelSelection::explicit(model.to_owned());
    desired.reasoning_effort = agent.default_effort.clone();
    Some(desired)
}

// ---------------------------------------------------------------------------
// Central delegation gate
// ---------------------------------------------------------------------------

const AUDIT_TABLE: &str = "cryosphere_workforce_audit_v1";
const AUDIT_LIMIT: i64 = 400;

/// One bounded, owner-readable entry in the hierarchy's audit ledger.
/// The ledger never contains task prompts: it records who delegated what to
/// which logical agent, or why the delegation was refused.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HierarchyAuditEntry {
    pub id: i64,
    pub at: i64,
    pub kind: String,
    pub agent_id: Option<String>,
    pub session_id: Option<String>,
    pub detail: String,
}

pub(super) fn audit(
    conn: &DbConnection,
    kind: &str,
    agent_id: Option<&str>,
    session_id: Option<&str>,
    detail: &str,
) {
    let _ = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS cryosphere_workforce_audit_v1(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            at INTEGER NOT NULL,
            kind TEXT NOT NULL,
            agent_id TEXT,
            session_id TEXT,
            detail TEXT NOT NULL
        )",
    );
    let _ = conn.execute(
        "INSERT INTO cryosphere_workforce_audit_v1(at,kind,agent_id,session_id,detail) VALUES(?1,?2,?3,?4,?5)",
        rusqlite::params![
            unix_timestamp_ms(),
            kind,
            agent_id,
            session_id,
            detail.chars().take(600).collect::<String>()
        ],
    );
    let _ = conn.execute(
        "DELETE FROM cryosphere_workforce_audit_v1 WHERE id <= (SELECT MAX(id) FROM cryosphere_workforce_audit_v1) - ?1",
        [AUDIT_LIMIT],
    );
}

fn audit_entries(conn: &DbConnection, limit: usize) -> Vec<HierarchyAuditEntry> {
    if !conn.table_exists(None, AUDIT_TABLE).unwrap_or(false) {
        return Vec::new();
    }
    let Ok(mut statement) = conn.prepare(
        "SELECT id, at, kind, agent_id, session_id, detail FROM cryosphere_workforce_audit_v1 ORDER BY id DESC LIMIT ?1",
    ) else {
        return Vec::new();
    };
    let rows = statement.query_map([limit as i64], |row| {
        Ok(HierarchyAuditEntry {
            id: row.get(0)?,
            at: row.get(1)?,
            kind: row.get(2)?,
            agent_id: row.get(3)?,
            session_id: row.get(4)?,
            detail: row.get(5)?,
        })
    });
    match rows {
        Ok(rows) => rows.filter_map(Result::ok).collect(),
        Err(_) => Vec::new(),
    }
}

/// The hierarchy decision for one agent-initiated delegation. `None` from
/// [`delegation_plan`] means the calling chat is not linked to a hierarchy
/// agent, so the ordinary Vibex delegation path applies unchanged.
#[derive(Clone, Debug)]
pub(super) struct HierarchyDelegationPlan {
    pub caller_agent_id: String,
    pub caller_name: String,
    pub caller_session: VibexSessionId,
    pub target_agent_id: String,
    pub target_name: String,
    pub provider: String,
    pub model: Option<String>,
}

/// Walks the supervisor chain from `current` up to see whether `ancestor` is
/// above it. Cycles and dangling supervisors are treated as "not a report".
fn reports_to(book: &WorkforceBook, ancestor: &str, current: &WorkforceAgent) -> bool {
    let mut seen = BTreeSet::new();
    let mut cursor = current;
    loop {
        let Some(supervisor) = cursor.supervisor.as_deref() else {
            return false;
        };
        if supervisor == ancestor {
            return true;
        }
        if !seen.insert(supervisor.to_owned()) {
            return false;
        }
        let Some(next) = book.agents.iter().find(|a| a.id == supervisor) else {
            return false;
        };
        cursor = next;
    }
}

/// Resolves the target of a delegation to exactly one enabled hierarchy agent.
/// An explicit `hierarchyAgent` id (logical role id) removes ambiguity when
/// several roles share a provider and model. Without it, the target selection
/// must match exactly one enabled agent; when it matches the caller plus exactly
/// one other agent, the other agent is chosen (a caller delegates to a report,
/// not to itself). A generic provider default resolves to the caller so the
/// gate can refuse self-delegation explicitly.
fn hierarchy_target<'a>(
    book: &'a WorkforceBook,
    caller: &'a WorkforceAgent,
    provider: &str,
    model: Option<&str>,
    requested_agent: Option<&str>,
) -> Option<&'a WorkforceAgent> {
    let model_matches = |agent: &WorkforceAgent| match model.map(str::trim).filter(|m| !m.is_empty()) {
        None => true,
        Some(model) => [
            agent.default_model.as_deref(),
            agent.current_model.as_deref(),
            agent.preferred_model.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|value| value.eq_ignore_ascii_case(model)),
    };
    let compatible = |agent: &WorkforceAgent| {
        agent.enabled && agent.provider_agent.as_deref() == Some(provider) && model_matches(agent)
    };
    if let Some(id) = requested_agent.map(str::trim).filter(|id| !id.is_empty()) {
        return book.agents.iter().find(|agent| agent.id == id && compatible(agent));
    }
    if model.map(str::trim).filter(|m| !m.is_empty()).is_none() {
        if compatible(caller) {
            return Some(caller);
        }
        let mut candidates = book.agents.iter().filter(|agent| compatible(agent));
        let first = candidates.next()?;
        return candidates.next().is_none().then_some(first);
    }
    let exact: Vec<&WorkforceAgent> = book
        .agents
        .iter()
        .filter(|agent| compatible(agent))
        .collect();
    if exact.len() == 1 {
        return exact.first().copied();
    }
    let others: Vec<&WorkforceAgent> = exact
        .iter()
        .copied()
        .filter(|agent| agent.id != caller.id)
        .collect();
    if others.len() == 1 {
        return Some(others[0]);
    }
    let descendants: Vec<&WorkforceAgent> = others
        .iter()
        .copied()
        .filter(|agent| reports_to(book, &caller.id, agent))
        .collect();
    if descendants.len() == 1 {
        return Some(descendants[0]);
    }
    if others.is_empty() && exact.iter().any(|agent| agent.id == caller.id) {
        // Only the caller matches. Return it so the gate can report the
        // specific self-delegation refusal instead of a generic target error.
        return Some(caller);
    }
    // Several agents share the same provider and model and none is a unique
    // candidate; the caller must name one with `hierarchyAgent`.
    None
}

/// The configured provider, default model and default reasoning of a logical
/// role. Used when a delegation names only `hierarchyAgent`: the role, not the
/// caller, decides where its work runs. Disabled roles or roles without a
/// resolved default model yield `None`, so the gate refuses them normally.
pub(super) fn role_target_defaults(
    conn: &DbConnection,
    role_id: &str,
) -> Option<(String, String, Option<String>)> {
    let book = WorkforceBook::load(conn).ok()?;
    let agent = book
        .agents
        .iter()
        .find(|agent| agent.id == role_id && agent.enabled)?;
    // The same order as the delegation gate's target match: a resolved
    // default first, then the preferred model and the last current model, so
    // naming a role works before its first apply resolves the default too.
    let model = agent
        .default_model
        .clone()
        .or_else(|| agent.preferred_model.clone())
        .or_else(|| agent.current_model.clone())?;
    Some((
        agent.provider_agent.clone()?,
        model,
        agent.default_effort.clone(),
    ))
}

/// The central delegation gate. Returns `Ok(None)` when `caller_session` is not
/// linked to a hierarchy agent. A linked chat may delegate only when its agent
/// allows delegation, the target resolves to exactly one enabled agent, the
/// target is another enabled agent below the caller in the reporting line (the Chief
/// Orchestrator may route to any enabled agent), and the agent, workforce and
/// provider concurrency limits allow another active task. Refusals are written
/// to the audit ledger before the error is returned; accepted delegations are
/// recorded by [`record_delegation_started`] once a real task exists.
/// Test convenience: the gate without an explicit logical-agent id. The
/// delegation tool uses [`delegation_plan_with`].
#[cfg(test)]
pub(super) fn delegation_plan(
    conn: &DbConnection,
    caller_session: &VibexSessionId,
    provider: &str,
    model: Option<&str>,
) -> VibexResult<Option<HierarchyDelegationPlan>> {
    delegation_plan_with(conn, caller_session, provider, model, None)
}

/// Same gate with an optional explicit logical-agent id (`hierarchyAgent`),
/// which disambiguates roles that share a provider and model.
pub(super) fn delegation_plan_with(
    conn: &DbConnection,
    caller_session: &VibexSessionId,
    provider: &str,
    model: Option<&str>,
    requested_agent: Option<&str>,
) -> VibexResult<Option<HierarchyDelegationPlan>> {
    let Ok(book) = WorkforceBook::load(conn) else {
        // A hierarchy that cannot be read must not break ordinary delegation
        // for chats that are not known to be linked.
        return Ok(None);
    };
    let Some(caller) = book
        .agents
        .iter()
        .find(|agent| agent.session_id.as_ref() == Some(caller_session))
    else {
        return Ok(None);
    };
    let deny = |code: &str, message: String| -> VibexResult<Option<HierarchyDelegationPlan>> {
        audit(
            conn,
            "delegation.denied",
            Some(&caller.id),
            Some(caller_session.as_str()),
            &format!("{code}: {message}"),
        );
        Err(VibexError::new(ErrorCategory::Permission, code, message))
    };
    if !caller.enabled {
        return deny(
            "hierarchy_agent_disabled",
            format!("{} is disabled and cannot delegate.", caller.name),
        );
    }
    if !caller.permissions.can_delegate {
        return deny(
            "hierarchy_delegation_denied",
            format!(
                "{} is not allowed to delegate. Enable delegation for this agent in Agent Hierarchy.",
                caller.name
            ),
        );
    }
    let Some(target) = hierarchy_target(&book, caller, provider, model, requested_agent) else {
        let fallback = "Pick the provider and model of one enabled agent in the hierarchy, or name its role with hierarchyAgent.".to_string();
        let hint = requested_agent
            .and_then(|id| book.agents.iter().find(|agent| agent.id == id))
            .map(|agent| {
                format!(
                    "{} is configured as {} / {}{}. Pass that provider and model (or its runtime selectionRef) with hierarchyAgent, or leave hierarchyAgent off for a unique model match.",
                    agent.name,
                    agent.provider_agent.as_deref().unwrap_or("no provider"),
                    agent.default_model.as_deref().unwrap_or("no default model"),
                    if agent.enabled { "" } else { " (disabled)" },
                )
            })
            .unwrap_or(fallback);
        return deny(
            "hierarchy_target_required",
            format!("{} cannot delegate to that target. {}", caller.name, hint),
        );
    };
    if target.id == caller.id {
        return deny(
            "hierarchy_self_delegation",
            format!(
                "{} cannot delegate work to itself. Assign it to another agent so reasoning is not duplicated.",
                caller.name
            ),
        );
    }
    if !caller.role_kind.has_orchestrator_authority()
        && !reports_to(&book, &caller.id, target)
    {
        return deny(
            "hierarchy_reporting",
            format!(
                "{} cannot delegate to {}: it is outside {}'s reporting line.",
                caller.name, target.name, caller.name
            ),
        );
    }
    let depth = vibex_db::vibex_use_delegation_depth(conn, caller_session)?;
    if depth >= u32::from(caller.permissions.max_child_depth) {
        return deny(
            "hierarchy_depth_limit",
            format!(
                "{} has reached its delegation depth limit ({}).",
                caller.name, caller.permissions.max_child_depth
            ),
        );
    }
    // Token budgets come from the same per-project usage facts the adaptive
    // layer reads. Unknown or unreported usage never blocks: a budget only
    // refuses once observed usage has reached the limit for the period.
    if let Some(session) = SessionRepository::get(conn, caller_session)? {
        let now = unix_timestamp_ms();
        let day = now - now.rem_euclid(86_400_000);
        let date = Utc
            .timestamp_millis_opt(now)
            .single()
            .ok_or_else(unavailable)?;
        let month = Utc
            .with_ymd_and_hms(date.year(), date.month(), 1, 0, 0, 0)
            .single()
            .ok_or_else(unavailable)?
            .timestamp_millis();
        let rows = vibex_db::AgentUsageRepository::list_facts_in_range(
            conn,
            month,
            now.saturating_add(1),
            10001,
        )?;
        if rows.len() <= 10000 {
            let mut totals = [Some(0u64); 4];
            let mut observed = [false; 4];
            for row in rows
                .into_iter()
                .filter(|row| row.fact.project_id == session.project_id)
            {
                let fact = row.fact;
                let today = fact.dispatched_at_ms >= day;
                let agent = fact.agent_id == session.agent_id;
                for (index, include) in
                    [today, true, today && agent, agent].into_iter().enumerate()
                {
                    if include {
                        observed[index] = true;
                        totals[index] = totals[index]
                            .zip(fact.delta.total_tokens)
                            .and_then(|(sum, delta)| sum.checked_add(delta));
                    }
                }
            }
            let exceeded =
                |limit: Option<u64>, used: Option<u64>, seen: bool| -> Option<(u64, u64)> {
                    let limit = limit.filter(|limit| *limit > 0)?;
                    if !seen {
                        return None;
                    }
                    used.filter(|used| *used >= limit).map(|used| (used, limit))
                };
            let mut refusal: Option<(&str, String)> = None;
            if let Some((used, limit)) =
                exceeded(book.settings.daily_token_budget, totals[0], observed[0])
            {
                refusal = Some((
                    "hierarchy_token_budget",
                    format!(
                        "The daily workforce token budget is reached ({used} of {limit} tokens used in this project)."
                    ),
                ));
            } else if let Some((used, limit)) =
                exceeded(book.settings.monthly_token_budget, totals[1], observed[1])
            {
                refusal = Some((
                    "hierarchy_token_budget",
                    format!(
                        "The monthly workforce token budget is reached ({used} of {limit} tokens used in this project)."
                    ),
                ));
            } else if let Some((used, limit)) =
                exceeded(caller.limits.daily_tokens, totals[2], observed[2])
            {
                refusal = Some((
                    "hierarchy_token_budget",
                    format!(
                        "{} reached its daily token budget ({used} of {limit} tokens used today).",
                        caller.name
                    ),
                ));
            } else if let Some((used, limit)) =
                exceeded(caller.limits.monthly_tokens, totals[3], observed[3])
            {
                refusal = Some((
                    "hierarchy_token_budget",
                    format!(
                        "{} reached its monthly token budget ({used} of {limit} tokens used this month).",
                        caller.name
                    ),
                ));
            }
            if let Some((code, message)) = refusal {
                audit(
                    conn,
                    "delegation.denied",
                    Some(&caller.id),
                    Some(caller_session.as_str()),
                    &format!("{code}: {message}"),
                );
                return Err(VibexError::new(ErrorCategory::Conflict, code, message));
            }
        }
    }
    let active = vibex_db::AgentDelegationRepository::list_active(conn)?;
    let child_limit = usize::from(
        caller
            .limits
            .max_concurrent_tasks
            .min(caller.permissions.max_concurrent)
            .max(1),
    );
    let children = active
        .iter()
        .filter(|task| task.parent_session_id == *caller_session)
        .count();
    if children >= child_limit {
        return deny(
            "hierarchy_agent_busy",
            format!(
                "{} already has {children} active delegated task(s) (limit {child_limit}). Wait for one to finish.",
                caller.name
            ),
        );
    }
    let bound: BTreeSet<&VibexSessionId> = book
        .agents
        .iter()
        .filter_map(|agent| agent.session_id.as_ref())
        .collect();
    let workforce_active: Vec<&vibex_core::AgentDelegation> = active
        .iter()
        .filter(|task| bound.contains(&task.parent_session_id))
        .collect();
    let global_limit = usize::from(book.settings.max_concurrent_agents.max(1));
    if workforce_active.len() >= global_limit {
        return deny(
            "hierarchy_concurrency",
            format!(
                "The workforce already has {} active delegated task(s) (limit {global_limit}). Wait for one to finish.",
                workforce_active.len()
            ),
        );
    }
    if let Some(limit) = book
        .settings
        .provider_concurrency
        .get(provider)
        .copied()
        .filter(|limit| *limit > 0)
    {
        let on_provider = workforce_active
            .iter()
            .filter(|task| {
                task.effective_agent_id
                    .as_ref()
                    .or(task.requested_agent_id.as_ref())
                    .is_some_and(|agent| agent.as_str() == provider)
            })
            .count();
        if on_provider >= usize::from(limit) {
            return deny(
                "hierarchy_provider_concurrency",
                format!(
                    "Provider '{provider}' already has {on_provider} active delegated task(s) (limit {limit}). Wait for one to finish."
                ),
            );
        }
    }
    Ok(Some(HierarchyDelegationPlan {
        caller_agent_id: caller.id.clone(),
        caller_name: caller.name.clone(),
        caller_session: caller_session.clone(),
        target_agent_id: target.id.clone(),
        target_name: target.name.clone(),
        provider: provider.to_string(),
        model: model.map(str::to_owned),
    }))
}

/// Records an accepted hierarchy-routed delegation once the real Vibex task
/// exists. Best-effort: a failure to audit never fails an accepted task.
pub(super) fn record_delegation_started(
    conn: &DbConnection,
    plan: &HierarchyDelegationPlan,
    task_id: &str,
) {
    audit(
        conn,
        "delegation.started",
        Some(&plan.caller_agent_id),
        Some(plan.caller_session.as_str()),
        &format!(
            "{} routed work to {} [{}] ({} · {}). Task {}.",
            plan.caller_name,
            plan.target_name,
            plan.target_agent_id,
            plan.provider,
            plan.model.as_deref().unwrap_or("provider default"),
            task_id
        ),
    );
}

fn hierarchy_adaptive_policy(agent: &WorkforceAgent, current: &SessionRuntimeSelection) -> Policy {
    // Manual (and legacy Disabled): only the owner changes model or reasoning,
    // through the hierarchy Apply or the runtime model controls.
    // Approval: the system may recommend a change; the owner must approve it.
    // Automatic: the system may change reasoning and models inside the limits
    // below; adaptive_reasoning is the switch that permits adjustments and is
    // required before Automatic mode is used.
    let system_may_propose = matches!(
        agent.switching,
        SwitchPolicy::Approval | SwitchPolicy::Automatic
    );
    let mode = match agent.switching {
        SwitchPolicy::Automatic if agent.adaptive_reasoning => Mode::Automatic,
        SwitchPolicy::Automatic | SwitchPolicy::Approval => Mode::Recommendation,
        SwitchPolicy::Manual | SwitchPolicy::Disabled => Mode::Disabled,
    };
    let adjust = agent.adaptive_reasoning && system_may_propose;
    let mut minimum = agent
        .effort_min
        .as_deref()
        .and_then(adaptive::rank)
        .unwrap_or(0);
    let mut maximum = agent
        .effort_max
        .as_deref()
        .and_then(adaptive::rank)
        .unwrap_or(4);
    if minimum > maximum {
        std::mem::swap(&mut minimum, &mut maximum);
    }
    let preferred = agent
        .default_effort
        .as_deref()
        .and_then(adaptive::rank)
        .filter(|rank| *rank >= minimum && *rank <= maximum);
    Policy {
        mode,
        locked: false,
        increase: adjust,
        decrease: adjust,
        models: if system_may_propose {
            agent.allowed_alternatives.clone()
        } else {
            Vec::new()
        },
        source: if system_may_propose {
            Some(adaptive::source_key(current))
        } else {
            None
        },
        preferred,
        minimum,
        maximum,
        cooldown_minutes: agent.limits.cooldown_minutes,
        switches: agent.limits.max_switches_per_task,
        adjustments: 4,
        daily: agent.limits.daily_tokens.unwrap_or(0),
        monthly: agent.limits.monthly_tokens.unwrap_or(0),
        agent_daily: 0,
        agent_monthly: 0,
        concurrent: agent.permissions.max_concurrent.max(1),
    }
}

impl VibexUseService {
    fn sync_hierarchy_policies(
        &self,
        db: &mut DbConnection,
        book: &WorkforceBook,
    ) -> VibexResult<()> {
        for agent in &book.agents {
            let Some(session_id) = &agent.session_id else {
                continue;
            };
            let Some(session) = SessionRepository::get(db, session_id)? else {
                continue;
            };
            if let Some(provider) = agent.provider_agent.as_deref()
                && provider != session.agent_id.as_str()
            {
                continue;
            }
            let Some(runtime) = AgentSessionRuntimeRepository::get_runtime_state(db, session_id)?
            else {
                continue;
            };
            let Some(current) = runtime.effective_runtime_selection else {
                continue;
            };
            adaptive::sync_policy(db, &session, hierarchy_adaptive_policy(agent, &current))?;
        }
        self.signal_adaptive();
        Ok(())
    }

    pub fn hierarchy_snapshot(&self) -> VibexResult<WorkforceBook> {
        WorkforceBook::load(&self.open()?)
    }

    pub async fn hierarchy_preview(&self, draft: &WorkforceDraft) -> VibexResult<WorkforceValidation> {
        let catalog = self.runtime_catalog.list_cached().await?;
        Ok(validate_agents(&draft.agents, &draft.settings, Some(&catalog)))
    }

    pub async fn hierarchy_apply(
        &self,
        expected_revision: u64,
        draft: WorkforceDraft,
    ) -> VibexResult<WorkforceBook> {
        let catalog = self.runtime_catalog.list_cached().await?;
        let validation = validate_agents(&draft.agents, &draft.settings, Some(&catalog));
        if !validation.ok {
            return Err(VibexError::validation(
                "hierarchy_invalid",
                validation.errors.join(" "),
            ));
        }
        let mut db = self.open()?;
        WorkforceBook::update(&mut db, |conn, book| {
            if book.revision != expected_revision {
                return Err(VibexError::conflict(
                    "hierarchy_revision",
                    "The hierarchy changed. Review the latest version and try again.",
                ));
            }
            let mut agents = draft.agents.clone();
            for agent in &agents {
                let Some(session_id) = &agent.session_id else {
                    continue;
                };
                let Some(session) = SessionRepository::get(conn, session_id)? else {
                    return Err(VibexError::validation(
                        "hierarchy_session_missing",
                        format!("{} is linked to a chat that no longer exists.", agent.name),
                    ));
                };
                if session.deleted_at_ms.is_some()
                    || session.transport != vibex_core::SessionTransport::Acp
                {
                    return Err(VibexError::validation(
                        "hierarchy_session_ineligible",
                        format!("{} is linked to a chat that is not an active local ACP chat.", agent.name),
                    ));
                }
                if let Some(provider) = agent.provider_agent.as_deref()
                    && provider != session.agent_id.as_str()
                {
                    return Err(VibexError::validation(
                        "hierarchy_session_provider",
                        format!(
                            "{} is linked to a chat from another provider. Unlink it or restore the provider.",
                            agent.name
                        ),
                    ));
                }
            }
            for agent in &mut agents {
                let availability = availability_for(agent, Some(&catalog));
                if agent.default_model.is_none() {
                    agent.default_model = availability.resolved_default_model.clone();
                }
                if agent.current_model.is_none() {
                    agent.current_model = agent.default_model.clone();
                }
                if agent.default_model.is_some()
                    && agent.default_model.as_deref() != agent.current_model.as_deref()
                    && agent.session_id.is_none()
                {
                    agent.current_model = agent.default_model.clone();
                }
                if agent.default_effort.is_none() {
                    agent.default_effort = agent.current_effort.clone();
                }
            }
            let label = draft
                .label
                .as_deref()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or("Custom configuration")
                .chars()
                .take(80)
                .collect::<String>();
            let current = snapshot(book);
            book.undo.push(current);
            if book.undo.len() > UNDO_LIMIT {
                let excess = book.undo.len() - UNDO_LIMIT;
                book.undo.drain(0..excess);
            }
            book.redo.clear();
            book.agents = agents;
            book.settings = draft.settings;
            book.active_name = label;
            book.log("Applied hierarchy changes".into());
            Ok(())
        })?;
        let book = WorkforceBook::load(&db)?;
        let _ = self.sync_hierarchy_policies(&mut db, &book);
        // Push a resolved model/effort change into each idle linked chat through
        // the ordinary runtime selection service. Busy chats, pending approvals,
        // queued messages, changed accounts or unsupported mode combinations are
        // left untouched; the hierarchy record still reflects the owner's choice,
        // and the live card reports the chat's actual current model.
        if let Some(service) = self
            .adaptive_selection
            .get()
            .and_then(std::sync::Weak::upgrade)
        {
            for agent in &book.agents {
                let Some(session_id) = &agent.session_id else {
                    continue;
                };
                if agent.default_model.is_none() {
                    continue;
                }
                let Some(session) = SessionRepository::get(&db, session_id)? else {
                    continue;
                };
                if session.deleted_at_ms.is_some()
                    || session.state != AgentSessionState::Idle
                    || self.manager.session_turn_in_flight(session_id)
                {
                    continue;
                }
                if vibex_db::agent_threads::awaiting_owner(&db, session_id).unwrap_or(true)
                    || vibex_db::MessageSubmissionRepository::has_non_terminal_for_session(
                        &db,
                        session_id,
                    )
                    .unwrap_or(true)
                {
                    continue;
                }
                let Ok(state) = service.get_selection_state(session_id) else {
                    continue;
                };
                if state.status != SessionRuntimeSelectionStatus::Ready
                    || state.pending_switch_id.is_some()
                {
                    continue;
                }
                let Some(desired) =
                    desired_selection_for_agent(&catalog, agent, &state.effective)
                else {
                    continue;
                };
                if desired == state.effective {
                    continue;
                }
                let request = SetDesiredAgentSessionRuntimeRequest {
                    session_id: session_id.clone(),
                    idempotency_key: format!("hierarchy-{}-{}", book.revision, agent.id),
                    expected_revision: state.session_revision,
                    expected_selection_revision: state.selection_revision,
                    desired,
                    interaction: RuntimeSelectionInteraction::Seamless,
                };
                let _ = service.set_desired_runtime(request).await;
            }
        }
        Ok(book)
    }

    pub fn hierarchy_action(&self, action: HierarchyAction) -> VibexResult<WorkforceBook> {
        let mut db = self.open()?;
        WorkforceBook::update(&mut db, |conn, book| {
            match &action {
                HierarchyAction::Undo => {
                    let Some(previous) = book.undo.pop() else {
                        return Err(VibexError::conflict(
                            "hierarchy_nothing_to_undo",
                            "There is no earlier hierarchy to restore.",
                        ));
                    };
                    let current = snapshot(book);
                    book.redo.push(current);
                    if book.redo.len() > UNDO_LIMIT {
                        let excess = book.redo.len() - UNDO_LIMIT;
                        book.redo.drain(0..excess);
                    }
                    book.agents = previous.agents;
                    book.settings = previous.settings;
                    book.active_name = previous.active_name;
                    book.log("Undid a hierarchy change".into());
                }
                HierarchyAction::Redo => {
                    let Some(next) = book.redo.pop() else {
                        return Err(VibexError::conflict(
                            "hierarchy_nothing_to_redo",
                            "There is no later hierarchy to restore.",
                        ));
                    };
                    let current = snapshot(book);
            book.undo.push(current);
                    if book.undo.len() > UNDO_LIMIT {
                        let excess = book.undo.len() - UNDO_LIMIT;
                        book.undo.drain(0..excess);
                    }
                    book.agents = next.agents;
                    book.settings = next.settings;
                    book.active_name = next.active_name;
                    book.log("Redid a hierarchy change".into());
                }
                HierarchyAction::ResetToPreset { preset_id } => {
                    let preset = book
                        .presets
                        .iter()
                        .find(|p| p.id == *preset_id)
                        .ok_or_else(|| {
                            VibexError::validation("hierarchy_preset_missing", "That preset no longer exists.")
                        })?
                        .clone();
                    let check = validate_agents(&preset.agents, &book.settings, None);
                    if !check.ok {
                        return Err(VibexError::validation(
                            "hierarchy_preset_invalid",
                            check.errors.join(" "),
                        ));
                    }
                    let current = snapshot(book);
            book.undo.push(current);
                    if book.undo.len() > UNDO_LIMIT {
                        let excess = book.undo.len() - UNDO_LIMIT;
                        book.undo.drain(0..excess);
                    }
                    book.redo.clear();
                    book.agents = preset.agents;
                    book.active_name = preset.name.clone();
                    book.log(format!("Reset hierarchy to preset '{}'", preset.name));
                }
                HierarchyAction::SavePreset {
                    preset_id,
                    name,
                    draft,
                } => {
                    if !valid_preset_name(name) {
                        return Err(VibexError::validation(
                            "hierarchy_preset_name",
                            "Preset names need 1–80 printable characters.",
                        ));
                    }
                    let check = validate_agents(&draft.agents, &draft.settings, None);
                    if !check.ok {
                        return Err(VibexError::validation(
                            "hierarchy_preset_invalid",
                            check.errors.join(" "),
                        ));
                    }
                    if let Some(id) = preset_id
                        && let Some(existing) = book.presets.iter_mut().find(|p| p.id == *id)
                    {
                        existing.name = name.trim().to_string();
                        existing.agents = draft.agents.clone();
                    } else {
                        if book.presets.len() >= PRESET_LIMIT {
                            return Err(unavailable());
                        }
                        let id = format!("preset-{}", AgentDelegationId::new());
                        book.presets.push(HierarchyPreset {
                            id,
                            name: name.trim().to_string(),
                            description: "Owner-saved hierarchy preset".into(),
                            builtin: false,
                            agents: draft.agents.clone(),
                        });
                    }
                    book.log(format!("Saved hierarchy preset '{}'", name.trim()));
                }
                HierarchyAction::RenamePreset { preset_id, name } => {
                    if !valid_preset_name(name) {
                        return Err(VibexError::validation(
                            "hierarchy_preset_name",
                            "Preset names need 1–80 printable characters.",
                        ));
                    }
                    let preset = book
                        .presets
                        .iter_mut()
                        .find(|p| p.id == *preset_id)
                        .ok_or_else(|| VibexError::validation("hierarchy_preset_missing", "That preset no longer exists."))?;
                    preset.name = name.trim().to_string();
                    book.log(format!("Renamed hierarchy preset to '{}'", name.trim()));
                }
                HierarchyAction::DuplicatePreset { preset_id, name } => {
                    if !valid_preset_name(name) {
                        return Err(VibexError::validation(
                            "hierarchy_preset_name",
                            "Preset names need 1–80 printable characters.",
                        ));
                    }
                    if book.presets.len() >= PRESET_LIMIT {
                        return Err(unavailable());
                    }
                    let source = book
                        .presets
                        .iter()
                        .find(|p| p.id == *preset_id)
                        .cloned()
                        .ok_or_else(|| VibexError::validation("hierarchy_preset_missing", "That preset no longer exists."))?;
                    book.presets.push(HierarchyPreset {
                        id: format!("preset-{}", AgentDelegationId::new()),
                        name: name.trim().to_string(),
                        description: format!("Copy of {}", source.name),
                        builtin: false,
                        agents: source.agents,
                    });
                    book.log(format!("Duplicated hierarchy preset '{}'", name.trim()));
                }
                HierarchyAction::DeletePreset { preset_id } => {
                    if book.presets.len() <= 1 {
                        return Err(VibexError::conflict(
                            "hierarchy_last_preset",
                            "Keep at least one hierarchy preset.",
                        ));
                    }
                    let before = book.presets.len();
                    book.presets.retain(|p| p.id != *preset_id);
                    if book.presets.len() == before {
                        return Err(VibexError::validation("hierarchy_preset_missing", "That preset no longer exists."));
                    }
                    book.log("Deleted a hierarchy preset".into());
                }
                HierarchyAction::ImportPreset { preset } => {
                    if !valid_preset_name(&preset.name) {
                        return Err(VibexError::validation(
                            "hierarchy_preset_name",
                            "Preset names need 1–80 printable characters.",
                        ));
                    }
                    let check = validate_agents(&preset.agents, &settings_default(), None);
                    if !check.ok {
                        return Err(VibexError::validation(
                            "hierarchy_preset_invalid",
                            check.errors.join(" "),
                        ));
                    }
                    if book.presets.len() >= PRESET_LIMIT {
                        return Err(unavailable());
                    }
                    let mut imported = preset.clone();
                    imported.id = format!("preset-{}", AgentDelegationId::new());
                    imported.builtin = false;
                    book.presets.push(imported);
                    book.log(format!("Imported hierarchy preset '{}'", preset.name));
                }
                HierarchyAction::BindSession { agent_id, session_id } => {
                    let index = book
                        .agents
                        .iter()
                        .position(|a| a.id == *agent_id)
                        .ok_or_else(|| VibexError::validation("hierarchy_agent_missing", "That agent no longer exists."))?;
                    let provider = book.agents[index].provider_agent.clone();
                    let agent_name = book.agents[index].name.clone();
                    if let Some(session_id) = session_id {
                        let session = SessionRepository::get(conn, session_id)?
                            .ok_or_else(|| VibexError::validation("session_not_found", "That chat no longer exists."))?;
                        if session.deleted_at_ms.is_some()
                            || session.archived_at_ms.is_some()
                            || session.transport != vibex_core::SessionTransport::Acp
                        {
                            return Err(VibexError::validation(
                                "hierarchy_session_ineligible",
                                "Choose an active local ACP chat for this agent.",
                            ));
                        }
                        if let Some(provider) = provider.as_deref()
                            && provider != session.agent_id.as_str()
                        {
                            return Err(VibexError::validation(
                                "hierarchy_session_provider",
                                format!(
                                    "This chat uses '{}', but the agent's provider is '{}'. Change the agent provider or pick another chat.",
                                    session.agent_id, provider
                                ),
                            ));
                        }
                        if book
                            .agents
                            .iter()
                            .any(|other| other.id != *agent_id && other.session_id.as_ref() == Some(session_id))
                        {
                            return Err(VibexError::conflict(
                                "hierarchy_session_bound",
                                "That chat is already linked to another agent.",
                            ));
                        }
                        book.agents[index].session_id = Some(session_id.clone());
                    } else {
                        book.agents[index].session_id = None;
                    }
                    book.log(format!(
                        "Updated the chat linked to '{}'",
                        agent_name
                    ));
                }
            }
            Ok(())
        })?;
        let book = WorkforceBook::load(&db)?;
        let _ = self.sync_hierarchy_policies(&mut db, &book);
        Ok(book)
    }

    pub fn hierarchy_live(&self) -> VibexResult<Vec<HierarchyLiveAgent>> {
        let db = self.open()?;
        let book = WorkforceBook::load(&db)?;
        let adaptive = super::adaptive::Book::load(&db)?;
        let mut result = Vec::with_capacity(book.agents.len());
        for agent in &book.agents {
            let Some(session_id) = &agent.session_id else {
                result.push(HierarchyLiveAgent {
                    agent_id: agent.id.clone(),
                    state: "not_bound".into(),
                    session_id: None,
                    session_title: None,
                    current_task: None,
                    model: agent.current_model.clone(),
                    effort: agent.current_effort.clone(),
                    queued: false,
                    model_switch_pending: false,
                });
                continue;
            };
            let session = SessionRepository::get(&db, session_id)?;
            let state = session
                .as_ref()
                .map(|s| match s.state {
                    AgentSessionState::Idle => "idle",
                    AgentSessionState::Running => "running",
                    AgentSessionState::Initializing => "starting",
                    AgentSessionState::NeedsInput => "needs_input",
                    AgentSessionState::Error => "error",
                    AgentSessionState::Closed => "closed",
                    AgentSessionState::Archived => "archived",
                })
                .unwrap_or("missing");
            let runtime = AgentSessionRuntimeRepository::get_runtime_state(&db, session_id)?;
            let selected = runtime
                .as_ref()
                .and_then(|r| r.effective_runtime_selection.clone());
            let model = selected
                .as_ref()
                .and_then(|s| s.model_id().map(str::to_owned))
                .or_else(|| agent.current_model.clone());
            let effort = selected
                .and_then(|s| s.reasoning_effort)
                .or_else(|| agent.current_effort.clone());
            let current_task = latest_human_task(&db, session_id)?;
            let queued = vibex_db::MessageSubmissionRepository::has_non_terminal_for_session(
                &db,
                session_id,
            )?;
            let switch_pending = runtime
                .as_ref()
                .is_some_and(|r| r.pending_switch_id.is_some())
                || adaptive.pending(session_id).is_some();
            result.push(HierarchyLiveAgent {
                agent_id: agent.id.clone(),
                state: state.into(),
                session_id: Some(session_id.clone()),
                session_title: session.map(|s| s.title),
                current_task,
                model,
                effort,
                queued,
                model_switch_pending: switch_pending,
            });
        }
        Ok(result)
    }

    /// Most recent hierarchy audit entries, newest first. Owner-facing only:
    /// the same bounded ledger records delegation decisions; it is not exposed
    /// to agents or to the remote RPC surface.
    pub fn hierarchy_audit(&self, limit: usize) -> VibexResult<Vec<HierarchyAuditEntry>> {
        let db = self.open()?;
        Ok(audit_entries(&db, limit.clamp(1, 200)))
    }
}

fn settings_default() -> WorkforceSettings {
    WorkforceSettings::default()
}

fn latest_human_task(db: &DbConnection, session_id: &VibexSessionId) -> VibexResult<Option<String>> {
    let page = TimelineRepository::fetch_window(
        db,
        session_id,
        None,
        None,
        48,
        None,
        Some(192 * 1024),
        TimelinePayloadDepth::Summary,
    )?;
    for item in page.items.iter().rev() {
        if let TimelinePayload::UserMessage(message) = &item.payload
            && message.provenance == MessageProvenance::HumanInput
        {
            let text = message
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(180)
                .collect::<String>();
            if !text.is_empty() {
                return Ok(Some(text));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibex_core::{AgentId, RuntimeAuthSourceAvailability, RuntimeAuthSourceSummary, RuntimeAuthSource, RuntimeModelSelection, SessionRuntimeSelection, SessionConfigValue, RuntimeAuthSourceKind};

    fn option(agent: &str, model_id: &str, label: &str, efforts: &[&str]) -> SessionRuntimeOption {
        let mut selection = SessionRuntimeSelection::provider(
            AgentId::parse(agent).unwrap(),
            vibex_core::ProviderProfileId::parse("provider_test").unwrap(),
            model_id,
        );
        selection.model = RuntimeModelSelection::explicit(model_id);
        SessionRuntimeOption {
            selection,
            agent_label: agent.into(),
            auth_source_label: "Test connection".into(),
            model_label: label.into(),
            availability: RuntimeOptionAvailability::Available,
            reasoning_efforts: efforts
                .iter()
                .map(|value| SessionConfigValue {
                    value: (*value).into(),
                    label: None,
                })
                .collect(),
            ..SessionRuntimeOption::default()
        }
    }

    fn catalog(options: Vec<SessionRuntimeOption>) -> SessionRuntimeOptionCatalog {
        let source = RuntimeAuthSourceSummary {
            source: RuntimeAuthSource::provider_profile(
                vibex_core::ProviderProfileId::parse("provider_test").unwrap(),
            ),
            auth_source_revision: 1,
            agent_id: AgentId::parse("codex").unwrap(),
            label: "Test connection".into(),
            kind: RuntimeAuthSourceKind::ProviderProfile,
            availability: RuntimeAuthSourceAvailability::Available,
            account_hint: None,
            model_catalog_status: vibex_core::AgentAuthModelCatalogStatus::Available,
            supported_actions: vec![],
        };
        SessionRuntimeOptionCatalog {
            revision: 1,
            agents: vec![],
            auth_sources: vec![source],
            options,
        }
    }

    #[test]
    fn recommended_hierarchy_is_valid_and_editable() {
        let agents = recommended_agents();
        let check = validate_agents(&agents, &WorkforceSettings::default(), None);
        assert!(check.ok, "{:?}", check.errors);
        assert_eq!(agents.len(), 9);
        assert_eq!(agents[0].role_kind, RoleKind::ChiefOrchestrator);
        assert!(agents.iter().any(|a| a.role_kind == RoleKind::ChiefTechnicalAdvisor));
        assert_eq!(agents.iter().filter(|a| a.role_kind == RoleKind::Manager).count(), 1);
        assert_eq!(agents.iter().filter(|a| a.role_kind == RoleKind::Specialist).count(), 6);
        let expected = [
            ("chief-orchestrator", "codex", "gpt-6.2-sol", "high", SwitchPolicy::Approval, None, 1u8),
            ("chief-technical-advisor", "codex", "gpt-6.3-astra", "xhigh", SwitchPolicy::Approval, Some("chief-orchestrator"), 2),
            ("lead-developer", "deepseek-harness", "deepseek-official::deepseek-flash", "high", SwitchPolicy::Automatic, Some("chief-technical-advisor"), 3),
            ("algorithm-ml-specialist", "codex", "gpt-6.3-astra", "max", SwitchPolicy::Automatic, Some("chief-technical-advisor"), 3),
            ("frontend-ui-ux-specialist", "codex", "gpt-6.3-astra", "high", SwitchPolicy::Automatic, Some("chief-technical-advisor"), 3),
            ("general-software-engineer", "codex", "gpt-6.2-sol", "medium", SwitchPolicy::Automatic, Some("chief-technical-advisor"), 3),
            ("visual-gui-testing-specialist", "codex", "gpt-6.1-terra", "medium", SwitchPolicy::Automatic, Some("chief-technical-advisor"), 3),
            ("routine-maintenance-specialist", "codex", "gpt-6-luna", "low", SwitchPolicy::Automatic, Some("chief-technical-advisor"), 3),
            ("independent-reviewer", "codex", "gpt-6.3-astra", "xhigh", SwitchPolicy::Automatic, Some("chief-technical-advisor"), 4),
        ];
        for (id, provider, model, effort, switching, supervisor, tier) in expected {
            let agent = agents
                .iter()
                .find(|agent| agent.id == id)
                .unwrap_or_else(|| panic!("missing {id}"));
            assert_eq!(agent.provider_agent.as_deref(), Some(provider), "{id}");
            assert_eq!(agent.preferred_model.as_deref(), Some(model), "{id}");
            assert_eq!(agent.default_effort.as_deref(), Some(effort), "{id}");
            assert_eq!(agent.switching, switching, "{id}");
            assert_eq!(agent.supervisor.as_deref(), supervisor, "{id}");
            assert_eq!(agent.tier, tier, "{id}");
        }
        assert!(agents[0].permissions.can_delegate);
        assert!(agents[1].permissions.can_delegate);
        assert!(!agents[8].permissions.can_edit_files);
        let mut changed = agents.clone();
        changed[2].name = "Custom lead".into();
        let check = validate_agents(&changed, &WorkforceSettings::default(), None);
        assert!(check.ok, "{:?}", check.errors);
    }

    #[test]
    fn hierarchy_rejects_cycles_missing_roles_and_invalid_tiers() {
        let mut agents = recommended_agents();
        agents[0].supervisor = Some("lead-developer".into());
        let check = validate_agents(&agents, &WorkforceSettings::default(), None);
        assert!(!check.ok);
        assert!(check.errors.iter().any(|e| e.contains("cycle") || e.contains("lower tier")));

        let agents = recommended_agents()
            .into_iter()
            .filter(|a| a.role_kind != RoleKind::ChiefTechnicalAdvisor)
            .collect::<Vec<_>>();
        let check = validate_agents(&agents, &WorkforceSettings::default(), None);
        assert!(!check.ok);
        assert!(check.errors.iter().any(|e| e.contains("Technical Advisor")));

        let mut agents = recommended_agents();
        agents[2].tier = 1;
        let check = validate_agents(&agents, &WorkforceSettings::default(), None);
        assert!(!check.ok);
    }

    #[test]
    fn combined_chief_orchestrator_and_advisor_covers_both_essential_roles() {
        let recommended = recommended_agents();
        let mut chief = recommended[0].clone();
        chief.role_kind = RoleKind::ChiefOrchestratorAndAdvisor;
        let mut lead = recommended
            .into_iter()
            .find(|agent| agent.id == "lead-developer")
            .unwrap();
        lead.supervisor = Some(chief.id.clone());
        lead.tier = 2;
        let agents = vec![chief, lead];

        let check = validate_agents(&agents, &WorkforceSettings::default(), None);
        assert!(check.ok, "{:?}", check.errors);
        assert!(agents[0].role_kind.has_orchestrator_authority());
        assert!(agents[0].role_kind.covers_technical_advisory());
    }

    #[test]
    fn hierarchy_resolves_only_real_catalog_models_and_supported_efforts() {
        let listed = catalog(vec![option("codex", "gpt-6.3-sol", "GPT-6.3 Sol", &["low", "high"])]);
        let mut agents = recommended_agents();
        let integration = agents
            .iter_mut()
            .find(|a| a.id == "general-software-engineer")
            .unwrap();
        integration.preferred_model = Some("GPT-6.3 Sol".into());
        integration.default_effort = Some("high".into());
        let check = validate_agents(&agents, &WorkforceSettings::default(), Some(&listed));
        // The preferred model resolves exactly by label; nothing else needs to be available.
        let resolved = check
            .agents
            .iter()
            .find(|a| a.agent_id == "general-software-engineer")
            .unwrap();
        assert_eq!(resolved.resolved_default_model.as_deref(), Some("gpt-6.3-sol"));
        assert!(resolved.effort_levels.contains(&"high".to_string()));
        assert!(check.ok || !check.errors.iter().any(|e| e.contains("GPT-6.3 Sol")));

        let integration = agents
            .iter_mut()
            .find(|a| a.id == "general-software-engineer")
            .unwrap();
        integration.default_model = Some("gpt-6.3-sol".into());
        integration.default_effort = Some("maximum".into());
        let check = validate_agents(&agents, &WorkforceSettings::default(), Some(&listed));
        assert!(!check.ok);
        assert!(check.errors.iter().any(|e| e.contains("reasoning level")));

        let integration = agents
            .iter_mut()
            .find(|a| a.id == "general-software-engineer")
            .unwrap();
        integration.default_effort = None;
        integration.default_model = Some("not-a-real-model".into());
        let check = validate_agents(&agents, &WorkforceSettings::default(), Some(&listed));
        assert!(!check.ok);
        assert!(check.errors.iter().any(|e| e.contains("not available")));
    }

    #[test]
    fn builtin_presets_all_have_valid_structure() {
        let presets = builtin_presets();
        assert!(presets.len() >= 7);
        assert!(presets.iter().any(|p| p.id == "recommended"));
        for preset in presets {
            let check = validate_agents(&preset.agents, &WorkforceSettings::default(), None);
            assert!(check.ok, "{}: {:?}", preset.id, check.errors);
        }
    }
}
