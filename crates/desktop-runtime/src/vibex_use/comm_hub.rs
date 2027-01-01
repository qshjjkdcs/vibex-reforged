//! Agent Communication Hub — durable, owner-enabled multi-agent channels.
//!
//! The hub is local to one project/workspace. Logical agents are existing
//! hierarchy roles with linked local ACP chats. Messages are durable rows and
//! activation goes through the ordinary message submission coordinator. The
//! hub never grants permissions, selects another account, or bypasses a
//! session's safety policy.

use super::*;
use crate::vibex_use::hierarchy::{HierarchyLiveAgent, WorkforceAgent, WorkforceBook};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use vibex_core::{
    VibexError, VibexResult, VibexSessionId, is_full_access_mode, unix_timestamp_ms,
};
use vibex_db::{AgentSessionRuntimeRepository, SessionRepository};

pub(crate) mod access;
pub(crate) mod messages;
pub(crate) mod posting;
pub(crate) mod tools;
pub use access::HubFullAccessRequest;
pub use messages::{
    HubMessage, HubPage, HubPostResult, HubReadRequest, HubSearchHit, HubSearchRequest,
    HubSearchResults, HubThread,
};
pub use posting::HubHumanPostRequest;

pub const HUB_SCHEMA_VERSION: &str = "cryosphere-comm-hub-v1";
pub const HUB_POLICY: &str = "cryosphere.agent-hub.v1";
pub const HUB_MAX_MESSAGE_BYTES: usize = 32_000;
pub const HUB_MAX_REFERENCES: usize = 8;
pub const HUB_SNAPSHOT_DELIVERIES: usize = 80;
const HUB_MAX_AGENTS: usize = 64;
const HUB_MAX_CHANNELS: usize = 128;
const HUB_MAX_CHANNEL_NAME: usize = 80;
const HUB_MAX_TOPIC: usize = 240;
const HUB_MAX_TASK_REF: usize = 160;
const HUB_DEFAULT_MEMBER_NOTIFY: &str = "relevant";
const HUB_TEAM_DEFAULT_MEMBER_NOTIFY: &str = "mentions";
const HUB_DEFAULT_ROLES: [&str; 5] = [
    "chief-orchestrator",
    "chief-technical-advisor",
    "lead-developer",
    "visual-gui-testing-specialist",
    "routine-maintenance-specialist",
];
const HUB_DEFAULT_CHANNELS: [(&str, &str); 11] = [
    ("General engineering", "General engineering discussion"),
    (
        "Architecture & system design",
        "Architecture, invariants and system design",
    ),
    (
        "Implementation coordination",
        "Coordinate implementation work and interfaces",
    ),
    ("Debugging", "Reproduce, isolate and debug problems"),
    (
        "Performance optimization",
        "Measure, profile and optimize performance",
    ),
    (
        "Research & experimentation",
        "Research, experiments and competing approaches",
    ),
    ("Quality assurance", "Testing, review and release readiness"),
    ("Graphics & design", "Visual and interaction design"),
    ("Code reviews", "Code reviews, independent verification and release readiness"),
    ("Task coordination", "Coordinate tasks, ownership and interfaces"),
    (
        "Technical escalation",
        "Escalate blockers and consequential technical decisions",
    ),
];

const HUB_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS cryosphere_comm_state_v1 (
    project_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 0,
    suspended INTEGER NOT NULL DEFAULT 0,
    settings_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, workspace_id)
);
CREATE TABLE IF NOT EXISTS cryosphere_comm_agents_v1 (
    project_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    role_id TEXT NOT NULL,
    joined_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, workspace_id, role_id)
);
CREATE TABLE IF NOT EXISTS cryosphere_comm_channels_v1 (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    name TEXT NOT NULL,
    topic TEXT NOT NULL,
    kind TEXT NOT NULL,
    private INTEGER NOT NULL DEFAULT 0,
    task_ref TEXT,
    created_by TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    archived_at_ms INTEGER,
    paused_at_ms INTEGER,
    paused_by TEXT,
    pause_reason TEXT,
    agent_streak INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS cryosphere_comm_members_v1 (
    channel_id TEXT NOT NULL,
    role_id TEXT NOT NULL,
    notify TEXT NOT NULL,
    joined_at_ms INTEGER NOT NULL,
    last_read_seq INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (channel_id, role_id)
);
CREATE TABLE IF NOT EXISTS cryosphere_comm_messages_v1 (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    channel_id TEXT NOT NULL,
    sender_kind TEXT NOT NULL,
    sender_role TEXT,
    sender_session TEXT,
    sender_name TEXT NOT NULL,
    sender_model TEXT,
    body TEXT NOT NULL,
    reply_to TEXT,
    mentions_json TEXT NOT NULL DEFAULT '[]',
    references_json TEXT NOT NULL DEFAULT '[]',
    kind TEXT NOT NULL DEFAULT 'message',
    created_at_ms INTEGER NOT NULL,
    pinned INTEGER NOT NULL DEFAULT 0,
    charge_bytes INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS cryosphere_comm_messages_channel_seq
    ON cryosphere_comm_messages_v1(channel_id, seq);
CREATE INDEX IF NOT EXISTS cryosphere_comm_messages_created
    ON cryosphere_comm_messages_v1(channel_id, created_at_ms);
CREATE TABLE IF NOT EXISTS cryosphere_comm_deliveries_v1 (
    message_seq INTEGER NOT NULL,
    target_role TEXT NOT NULL,
    channel_id TEXT NOT NULL,
    target_session TEXT,
    submission_key TEXT,
    status TEXT NOT NULL,
    reason TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (message_seq, target_role)
);
CREATE INDEX IF NOT EXISTS cryosphere_comm_deliveries_target
    ON cryosphere_comm_deliveries_v1(target_role, created_at_ms);
CREATE INDEX IF NOT EXISTS cryosphere_comm_deliveries_channel
    ON cryosphere_comm_deliveries_v1(channel_id, created_at_ms);
CREATE TABLE IF NOT EXISTS cryosphere_comm_events_v1 (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    channel_id TEXT,
    kind TEXT NOT NULL,
    actor TEXT NOT NULL,
    detail TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS cryosphere_comm_events_scope
    ON cryosphere_comm_events_v1(project_id, workspace_id, seq);
CREATE TABLE IF NOT EXISTS cryosphere_comm_access_v1 (
    project_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    role_id TEXT NOT NULL,
    previous_mode TEXT,
    full_access_requested INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, workspace_id, role_id)
);
CREATE TABLE IF NOT EXISTS cryosphere_comm_threads_v1 (
    channel_id TEXT NOT NULL,
    root_id TEXT NOT NULL,
    root_seq INTEGER NOT NULL,
    closed_at_ms INTEGER,
    closed_by TEXT,
    close_reason TEXT,
    low_novelty_streak INTEGER NOT NULL DEFAULT 0,
    last_activity_ms INTEGER NOT NULL,
    PRIMARY KEY (channel_id, root_id)
);
CREATE INDEX IF NOT EXISTS cryosphere_comm_threads_activity
    ON cryosphere_comm_threads_v1(channel_id, last_activity_ms);
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubChannelKind {
    Public,
    Private,
    Direct,
    Task,
    /// The owner's dedicated group conversation. A human message here reaches
    /// every available agent; agent replies still need mentions, replies or a
    /// subscription so ordinary chatter cannot self-trigger the whole roster.
    Team,
}
impl HubChannelKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
            Self::Direct => "direct",
            Self::Task => "task",
            Self::Team => "team",
        }
    }
    fn parse(value: &str) -> VibexResult<Self> {
        match value {
            "public" => Ok(Self::Public),
            "private" => Ok(Self::Private),
            "direct" => Ok(Self::Direct),
            "task" => Ok(Self::Task),
            "team" => Ok(Self::Team),
            _ => Err(hub_storage()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HubSettings {
    /// Agent-authored messages accepted per channel in a rolling hour.
    pub hourly_agent_messages: u32,
    /// Agent wake attempts per target agent in a rolling hour, including
    /// skipped and failed attempts.
    pub hourly_agent_wakes: u32,
    /// Agent wake attempts in one channel in a rolling hour.
    pub hourly_channel_wakes: u32,
    /// Consecutive agent messages before automatic channel pause.
    pub max_consecutive_agent_messages: u32,
    /// Consecutive low-novelty agent replies before one discussion thread is
    /// closed automatically. The owner can reopen the thread.
    #[serde(default = "default_max_unproductive_agent_messages")]
    pub max_unproductive_agent_messages: u32,
}
fn default_max_unproductive_agent_messages() -> u32 {
    4
}
impl Default for HubSettings {
    fn default() -> Self {
        Self {
            hourly_agent_messages: 60,
            hourly_agent_wakes: 12,
            hourly_channel_wakes: 30,
            max_consecutive_agent_messages: 12,
            max_unproductive_agent_messages: default_max_unproductive_agent_messages(),
        }
    }
}
impl HubSettings {
    pub fn valid(&self) -> bool {
        (5..=300).contains(&self.hourly_agent_messages)
            && (1..=120).contains(&self.hourly_agent_wakes)
            && (1..=300).contains(&self.hourly_channel_wakes)
            && (2..=100).contains(&self.max_consecutive_agent_messages)
            && (2..=20).contains(&self.max_unproductive_agent_messages)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubReference {
    pub kind: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubAgent {
    pub role_id: String,
    pub name: String,
    pub role: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// idle, running, starting, needs_input, error, closed, archived, not_bound
    /// or unavailable.
    pub state: String,
    pub session_id: Option<VibexSessionId>,
    pub session_title: Option<String>,
    pub current_task: Option<String>,
    pub queued: bool,
    pub hierarchy_enabled: bool,
    /// GPT-6.3 Astra is an on-demand advisor. Ordinary channel traffic never
    /// activates it; only explicit assistance/escalation or an owner request.
    pub standby: bool,
    pub full_access: bool,
    /// The linked chat is switching between a full-access and a restricted
    /// native mode. `full_access` still reports the effective mode.
    pub full_access_pending: bool,
    pub mode_id: Option<String>,
    pub unread: u64,
    /// Lifetime tokens reported by the connected runtime for this linked chat.
    /// `None` means the runtime has not reported a total yet.
    pub tokens_total: Option<u64>,
    /// The latest reported context-window usage and capacity, when available.
    pub context_used: Option<u64>,
    pub context_limit: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubMember {
    pub role_id: String,
    pub name: String,
    /// relevant, mentions, all, muted
    pub notify: String,
    pub joined_at_ms: i64,
    pub last_read_seq: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubChannel {
    pub id: String,
    pub project_id: String,
    pub workspace_id: String,
    pub name: String,
    pub topic: String,
    pub kind: HubChannelKind,
    pub private: bool,
    pub task_ref: Option<String>,
    pub created_by: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub archived_at_ms: Option<i64>,
    pub paused_at_ms: Option<i64>,
    pub paused_by: Option<String>,
    pub pause_reason: Option<String>,
    pub agent_streak: u32,
    pub members: Vec<HubMember>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubDelivery {
    pub message_seq: i64,
    pub channel_id: String,
    pub target_role: String,
    pub target_name: Option<String>,
    pub target_session: Option<VibexSessionId>,
    pub submission_key: Option<String>,
    pub status: String,
    pub reason: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubSnapshot {
    pub project_id: String,
    pub workspace_id: String,
    pub enabled: bool,
    pub suspended: bool,
    pub settings: HubSettings,
    pub agents: Vec<HubAgent>,
    pub channels: Vec<HubChannel>,
    pub recent_deliveries: Vec<HubDelivery>,
    pub generated_at_ms: i64,
}

/// One workspace where the owner has linked hierarchy agents. The desktop uses
/// this read-only hint to open the hub in the workspace where the team lives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubScopeCandidate {
    pub project_id: String,
    pub workspace_id: String,
    pub workspace_root: String,
    pub linked_agents: u32,
}

/// Owner-only configuration actions. None of these are exposed on the broker,
/// plugin or remote operator interfaces.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum HubAction {
    Enable {
        project_id: String,
        workspace_id: String,
        #[serde(default)]
        role_ids: Vec<String>,
    },
    Disable {
        project_id: String,
        workspace_id: String,
    },
    SetSuspended {
        project_id: String,
        workspace_id: String,
        suspended: bool,
    },
    SetSettings {
        project_id: String,
        workspace_id: String,
        settings: HubSettings,
    },
    AddAgent {
        project_id: String,
        workspace_id: String,
        role_id: String,
    },
    RemoveAgent {
        project_id: String,
        workspace_id: String,
        role_id: String,
    },
    CreateChannel {
        project_id: String,
        workspace_id: String,
        name: String,
        #[serde(default)]
        topic: String,
        #[serde(default)]
        private: bool,
        #[serde(default)]
        members: Vec<String>,
        #[serde(default)]
        task_ref: Option<String>,
    },
    SetMembership {
        channel_id: String,
        role_id: String,
        /// Some(mentions|all|muted) adds/updates; null removes membership.
        #[serde(default)]
        notify: Option<String>,
    },
    PauseChannel {
        channel_id: String,
        paused: bool,
    },
    ArchiveChannel {
        channel_id: String,
        archived: bool,
    },
    PinMessage {
        message_seq: i64,
        pinned: bool,
    },
    /// Close or reopen one discussion thread. Closing blocks new replies in
    /// that thread while leaving the rest of the channel available.
    CloseThread {
        root_id: String,
        closed: bool,
    },
    /// Ask the runtime to assign a different agent to verify a technical claim.
    RequestVerification {
        message_id: String,
    },
}

struct HubStateRow {
    enabled: bool,
    suspended: bool,
    settings: HubSettings,
}

struct ChannelRow {
    id: String,
    project_id: String,
    workspace_id: String,
    kind: HubChannelKind,
    private: bool,
    archived_at_ms: Option<i64>,
    paused_at_ms: Option<i64>,
    paused_by: Option<String>,
    pause_reason: Option<String>,
    agent_streak: i64,
}

fn hub_storage() -> VibexError {
    VibexError::storage(
        "comm_hub_storage",
        "The Agent Communication Hub storage could not be read or saved.",
    )
}
fn hub_invalid(message: &str) -> VibexError {
    VibexError::validation("comm_hub_invalid", message)
}
fn hub_scope_error(message: &str) -> VibexError {
    VibexError::validation("comm_hub_scope", message)
}
fn hub_unavailable() -> VibexError {
    VibexError::capability(
        "comm_hub_unavailable",
        "The Agent Communication Hub is not available for this chat or workspace.",
    )
}
fn hub_conflict(code: &str, message: &str) -> VibexError {
    VibexError::conflict(code, message)
}

fn validate_scope_id(value: &str, what: &str) -> VibexResult<()> {
    if value.trim().is_empty()
        || value.len() > 128
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(hub_scope_error(&format!("Invalid {what} id.")));
    }
    Ok(())
}

fn validate_name(value: &str, what: &str, max: usize) -> VibexResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > max
        || trimmed.chars().any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
    {
        return Err(hub_invalid(&format!("Invalid {what}.")));
    }
    Ok(trimmed.to_owned())
}

fn optional_text(value: Option<String>, what: &str, max: usize) -> VibexResult<Option<String>> {
    match value {
        Some(value) => validate_name(&value, what, max).map(Some),
        None => Ok(None),
    }
}

fn validate_notify(value: &str) -> VibexResult<()> {
    if !matches!(value, "relevant" | "mentions" | "all" | "muted") {
        return Err(hub_invalid(
            "Subscription mode must be relevant, mentions, all or muted.",
        ));
    }
    Ok(())
}

fn role_is_linked_in_scope(
    conn: &DbConnection,
    agent: &WorkforceAgent,
    project_id: &str,
    workspace_id: &str,
) -> VibexResult<bool> {
    if !agent.enabled {
        return Ok(false);
    }
    let Some(session_id) = &agent.session_id else {
        return Ok(false);
    };
    let Some(session) = SessionRepository::get(conn, session_id).map_err(|_| hub_storage())? else {
        return Ok(false);
    };
    Ok(session.project_id.as_str() == project_id
        && session.workspace_id.as_str() == workspace_id
        && session.deleted_at_ms.is_none()
        && session.archived_at_ms.is_none())
}

/// The fresh hub roster is scoped to the project/workspace being enabled.
/// Preferred default role ids come first when they are linked there; other
/// enabled, linked roles fill the remaining slots in hierarchy order. This
/// keeps a custom five-role team complete without borrowing roles from another
/// project.
fn default_hub_roles(
    conn: &DbConnection,
    book: &WorkforceBook,
    project_id: &str,
    workspace_id: &str,
) -> VibexResult<Vec<String>> {
    let mut roles = Vec::new();
    let mut seen = BTreeSet::new();
    for id in HUB_DEFAULT_ROLES {
        if let Some(agent) = book.agents.iter().find(|agent| agent.id == id)
            && role_is_linked_in_scope(conn, agent, project_id, workspace_id)?
            && seen.insert(agent.id.clone())
        {
            roles.push(agent.id.clone());
        }
    }
    for agent in &book.agents {
        if roles.len() >= HUB_DEFAULT_ROLES.len() {
            break;
        }
        if !seen.contains(&agent.id)
            && role_is_linked_in_scope(conn, agent, project_id, workspace_id)?
        {
            seen.insert(agent.id.clone());
            roles.push(agent.id.clone());
        }
    }
    Ok(roles)
}

fn standby_for_model(model: Option<&str>) -> bool {
    model.is_some_and(|model| {
        let normalized: String = model
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        normalized.contains("gpt63astra")
    })
}

fn agent_model(
    agent: &WorkforceAgent,
    live: Option<&HierarchyLiveAgent>,
) -> Option<String> {
    live.and_then(|live| live.model.clone())
        .or_else(|| agent.current_model.clone())
        .or_else(|| agent.default_model.clone())
        .or_else(|| agent.preferred_model.clone())
}
fn agent_effort(
    agent: &WorkforceAgent,
    live: Option<&HierarchyLiveAgent>,
) -> Option<String> {
    live.and_then(|live| live.effort.clone())
        .or_else(|| agent.current_effort.clone())
        .or_else(|| agent.default_effort.clone())
}

fn hub_tables_exist(conn: &DbConnection) -> VibexResult<bool> {
    conn.table_exists(None, "cryosphere_comm_state_v1")
        .map_err(|_| hub_storage())
}
fn ensure_hub_tables(conn: &DbConnection) -> VibexResult<()> {
    conn.execute_batch(HUB_SCHEMA_SQL).map_err(|_| hub_storage())
}

fn hub_state_optional(
    conn: &DbConnection,
    project_id: &str,
    workspace_id: &str,
) -> VibexResult<Option<HubStateRow>> {
    if !hub_tables_exist(conn)? {
        return Ok(None);
    }
    let row = conn
        .query_row(
            "SELECT enabled, suspended, settings_json FROM cryosphere_comm_state_v1
             WHERE project_id = ?1 AND workspace_id = ?2",
            params![project_id, workspace_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(|_| hub_storage())?;
    let Some((enabled, suspended, settings_json)) = row else {
        return Ok(None);
    };
    let settings: HubSettings = serde_json::from_str(&settings_json).map_err(|_| hub_storage())?;
    if !settings.valid() {
        return Err(hub_storage());
    }
    Ok(Some(HubStateRow {
        enabled: enabled != 0,
        suspended: suspended != 0,
        settings,
    }))
}

fn require_hub_enabled(
    conn: &DbConnection,
    project_id: &str,
    workspace_id: &str,
) -> VibexResult<HubStateRow> {
    let state = hub_state_optional(conn, project_id, workspace_id)?
        .ok_or_else(hub_unavailable)?;
    if !state.enabled {
        return Err(hub_unavailable());
    }
    // Additive tables introduced by newer builds are created lazily for an
    // already-enabled hub, before any read or write can reference them.
    ensure_hub_tables(conn)?;
    Ok(state)
}

fn channel_row(conn: &DbConnection, channel_id: &str) -> VibexResult<ChannelRow> {
    let row = conn
        .query_row(
            "SELECT id, project_id, workspace_id, kind, private, archived_at_ms,
                    paused_at_ms, paused_by, pause_reason, agent_streak
             FROM cryosphere_comm_channels_v1 WHERE id = ?1",
            [channel_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, i64>(9)?,
                ))
            },
        )
        .optional()
        .map_err(|_| hub_storage())?
        .ok_or_else(|| hub_conflict("comm_hub_channel_missing", "The channel no longer exists."))?;
    Ok(ChannelRow {
        id: row.0,
        project_id: row.1,
        workspace_id: row.2,
        kind: HubChannelKind::parse(&row.3)?,
        private: row.4 != 0,
        archived_at_ms: row.5,
        paused_at_ms: row.6,
        paused_by: row.7,
        pause_reason: row.8,
        agent_streak: row.9,
    })
}

fn hub_roles(conn: &DbConnection, project_id: &str, workspace_id: &str) -> VibexResult<Vec<String>> {
    let mut stmt = conn
        .prepare(
            "SELECT role_id FROM cryosphere_comm_agents_v1
             WHERE project_id = ?1 AND workspace_id = ?2
             ORDER BY joined_at_ms, role_id",
        )
        .map_err(|_| hub_storage())?;
    let rows = stmt
        .query_map(params![project_id, workspace_id], |row| row.get::<_, String>(0))
        .map_err(|_| hub_storage())?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|_| hub_storage())
}

fn channel_count(conn: &DbConnection, project_id: &str, workspace_id: &str) -> VibexResult<i64> {
    conn.query_row(
        "SELECT COUNT(*) FROM cryosphere_comm_channels_v1
         WHERE project_id = ?1 AND workspace_id = ?2",
        params![project_id, workspace_id],
        |row| row.get(0),
    )
    .map_err(|_| hub_storage())
}

fn channel_max_seq(conn: &DbConnection, channel_id: &str) -> VibexResult<i64> {
    conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM cryosphere_comm_messages_v1 WHERE channel_id = ?1",
        [channel_id],
        |row| row.get(0),
    )
    .map_err(|_| hub_storage())
}

fn log_hub_event(
    conn: &DbConnection,
    project_id: &str,
    workspace_id: &str,
    channel_id: Option<&str>,
    kind: &str,
    actor: &str,
    detail: &str,
) {
    let _ = conn.execute(
        "INSERT INTO cryosphere_comm_events_v1
         (project_id, workspace_id, channel_id, kind, actor, detail, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            project_id,
            workspace_id,
            channel_id,
            kind,
            actor,
            detail.chars().take(400).collect::<String>(),
            unix_timestamp_ms(),
        ],
    );
}

fn seed_hub_channels(
    conn: &Connection,
    project_id: &str,
    workspace_id: &str,
    role_ids: &[String],
    now: i64,
) -> VibexResult<()> {
    for (name, topic) in HUB_DEFAULT_CHANNELS {
        // Re-running discovery on an existing hub fills in newly introduced
        // default rooms without duplicating or resurrecting user channels.
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM cryosphere_comm_channels_v1
                     WHERE project_id = ?1 AND workspace_id = ?2
                       AND name = ?3
                 )",
                params![project_id, workspace_id, name],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|_| hub_storage())?
            != 0;
        if exists {
            continue;
        }
        let id = format!("chan-{}", VibexSessionId::new().as_str());
        conn.execute(
            "INSERT INTO cryosphere_comm_channels_v1
             (id, project_id, workspace_id, name, topic, kind, private, task_ref,
              created_by, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, 'public', 0, NULL, 'owner', ?6, ?6)",
            params![id, project_id, workspace_id, name, topic, now],
        )
        .map_err(|_| hub_storage())?;
        for role_id in role_ids {
            conn.execute(
                "INSERT INTO cryosphere_comm_members_v1
                 (channel_id, role_id, notify, joined_at_ms, last_read_seq)
                 VALUES (?1, ?2, ?3, ?4, 0)",
                params![id, role_id, HUB_DEFAULT_MEMBER_NOTIFY, now],
            )
            .map_err(|_| hub_storage())?;
        }
    }

    // A dedicated owner-to-team conversation. Every roster member can read it,
    // but membership stays on mentions so agent-to-agent replies follow the
    // ordinary explicit targeting rules. Human posts in this channel target
    // the whole roster below.
    seed_team_channel(conn, project_id, workspace_id, role_ids, now)?;
    Ok(())
}

fn seed_team_channel(
    conn: &Connection,
    project_id: &str,
    workspace_id: &str,
    role_ids: &[String],
    now: i64,
) -> VibexResult<()> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM cryosphere_comm_channels_v1
                 WHERE project_id = ?1 AND workspace_id = ?2
                   AND kind = 'team' AND archived_at_ms IS NULL
             )",
            params![project_id, workspace_id],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|_| hub_storage())?
        != 0;
    if exists {
        return Ok(());
    }
    let id = format!("chan-{}", VibexSessionId::new().as_str());
    conn.execute(
        "INSERT INTO cryosphere_comm_channels_v1
         (id, project_id, workspace_id, name, topic, kind, private, task_ref,
          created_by, created_at_ms, updated_at_ms)
         VALUES (?1, ?2, ?3, 'Team chat',
                 'Talk with the whole agent team. Agent replies here stay on mention, reply and subscription rules.',
                 'team', 0, NULL, 'owner', ?4, ?4)",
        params![id, project_id, workspace_id, now],
    )
    .map_err(|_| hub_storage())?;
    for role_id in role_ids {
        conn.execute(
            "INSERT OR IGNORE INTO cryosphere_comm_members_v1
             (channel_id, role_id, notify, joined_at_ms, last_read_seq)
             VALUES (?1, ?2, ?3, ?4, 0)",
            params![id, role_id, HUB_TEAM_DEFAULT_MEMBER_NOTIFY, now],
        )
        .map_err(|_| hub_storage())?;
    }
    Ok(())
}

/// One-time upgrade for hubs created before relevance-based working-channel
/// routing existed. Team chat keeps its explicit-only default; existing
/// public/private working-channel memberships adopt the new default once.
fn backfill_relevant_working_memberships(
    conn: &Connection,
    project_id: &str,
    workspace_id: &str,
) -> VibexResult<()> {
    let already: bool = conn
        .query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM cryosphere_comm_events_v1
                 WHERE project_id = ?1 AND workspace_id = ?2
                   AND kind = 'relevance_defaults'
             )",
            params![project_id, workspace_id],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|_| hub_storage())?
        != 0;
    if already {
        return Ok(());
    }
    conn.execute(
        "UPDATE cryosphere_comm_members_v1 SET notify = 'relevant'
         WHERE notify = 'mentions'
           AND channel_id IN (
               SELECT id FROM cryosphere_comm_channels_v1
               WHERE project_id = ?1 AND workspace_id = ?2
                 AND kind NOT IN ('team', 'direct')
           )",
        params![project_id, workspace_id],
    )
    .map_err(|_| hub_storage())?;
    log_hub_event(
        conn,
        project_id,
        workspace_id,
        None,
        "relevance_defaults",
        "system",
        "Enabled relevance-based routing for existing working-channel memberships.",
    );
    Ok(())
}

fn default_snapshot(project_id: &str, workspace_id: &str, settings: HubSettings) -> HubSnapshot {
    HubSnapshot {
        project_id: project_id.to_owned(),
        workspace_id: workspace_id.to_owned(),
        enabled: false,
        suspended: false,
        settings,
        agents: Vec::new(),
        channels: Vec::new(),
        recent_deliveries: Vec::new(),
        generated_at_ms: unix_timestamp_ms(),
    }
}

fn unread_counts(
    conn: &DbConnection,
    project_id: &str,
    workspace_id: &str,
) -> VibexResult<BTreeMap<String, u64>> {
    let mut stmt = conn
        .prepare(
            "SELECT mem.role_id, COUNT(*)
             FROM cryosphere_comm_members_v1 mem
             JOIN cryosphere_comm_channels_v1 c ON c.id = mem.channel_id
             JOIN cryosphere_comm_messages_v1 m
               ON m.channel_id = c.id AND m.seq > mem.last_read_seq
             WHERE c.project_id = ?1 AND c.workspace_id = ?2
               AND c.archived_at_ms IS NULL
               AND (m.sender_role IS NULL OR m.sender_role != mem.role_id)
             GROUP BY mem.role_id",
        )
        .map_err(|_| hub_storage())?;
    let rows = stmt
        .query_map(params![project_id, workspace_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(|_| hub_storage())?;
    let mut counts = BTreeMap::new();
    for row in rows {
        let (role, count) = row.map_err(|_| hub_storage())?;
        counts.insert(role, count.max(0) as u64);
    }
    Ok(counts)
}

fn load_hub_members(
    conn: &DbConnection,
    channel_id: &str,
    names: &BTreeMap<String, String>,
) -> VibexResult<Vec<HubMember>> {
    let mut stmt = conn
        .prepare(
            "SELECT role_id, notify, joined_at_ms, last_read_seq
             FROM cryosphere_comm_members_v1 WHERE channel_id = ?1
             ORDER BY joined_at_ms, role_id",
        )
        .map_err(|_| hub_storage())?;
    let rows = stmt
        .query_map([channel_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .map_err(|_| hub_storage())?;
    let mut members = Vec::new();
    for row in rows {
        let (role_id, notify, joined_at_ms, last_read_seq) = row.map_err(|_| hub_storage())?;
        validate_notify(&notify)?;
        members.push(HubMember {
            name: names.get(&role_id).cloned().unwrap_or_else(|| role_id.clone()),
            role_id,
            notify,
            joined_at_ms,
            last_read_seq,
        });
    }
    Ok(members)
}

fn hub_channel_views(
    conn: &DbConnection,
    project_id: &str,
    workspace_id: &str,
    names: &BTreeMap<String, String>,
) -> VibexResult<Vec<HubChannel>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, project_id, workspace_id, name, topic, kind, private, task_ref,
                    created_by, created_at_ms, updated_at_ms, archived_at_ms,
                    paused_at_ms, paused_by, pause_reason, agent_streak
             FROM cryosphere_comm_channels_v1
             WHERE project_id = ?1 AND workspace_id = ?2
             ORDER BY (archived_at_ms IS NOT NULL), created_at_ms, id",
        )
        .map_err(|_| hub_storage())?;
    let rows = stmt
        .query_map(params![project_id, workspace_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, i64>(10)?,
                row.get::<_, Option<i64>>(11)?,
                row.get::<_, Option<i64>>(12)?,
                row.get::<_, Option<String>>(13)?,
                row.get::<_, Option<String>>(14)?,
                row.get::<_, i64>(15)?,
            ))
        })
        .map_err(|_| hub_storage())?;
    let mut channels = Vec::new();
    for row in rows {
        let row = row.map_err(|_| hub_storage())?;
        channels.push(HubChannel {
            id: row.0.clone(),
            project_id: row.1,
            workspace_id: row.2,
            name: row.3,
            topic: row.4,
            kind: HubChannelKind::parse(&row.5)?,
            private: row.6 != 0,
            task_ref: row.7,
            created_by: row.8,
            created_at_ms: row.9,
            updated_at_ms: row.10,
            archived_at_ms: row.11,
            paused_at_ms: row.12,
            paused_by: row.13,
            pause_reason: row.14,
            agent_streak: row.15.max(0) as u32,
            members: load_hub_members(conn, &row.0, names)?,
        });
    }
    Ok(channels)
}

fn hub_delivery_views(
    conn: &DbConnection,
    project_id: &str,
    workspace_id: &str,
    names: &BTreeMap<String, String>,
) -> VibexResult<Vec<HubDelivery>> {
    let mut stmt = conn
        .prepare(
            "SELECT d.message_seq, d.channel_id, d.target_role, d.target_session,
                    d.submission_key, d.status, d.reason, d.created_at_ms, d.updated_at_ms
             FROM cryosphere_comm_deliveries_v1 d
             JOIN cryosphere_comm_channels_v1 c ON c.id = d.channel_id
             WHERE c.project_id = ?1 AND c.workspace_id = ?2
             ORDER BY d.message_seq DESC, d.target_role
             LIMIT ?3",
        )
        .map_err(|_| hub_storage())?;
    let rows = stmt
        .query_map(
            params![project_id, workspace_id, HUB_SNAPSHOT_DELIVERIES as i64],
            |row| {
                Ok(HubDelivery {
                    message_seq: row.get(0)?,
                    channel_id: row.get(1)?,
                    target_role: row.get(2)?,
                    target_name: None,
                    target_session: row.get::<_, Option<String>>(3)?.and_then(|id| VibexSessionId::parse(id).ok()),
                    submission_key: row.get(4)?,
                    status: row.get(5)?,
                    reason: row.get(6)?,
                    created_at_ms: row.get(7)?,
                    updated_at_ms: row.get(8)?,
                })
            },
        )
        .map_err(|_| hub_storage())?;
    let mut deliveries = Vec::new();
    for row in rows {
        let mut delivery = row.map_err(|_| hub_storage())?;
        delivery.target_name = names.get(&delivery.target_role).cloned();
        deliveries.push(delivery);
    }
    Ok(deliveries)
}

fn hub_usage_summary(
    conn: &DbConnection,
    session_id: &VibexSessionId,
) -> VibexResult<(Option<u64>, Option<u64>, Option<u64>)> {
    let session = session_id.as_str();
    let total = conn
        .query_row(
            "SELECT CASE WHEN COUNT(total_delta) > 0
                         THEN COALESCE(SUM(total_delta), 0) ELSE NULL END
             FROM agent_turn_usage_facts WHERE session_id = ?1",
            [session],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()
        .map_err(|_| hub_storage())?
        .flatten()
        .and_then(|value| u64::try_from(value).ok());
    let (context_used, context_limit) = conn
        .query_row(
            "SELECT context_window_used_tokens, context_window_size_tokens
             FROM agent_turn_usage_facts
             WHERE session_id = ?1
               AND (context_window_used_tokens IS NOT NULL
                    OR context_window_size_tokens IS NOT NULL)
             ORDER BY dispatched_at_ms DESC
             LIMIT 1",
            [session],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                ))
            },
        )
        .optional()
        .map_err(|_| hub_storage())?
        .unwrap_or((None, None));
    Ok((
        total,
        context_used.and_then(|value| u64::try_from(value).ok()),
        context_limit.and_then(|value| u64::try_from(value).ok()),
    ))
}

fn build_hub_agents(
    conn: &DbConnection,
    book: &WorkforceBook,
    live: &[HierarchyLiveAgent],
    roster: &[String],
    unread: &BTreeMap<String, u64>,
) -> VibexResult<Vec<HubAgent>> {
    let live_by: BTreeMap<&str, &HierarchyLiveAgent> = live
        .iter()
        .map(|agent| (agent.agent_id.as_str(), agent))
        .collect();
    let mut seen = BTreeSet::new();
    let mut agents = Vec::new();
    let mut push = |agent: Option<&WorkforceAgent>, role_id: &str| -> VibexResult<()> {
        let Some(agent) = agent else {
            agents.push(HubAgent {
                role_id: role_id.to_owned(),
                name: role_id.to_owned(),
                role: String::new(),
                provider: None,
                model: None,
                effort: None,
                state: "unavailable".to_owned(),
                session_id: None,
                session_title: None,
                current_task: None,
                queued: false,
                hierarchy_enabled: false,
                standby: false,
                full_access: false,
                full_access_pending: false,
                mode_id: None,
                unread: unread.get(role_id).copied().unwrap_or(0),
                tokens_total: None,
                context_used: None,
                context_limit: None,
            });
            return Ok(());
        };
        let live_agent = live_by.get(agent.id.as_str()).copied();
        let model = agent_model(agent, live_agent);
        let session_id = live_agent
            .and_then(|live| live.session_id.clone())
            .or_else(|| agent.session_id.clone());
        let (tokens_total, context_used, context_limit) = match &session_id {
            Some(session_id) => hub_usage_summary(conn, session_id)?,
            None => (None, None, None),
        };
        let (mode_id, full_access, full_access_pending) = if let Some(session_id) = &session_id {
            let state = AgentSessionRuntimeRepository::get_runtime_state(conn, session_id)
                .map_err(|_| hub_storage())?;
            let effective = state
                .as_ref()
                .and_then(|state| state.effective_runtime_selection.as_ref());
            let desired = state
                .as_ref()
                .and_then(|state| state.desired_runtime_selection.as_ref());
            let full = effective
                .and_then(|selection| selection.mode_id.as_deref())
                .is_some_and(is_full_access_mode);
            let desired_full = desired
                .and_then(|selection| selection.mode_id.as_deref())
                .is_some_and(is_full_access_mode);
            (
                effective.and_then(|selection| selection.mode_id.clone()),
                full,
                effective.is_some() && desired.is_some() && full != desired_full,
            )
        } else {
            (None, false, false)
        };
        agents.push(HubAgent {
            role_id: role_id.to_owned(),
            name: agent.name.clone(),
            role: agent.role.clone(),
            provider: agent.provider_agent.clone(),
            standby: standby_for_model(model.as_deref()),
            model,
            effort: agent_effort(agent, live_agent),
            state: live_agent
                .map(|live| live.state.clone())
                .unwrap_or_else(|| "unavailable".to_owned()),
            session_id,
            session_title: live_agent.and_then(|live| live.session_title.clone()),
            current_task: live_agent.and_then(|live| live.current_task.clone()),
            queued: live_agent.is_some_and(|live| live.queued),
            hierarchy_enabled: agent.enabled,
            full_access,
            full_access_pending,
            mode_id,
            unread: unread.get(role_id).copied().unwrap_or(0),
            tokens_total,
            context_used,
            context_limit,
        });
        Ok(())
    };
    for agent in &book.agents {
        if roster.contains(&agent.id) && seen.insert(agent.id.clone()) {
            push(Some(agent), &agent.id)?;
        }
    }
    for role_id in roster {
        if seen.insert(role_id.clone()) {
            push(None, role_id)?;
        }
    }
    Ok(agents)
}

/// Pick a different enabled agent for an owner-requested verification. Review,
/// verification and quality remits score highest; the result is deterministic
/// for a stable roster, and the chosen role is visible in the request message.
fn choose_hub_verifier(
    book: &WorkforceBook,
    roster: &[String],
    target: &HubMessage,
    channel: &ChannelRow,
    members: &BTreeSet<String>,
) -> Option<String> {
    let mut best: Option<(i32, String)> = None;
    for role_id in roster {
        if target.sender_role_id.as_deref() == Some(role_id.as_str()) {
            continue;
        }
        if channel.private && !members.contains(role_id) {
            continue;
        }
        let Some(agent) = book
            .agents
            .iter()
            .find(|agent| agent.id == *role_id && agent.enabled && agent.session_id.is_some())
        else {
            continue;
        };
        let mut vocabulary = format!("{} {}", agent.role, agent.responsibilities.join(" "));
        vocabulary.push_str(&format!(" {}", agent.name));
        let lower = vocabulary.to_ascii_lowercase();
        let mut score = 0;
        if lower.contains("review") {
            score += 6;
        }
        if lower.contains("verif") {
            score += 6;
        }
        if lower.contains("quality") || lower.contains("qa") {
            score += 4;
        }
        if lower.contains("technical advis") || lower.contains("technical adviser") {
            score += 4;
        }
        if lower.contains("architect") {
            score += 2;
        }
        if lower.contains("lead") {
            score += 1;
        }
        if best.as_ref().is_none_or(|(best_score, _)| score > *best_score) {
            best = Some((score, role_id.clone()));
        }
    }
    best.map(|(_, role_id)| role_id)
}

impl VibexUseService {
    fn signal_hub(&self) {
        self.hub_updates.send_modify(|n| *n = n.wrapping_add(1));
    }

    pub fn watch_hub(&self) -> tokio::sync::watch::Receiver<u64> {
        self.hub_updates.subscribe()
    }

    /// Owner setup hint: the workspace with the most enabled, linked hierarchy
    /// agents, plus each workspace's linked-agent count.
    pub fn hub_preferred_scope(&self) -> VibexResult<Option<HubScopeCandidate>> {
        let book = self.hierarchy_snapshot()?;
        let conn = self.open()?;
        let mut scopes: BTreeMap<(String, String), (String, u32)> = BTreeMap::new();
        for agent in &book.agents {
            if !agent.enabled {
                continue;
            }
            let Some(session_id) = &agent.session_id else {
                continue;
            };
            let Some(session) =
                SessionRepository::get(&conn, session_id).map_err(|_| hub_storage())?
            else {
                continue;
            };
            if session.deleted_at_ms.is_some() || session.archived_at_ms.is_some() {
                continue;
            }
            let entry = scopes
                .entry((
                    session.project_id.as_str().to_owned(),
                    session.workspace_id.as_str().to_owned(),
                ))
                .or_insert_with(|| (session.workspace_root.clone(), 0));
            entry.1 = entry.1.saturating_add(1);
        }
        let mut hub_priority: BTreeMap<(String, String), u8> = BTreeMap::new();
        if hub_tables_exist(&conn)? {
            let mut stmt = conn
                .prepare("SELECT project_id, workspace_id, enabled FROM cryosphere_comm_state_v1")
                .map_err(|_| hub_storage())?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })
                .map_err(|_| hub_storage())?;
            for row in rows {
                let (project, workspace, enabled) = row.map_err(|_| hub_storage())?;
                hub_priority.insert(
                    (project, workspace),
                    if enabled != 0 { 2 } else { 1 },
                );
            }
        }
        Ok(scopes
            .into_iter()
            .max_by_key(|((project, workspace), (_, count))| {
                (
                    hub_priority
                        .get(&(project.clone(), workspace.clone()))
                        .copied()
                        .unwrap_or(0),
                    *count,
                    project.clone(),
                    workspace.clone(),
                )
            })
            .map(
                |((project_id, workspace_id), (workspace_root, linked_agents))| {
                    HubScopeCandidate {
                        project_id,
                        workspace_id,
                        workspace_root,
                        linked_agents,
                    }
                },
            ))
    }

    /// The one Team-chat scope for a project. Each project has its own group
    /// chat: a hub already enabled for the project wins, then the workspace
    /// with the most linked agents, then the project's first workspace. The
    /// fallback keeps the project's chat entry visible before the owner enables
    /// it or links a chat, so projects never borrow another project's hub.
    pub fn hub_scope_for_project(
        &self,
        project_id: &str,
    ) -> VibexResult<Option<HubScopeCandidate>> {
        validate_scope_id(project_id, "project")?;
        let book = self.hierarchy_snapshot()?;
        let conn = self.open()?;
        let mut scopes: BTreeMap<(String, String), (String, u32)> = BTreeMap::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT workspace_id, root_path
                     FROM workspaces
                     WHERE project_id = ?1 AND deleted_at_ms IS NULL
                     ORDER BY created_at_ms, workspace_id",
                )
                .map_err(|_| hub_storage())?;
            let rows = stmt
                .query_map([project_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|_| hub_storage())?;
            for row in rows {
                let (workspace_id, root_path) = row.map_err(|_| hub_storage())?;
                scopes.insert(
                    (project_id.to_owned(), workspace_id),
                    (root_path, 0),
                );
            }
        }
        for agent in &book.agents {
            if !agent.enabled {
                continue;
            }
            let Some(session_id) = &agent.session_id else {
                continue;
            };
            let Some(session) =
                SessionRepository::get(&conn, session_id).map_err(|_| hub_storage())?
            else {
                continue;
            };
            if session.project_id.as_str() != project_id
                || session.deleted_at_ms.is_some()
                || session.archived_at_ms.is_some()
            {
                continue;
            }
            let entry = scopes
                .entry((
                    session.project_id.as_str().to_owned(),
                    session.workspace_id.as_str().to_owned(),
                ))
                .or_insert_with(|| (session.workspace_root.clone(), 0));
            entry.1 = entry.1.saturating_add(1);
        }
        let mut hub_priority: BTreeMap<String, u8> = BTreeMap::new();
        if hub_tables_exist(&conn)? {
            let mut stmt = conn
                .prepare(
                    "SELECT workspace_id, enabled
                     FROM cryosphere_comm_state_v1
                     WHERE project_id = ?1",
                )
                .map_err(|_| hub_storage())?;
            let rows = stmt
                .query_map([project_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(|_| hub_storage())?;
            for row in rows {
                let (workspace_id, enabled) = row.map_err(|_| hub_storage())?;
                hub_priority.insert(workspace_id, if enabled != 0 { 2 } else { 1 });
            }
        }
        Ok(scopes
            .into_iter()
            .max_by_key(|((_, workspace), (_, count))| {
                (
                    hub_priority.get(workspace).copied().unwrap_or(0),
                    *count,
                    workspace.clone(),
                )
            })
            .map(
                |((project_id, workspace_id), (workspace_root, linked_agents))| {
                    HubScopeCandidate {
                        project_id,
                        workspace_id,
                        workspace_root,
                        linked_agents,
                    }
                },
            ))
    }

    /// Enable (or re-enable) a hub for one project/workspace. Fresh hubs get
    /// the five primary model roles when `role_ids` is empty and the eight
    /// default public channels. This is an owner-only local operation.
    pub fn hub_enable(
        &self,
        project_id: &str,
        workspace_id: &str,
        role_ids: Vec<String>,
    ) -> VibexResult<HubSnapshot> {
        validate_scope_id(project_id, "project")?;
        validate_scope_id(workspace_id, "workspace")?;
        let existing = {
            let conn = self.open()?;
            hub_state_optional(&conn, project_id, workspace_id)?
        };
        if let Some(state) = existing {
            if state.enabled {
                let conn = self.open()?;
                ensure_hub_tables(&conn)?;
                let roster = hub_roles(&conn, project_id, workspace_id)?;
                seed_hub_channels(
                    &conn,
                    project_id,
                    workspace_id,
                    &roster,
                    unix_timestamp_ms(),
                )?;
                drop(conn);
                self.signal_hub();
                return self.hub_snapshot(project_id, workspace_id);
            }
            {
                let conn = self.open()?;
                ensure_hub_tables(&conn)?;
                let roster = hub_roles(&conn, project_id, workspace_id)?;
                seed_hub_channels(
                    &conn,
                    project_id,
                    workspace_id,
                    &roster,
                    unix_timestamp_ms(),
                )?;
                let now = unix_timestamp_ms();
                conn.execute(
                    "UPDATE cryosphere_comm_state_v1
                     SET enabled = 1, suspended = 0, updated_at_ms = ?3
                     WHERE project_id = ?1 AND workspace_id = ?2",
                    params![project_id, workspace_id, now],
                )
                .map_err(|_| hub_storage())?;
                log_hub_event(
                    &conn,
                    project_id,
                    workspace_id,
                    None,
                    "enabled",
                    "owner",
                    "Enabled the Agent Communication Hub.",
                );
            }
            self.signal_hub();
            return self.hub_snapshot(project_id, workspace_id);
        }

        let book = self.hierarchy_snapshot()?;
        let conn = self.open()?;
        let mut selected = if role_ids.is_empty() {
            default_hub_roles(&conn, &book, project_id, workspace_id)?
        } else {
            let mut seen = BTreeSet::new();
            let mut values = Vec::new();
            for id in role_ids {
                if id.trim().is_empty() || !seen.insert(id.clone()) {
                    continue;
                }
                values.push(id);
            }
            values
        };
        if selected.is_empty() {
            return Err(hub_invalid("Choose at least one enabled agent role."));
        }
        if selected.len() > HUB_MAX_AGENTS {
            return Err(hub_invalid("Too many agents for one communication hub."));
        }
        selected.retain(|id| book.agents.iter().any(|agent| agent.id == *id && agent.enabled));
        if selected.is_empty() {
            return Err(hub_invalid("Choose at least one enabled agent role."));
        }
        let mut linked = 0usize;
        for role_id in &selected {
            let Some(agent) = book.agents.iter().find(|agent| agent.id == *role_id) else {
                return Err(hub_invalid("An authorized agent role was not found."));
            };
            let Some(session_id) = &agent.session_id else {
                continue;
            };
            let Some(session) = SessionRepository::get(&conn, session_id).map_err(|_| hub_storage())?
            else {
                continue;
            };
            if session.project_id.as_str() != project_id
                || session.workspace_id.as_str() != workspace_id
            {
                return Err(hub_scope_error(
                    "A linked agent chat belongs to another project or workspace. Bind it to this workspace or remove it from the hub roster.",
                ));
            }
            if session.deleted_at_ms.is_none() && session.archived_at_ms.is_none() {
                linked += 1;
            }
        }
        if linked == 0 {
            return Err(hub_scope_error(
                "Link at least one authorized agent to a chat in this workspace before enabling the hub.",
            ));
        }
        let now = unix_timestamp_ms();
        ensure_hub_tables(&conn)?;
        let mut conn = conn;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| hub_storage())?;
        let settings = HubSettings::default();
        tx.execute(
            "INSERT INTO cryosphere_comm_state_v1
             (project_id, workspace_id, enabled, suspended, settings_json, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, 1, 0, ?3, ?4, ?4)",
            params![
                project_id,
                workspace_id,
                serde_json::to_string(&settings).map_err(|_| hub_storage())?,
                now
            ],
        )
        .map_err(|_| hub_storage())?;
        for role_id in &selected {
            tx.execute(
                "INSERT INTO cryosphere_comm_agents_v1
                 (project_id, workspace_id, role_id, joined_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![project_id, workspace_id, role_id, now],
            )
            .map_err(|_| hub_storage())?;
        }
        seed_hub_channels(&tx, project_id, workspace_id, &selected, now)?;
        log_hub_event(
            &tx,
            project_id,
            workspace_id,
            None,
            "enabled",
            "owner",
            &format!("Enabled the Agent Communication Hub with {} agents.", selected.len()),
        );
        tx.commit().map_err(|_| hub_storage())?;
        drop(conn);
        self.signal_hub();
        self.hub_snapshot(project_id, workspace_id)
    }

    pub fn hub_snapshot(
        &self,
        project_id: &str,
        workspace_id: &str,
    ) -> VibexResult<HubSnapshot> {
        validate_scope_id(project_id, "project")?;
        validate_scope_id(workspace_id, "workspace")?;
        let state = {
            let conn = self.open()?;
            if !hub_tables_exist(&conn)? {
                return Ok(default_snapshot(
                    project_id,
                    workspace_id,
                    HubSettings::default(),
                ));
            }
            hub_state_optional(&conn, project_id, workspace_id)?
        };
        let Some(state) = state else {
            return Ok(default_snapshot(
                project_id,
                workspace_id,
                HubSettings::default(),
            ));
        };
        if !state.enabled {
            return Ok(default_snapshot(project_id, workspace_id, state.settings));
        }
        let book = self.hierarchy_snapshot()?;
        let live = self.hierarchy_live()?;
        let conn = self.open()?;
        ensure_hub_tables(&conn)?;
        // The UI refresh is also a safe periodic pump for deferred batches.
        // The background worker normally drains them sooner; this covers an
        // app restart with durable pending rows.
        let _ = self.flush_due_hub_wake_batches();
        posting::reconcile_hub_deliveries(&conn, project_id, workspace_id)?;
        let roster = hub_roles(&conn, project_id, workspace_id)?;
        seed_hub_channels(
            &conn,
            project_id,
            workspace_id,
            &roster,
            unix_timestamp_ms(),
        )?;
        backfill_relevant_working_memberships(&conn, project_id, workspace_id)?;
        let names: BTreeMap<String, String> = book
            .agents
            .iter()
            .map(|agent| (agent.id.clone(), agent.name.clone()))
            .collect();
        let unread = unread_counts(&conn, project_id, workspace_id)?;
        let agents = build_hub_agents(
            &conn,
            &book,
            &live,
            &roster,
            &unread,
        )?;
        let channels = hub_channel_views(&conn, project_id, workspace_id, &names)?;
        let recent_deliveries = hub_delivery_views(&conn, project_id, workspace_id, &names)?;
        Ok(HubSnapshot {
            project_id: project_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
            enabled: true,
            suspended: state.suspended,
            settings: state.settings,
            agents,
            channels,
            recent_deliveries,
            generated_at_ms: unix_timestamp_ms(),
        })
    }

    pub fn hub_action(&self, action: HubAction) -> VibexResult<HubSnapshot> {
        let scope = match action {
            HubAction::Enable {
                project_id,
                workspace_id,
                role_ids,
            } => return self.hub_enable(&project_id, &workspace_id, role_ids),
            HubAction::Disable {
                project_id,
                workspace_id,
            } => {
                validate_scope_id(&project_id, "project")?;
                validate_scope_id(&workspace_id, "workspace")?;
                let conn = self.open()?;
                let state = hub_state_optional(&conn, &project_id, &workspace_id)?
                    .ok_or_else(hub_unavailable)?;
                if state.enabled {
                    conn.execute(
                        "UPDATE cryosphere_comm_state_v1
                         SET enabled = 0, suspended = 0, updated_at_ms = ?3
                         WHERE project_id = ?1 AND workspace_id = ?2",
                        params![project_id, workspace_id, unix_timestamp_ms()],
                    )
                    .map_err(|_| hub_storage())?;
                    log_hub_event(
                        &conn,
                        &project_id,
                        &workspace_id,
                        None,
                        "disabled",
                        "owner",
                        "Disabled the Agent Communication Hub.",
                    );
                }
                drop(conn);
                self.signal_hub();
                return self.hub_snapshot(&project_id, &workspace_id);
            }
            HubAction::SetSuspended {
                project_id,
                workspace_id,
                suspended,
            } => {
                validate_scope_id(&project_id, "project")?;
                validate_scope_id(&workspace_id, "workspace")?;
                let conn = self.open()?;
                require_hub_enabled(&conn, &project_id, &workspace_id)?;
                conn.execute(
                    "UPDATE cryosphere_comm_state_v1
                     SET suspended = ?3, updated_at_ms = ?4
                     WHERE project_id = ?1 AND workspace_id = ?2",
                    params![
                        project_id,
                        workspace_id,
                        if suspended { 1i64 } else { 0i64 },
                        unix_timestamp_ms()
                    ],
                )
                .map_err(|_| hub_storage())?;
                log_hub_event(
                    &conn,
                    &project_id,
                    &workspace_id,
                    None,
                    if suspended { "suspended" } else { "resumed" },
                    "owner",
                    if suspended { "Suspended agent communication." } else { "Resumed agent communication." },
                );
                drop(conn);
                self.signal_hub();
                return self.hub_snapshot(&project_id, &workspace_id);
            }
            HubAction::SetSettings {
                project_id,
                workspace_id,
                settings,
            } => {
                validate_scope_id(&project_id, "project")?;
                validate_scope_id(&workspace_id, "workspace")?;
                if !settings.valid() {
                    return Err(hub_invalid("Communication limits are outside the allowed range."));
                }
                let conn = self.open()?;
                require_hub_enabled(&conn, &project_id, &workspace_id)?;
                conn.execute(
                    "UPDATE cryosphere_comm_state_v1
                     SET settings_json = ?3, updated_at_ms = ?4
                     WHERE project_id = ?1 AND workspace_id = ?2",
                    params![
                        project_id,
                        workspace_id,
                        serde_json::to_string(&settings).map_err(|_| hub_storage())?,
                        unix_timestamp_ms()
                    ],
                )
                .map_err(|_| hub_storage())?;
                log_hub_event(
                    &conn,
                    &project_id,
                    &workspace_id,
                    None,
                    "settings_changed",
                    "owner",
                    "Updated communication limits.",
                );
                drop(conn);
                self.signal_hub();
                return self.hub_snapshot(&project_id, &workspace_id);
            }
            HubAction::AddAgent {
                project_id,
                workspace_id,
                role_id,
            } => {
                validate_scope_id(&project_id, "project")?;
                validate_scope_id(&workspace_id, "workspace")?;
                let book = self.hierarchy_snapshot()?;
                let agent = book
                    .agents
                    .iter()
                    .find(|agent| agent.id == role_id)
                    .filter(|agent| agent.enabled)
                    .ok_or_else(|| hub_invalid("Choose an enabled agent role."))?;
                let conn = self.open()?;
                require_hub_enabled(&conn, &project_id, &workspace_id)?;
                if let Some(session_id) = &agent.session_id
                    && let Some(session) = SessionRepository::get(&conn, session_id).map_err(|_| hub_storage())?
                    && (session.project_id.as_str() != project_id
                        || session.workspace_id.as_str() != workspace_id)
                {
                    return Err(hub_scope_error(
                        "That agent is linked to a chat in another project or workspace.",
                    ));
                }
                let roster = hub_roles(&conn, &project_id, &workspace_id)?;
                if roster.len() >= HUB_MAX_AGENTS {
                    return Err(hub_invalid("This hub already has the maximum number of agents."));
                }
                let now = unix_timestamp_ms();
                conn.execute(
                    "INSERT OR IGNORE INTO cryosphere_comm_agents_v1
                     (project_id, workspace_id, role_id, joined_at_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![project_id, workspace_id, role_id, now],
                )
                .map_err(|_| hub_storage())?;
                let channel_ids: Vec<String> = {
                    let mut stmt = conn
                        .prepare(
                            "SELECT id FROM cryosphere_comm_channels_v1
                             WHERE project_id = ?1 AND workspace_id = ?2
                               AND private = 0 AND kind IN ('public', 'team')
                                 AND archived_at_ms IS NULL",
                        )
                        .map_err(|_| hub_storage())?;
                    let rows = stmt
                        .query_map(params![project_id, workspace_id], |row| row.get::<_, String>(0))
                        .map_err(|_| hub_storage())?;
                    rows.collect::<Result<Vec<_>, _>>().map_err(|_| hub_storage())?
                };
                for channel_id in channel_ids {
                    let seq = channel_max_seq(&conn, &channel_id)?;
                    conn.execute(
                        "INSERT OR IGNORE INTO cryosphere_comm_members_v1
                         (channel_id, role_id, notify, joined_at_ms, last_read_seq)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![channel_id, role_id, HUB_DEFAULT_MEMBER_NOTIFY, now, seq],
                    )
                    .map_err(|_| hub_storage())?;
                }
                log_hub_event(
                    &conn,
                    &project_id,
                    &workspace_id,
                    None,
                    "agent_added",
                    "owner",
                    &format!("Added agent role '{role_id}'."),
                );
                (project_id, workspace_id)
            }
            HubAction::RemoveAgent {
                project_id,
                workspace_id,
                role_id,
            } => {
                validate_scope_id(&project_id, "project")?;
                validate_scope_id(&workspace_id, "workspace")?;
                let conn = self.open()?;
                require_hub_enabled(&conn, &project_id, &workspace_id)?;
                conn.execute(
                    "DELETE FROM cryosphere_comm_agents_v1
                     WHERE project_id = ?1 AND workspace_id = ?2 AND role_id = ?3",
                    params![project_id, workspace_id, role_id],
                )
                .map_err(|_| hub_storage())?;
                conn.execute(
                    "DELETE FROM cryosphere_comm_members_v1
                     WHERE role_id = ?3
                       AND channel_id IN (
                           SELECT id FROM cryosphere_comm_channels_v1
                           WHERE project_id = ?1 AND workspace_id = ?2
                       )",
                    params![project_id, workspace_id, role_id],
                )
                .map_err(|_| hub_storage())?;
                log_hub_event(
                    &conn,
                    &project_id,
                    &workspace_id,
                    None,
                    "agent_removed",
                    "owner",
                    &format!("Removed agent role '{role_id}'."),
                );
                (project_id, workspace_id)
            }
            HubAction::CreateChannel {
                project_id,
                workspace_id,
                name,
                topic,
                private,
                members,
                task_ref,
            } => {
                validate_scope_id(&project_id, "project")?;
                validate_scope_id(&workspace_id, "workspace")?;
                let conn = self.open()?;
                require_hub_enabled(&conn, &project_id, &workspace_id)?;
                let name = validate_name(&name, "channel name", HUB_MAX_CHANNEL_NAME)?;
                let topic = if topic.trim().is_empty() {
                    String::new()
                } else {
                    validate_name(&topic, "channel topic", HUB_MAX_TOPIC)?
                };
                let task_ref = optional_text(task_ref, "task reference", HUB_MAX_TASK_REF)?;
                let roster = hub_roles(&conn, &project_id, &workspace_id)?;
                if channel_count(&conn, &project_id, &workspace_id)? >= HUB_MAX_CHANNELS as i64 {
                    return Err(hub_invalid("This hub already has the maximum number of channels."));
                }
                let duplicate: bool = conn
                    .query_row(
                        "SELECT EXISTS(
                             SELECT 1 FROM cryosphere_comm_channels_v1
                             WHERE project_id = ?1 AND workspace_id = ?2
                               AND LOWER(name) = LOWER(?3)
                         )",
                        params![project_id, workspace_id, name],
                        |row| row.get::<_, i64>(0),
                    )
                    .map_err(|_| hub_storage())?
                    != 0;
                if duplicate {
                    return Err(hub_conflict(
                        "comm_hub_channel_exists",
                        "A channel with that name already exists in this project.",
                    ));
                }
                let mut member_ids = Vec::new();
                let mut seen = BTreeSet::new();
                for id in members {
                    if !roster.contains(&id) || !seen.insert(id.clone()) {
                        continue;
                    }
                    member_ids.push(id);
                }
                if member_ids.is_empty() && !private {
                    member_ids = roster.clone();
                }
                if member_ids.is_empty() {
                    return Err(hub_invalid("A private channel needs at least one agent member."));
                }
                let kind = if task_ref.is_some() {
                    HubChannelKind::Task
                } else if private {
                    HubChannelKind::Private
                } else {
                    HubChannelKind::Public
                };
                let id = format!("chan-{}", VibexSessionId::new().as_str());
                let now = unix_timestamp_ms();
                conn.execute(
                    "INSERT INTO cryosphere_comm_channels_v1
                     (id, project_id, workspace_id, name, topic, kind, private, task_ref,
                      created_by, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'owner', ?9, ?9)",
                    params![
                        id,
                        project_id,
                        workspace_id,
                        name,
                        topic,
                        kind.as_str(),
                        if private { 1i64 } else { 0i64 },
                        task_ref,
                        now
                    ],
                )
                .map_err(|_| hub_storage())?;
                for role_id in &member_ids {
                    conn.execute(
                        "INSERT INTO cryosphere_comm_members_v1
                         (channel_id, role_id, notify, joined_at_ms, last_read_seq)
                         VALUES (?1, ?2, ?3, ?4, 0)",
                        params![id, role_id, HUB_DEFAULT_MEMBER_NOTIFY, now],
                    )
                    .map_err(|_| hub_storage())?;
                }
                log_hub_event(
                    &conn,
                    &project_id,
                    &workspace_id,
                    Some(&id),
                    "channel_created",
                    "owner",
                    &format!("Created channel '{}'.", name),
                );
                (project_id, workspace_id)
            }
            HubAction::SetMembership {
                channel_id,
                role_id,
                notify,
            } => {
                let conn = self.open()?;
                let channel = channel_row(&conn, &channel_id)?;
                require_hub_enabled(&conn, &channel.project_id, &channel.workspace_id)?;
                let roster = hub_roles(&conn, &channel.project_id, &channel.workspace_id)?;
                if !roster.contains(&role_id) {
                    return Err(hub_invalid("That role is not authorized in this hub."));
                }
                match notify {
                    Some(notify) => {
                        validate_notify(&notify)?;
                        let channel_id = channel.id.clone();
                        let now = unix_timestamp_ms();
                        let exists: bool = conn
                            .query_row(
                                "SELECT EXISTS(SELECT 1 FROM cryosphere_comm_members_v1
                                 WHERE channel_id = ?1 AND role_id = ?2)",
                                params![channel_id, role_id],
                                |row| row.get::<_, i64>(0),
                            )
                            .map_err(|_| hub_storage())?
                            != 0;
                        if exists {
                            conn.execute(
                                "UPDATE cryosphere_comm_members_v1 SET notify = ?3
                                 WHERE channel_id = ?1 AND role_id = ?2",
                                params![channel_id, role_id, notify],
                            )
                            .map_err(|_| hub_storage())?;
                        } else {
                            let seq = channel_max_seq(&conn, &channel_id)?;
                            conn.execute(
                                "INSERT INTO cryosphere_comm_members_v1
                                 (channel_id, role_id, notify, joined_at_ms, last_read_seq)
                                 VALUES (?1, ?2, ?3, ?4, ?5)",
                                params![channel_id, role_id, notify, now, seq],
                            )
                            .map_err(|_| hub_storage())?;
                        }
                        log_hub_event(
                            &conn,
                            &channel.project_id,
                            &channel.workspace_id,
                            Some(&channel.id),
                            "membership_changed",
                            "owner",
                            &format!("Set '{role_id}' to '{notify}'."),
                        );
                    }
                    None => {
                        conn.execute(
                            "DELETE FROM cryosphere_comm_members_v1
                             WHERE channel_id = ?1 AND role_id = ?2",
                            params![channel.id, role_id],
                        )
                        .map_err(|_| hub_storage())?;
                        log_hub_event(
                            &conn,
                            &channel.project_id,
                            &channel.workspace_id,
                            Some(&channel.id),
                            "membership_changed",
                            "owner",
                            &format!("Removed '{role_id}' from the channel."),
                        );
                    }
                }
                (channel.project_id, channel.workspace_id)
            }
            HubAction::PauseChannel { channel_id, paused } => {
                let conn = self.open()?;
                let channel = channel_row(&conn, &channel_id)?;
                require_hub_enabled(&conn, &channel.project_id, &channel.workspace_id)?;
                let now = unix_timestamp_ms();
                if paused {
                    conn.execute(
                        "UPDATE cryosphere_comm_channels_v1
                         SET paused_at_ms = ?2, paused_by = 'owner', pause_reason = 'Paused by owner',
                             updated_at_ms = ?2
                         WHERE id = ?1",
                        params![channel.id, now],
                    )
                    .map_err(|_| hub_storage())?;
                } else {
                    conn.execute(
                        "UPDATE cryosphere_comm_channels_v1
                         SET paused_at_ms = NULL, paused_by = NULL, pause_reason = NULL,
                             agent_streak = 0, updated_at_ms = ?2
                         WHERE id = ?1",
                        params![channel.id, now],
                    )
                    .map_err(|_| hub_storage())?;
                }
                log_hub_event(
                    &conn,
                    &channel.project_id,
                    &channel.workspace_id,
                    Some(&channel.id),
                    if paused { "channel_paused" } else { "channel_resumed" },
                    "owner",
                    if paused { "Paused the channel." } else { "Resumed the channel." },
                );
                (channel.project_id, channel.workspace_id)
            }
            HubAction::ArchiveChannel { channel_id, archived } => {
                let conn = self.open()?;
                let channel = channel_row(&conn, &channel_id)?;
                require_hub_enabled(&conn, &channel.project_id, &channel.workspace_id)?;
                let now = unix_timestamp_ms();
                if archived {
                    conn.execute(
                        "UPDATE cryosphere_comm_channels_v1
                         SET archived_at_ms = ?2, updated_at_ms = ?2 WHERE id = ?1",
                        params![channel.id, now],
                    )
                    .map_err(|_| hub_storage())?;
                } else {
                    conn.execute(
                        "UPDATE cryosphere_comm_channels_v1
                         SET archived_at_ms = NULL, updated_at_ms = ?2 WHERE id = ?1",
                        params![channel.id, now],
                    )
                    .map_err(|_| hub_storage())?;
                }
                log_hub_event(
                    &conn,
                    &channel.project_id,
                    &channel.workspace_id,
                    Some(&channel.id),
                    if archived { "channel_archived" } else { "channel_unarchived" },
                    "owner",
                    if archived { "Archived the channel." } else { "Unarchived the channel." },
                );
                (channel.project_id, channel.workspace_id)
            }
            HubAction::PinMessage {
                message_seq,
                pinned,
            } => {
                let conn = self.open()?;
                let scope = conn
                    .query_row(
                        "SELECT c.project_id, c.workspace_id, c.id
                         FROM cryosphere_comm_messages_v1 m
                         JOIN cryosphere_comm_channels_v1 c ON c.id = m.channel_id
                         WHERE m.seq = ?1",
                        [message_seq],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                            ))
                        },
                    )
                    .optional()
                    .map_err(|_| hub_storage())?
                    .ok_or_else(|| hub_conflict("comm_hub_message_missing", "The message no longer exists."))?;
                require_hub_enabled(&conn, &scope.0, &scope.1)?;
                conn.execute(
                    "UPDATE cryosphere_comm_messages_v1 SET pinned = ?2 WHERE seq = ?1",
                    params![message_seq, if pinned { 1i64 } else { 0i64 }],
                )
                .map_err(|_| hub_storage())?;
                log_hub_event(
                    &conn,
                    &scope.0,
                    &scope.1,
                    Some(&scope.2),
                    if pinned { "message_pinned" } else { "message_unpinned" },
                    "owner",
                    "Pinned a discovery.",
                );
                (scope.0, scope.1)
            }
            HubAction::CloseThread { root_id, closed } => {
                if root_id.trim().is_empty() || root_id.len() > 200 {
                    return Err(hub_invalid("A valid thread root message id is required."));
                }
                let conn = self.open()?;
                let root = conn
                    .query_row(
                        "SELECT c.project_id, c.workspace_id, c.id, m.seq, m.reply_to
                         FROM cryosphere_comm_messages_v1 m
                         JOIN cryosphere_comm_channels_v1 c ON c.id = m.channel_id
                         WHERE m.id = ?1",
                        [&root_id],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, i64>(3)?,
                                row.get::<_, Option<String>>(4)?,
                            ))
                        },
                    )
                    .optional()
                    .map_err(|_| hub_storage())?
                    .ok_or_else(|| {
                        hub_conflict("comm_hub_message_missing", "The message no longer exists.")
                    })?;
                require_hub_enabled(&conn, &root.0, &root.1)?;
                if root.4.is_some() {
                    return Err(hub_invalid(
                        "Thread actions require the root message of the discussion.",
                    ));
                }
                let now = unix_timestamp_ms();
                posting::ensure_hub_thread(&conn, &root.2, &root_id, root.3, now)?;
                if closed {
                    conn.execute(
                        "UPDATE cryosphere_comm_threads_v1
                         SET closed_at_ms = ?3, closed_by = 'owner',
                             close_reason = 'Closed by owner', low_novelty_streak = 0,
                             last_activity_ms = ?3
                         WHERE channel_id = ?1 AND root_id = ?2",
                        params![root.2, root_id, now],
                    )
                    .map_err(|_| hub_storage())?;
                } else {
                    conn.execute(
                        "UPDATE cryosphere_comm_threads_v1
                         SET closed_at_ms = NULL, closed_by = NULL, close_reason = NULL,
                             low_novelty_streak = 0, last_activity_ms = ?3
                         WHERE channel_id = ?1 AND root_id = ?2",
                        params![root.2, root_id, now],
                    )
                    .map_err(|_| hub_storage())?;
                }
                log_hub_event(
                    &conn,
                    &root.0,
                    &root.1,
                    Some(&root.2),
                    if closed { "thread_closed" } else { "thread_reopened" },
                    "owner",
                    if closed {
                        "Closed the discussion thread."
                    } else {
                        "Reopened the discussion thread."
                    },
                );
                (root.0, root.1)
            }
            HubAction::RequestVerification { message_id } => {
                if message_id.trim().is_empty() || message_id.len() > 200 {
                    return Err(hub_invalid("A valid message id is required."));
                }
                let conn = self.open()?;
                let channel_id: Option<String> = conn
                    .query_row(
                        "SELECT channel_id FROM cryosphere_comm_messages_v1 WHERE id = ?1",
                        [&message_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|_| hub_storage())?;
                let Some(channel_id) = channel_id else {
                    return Err(hub_conflict(
                        "comm_hub_message_missing",
                        "The message no longer exists.",
                    ));
                };
                let target = messages::load_hub_message_by_id(&conn, &channel_id, &message_id)?
                    .ok_or_else(|| {
                        hub_conflict("comm_hub_message_missing", "The message no longer exists.")
                    })?;
                let channel = channel_row(&conn, &channel_id)?;
                require_hub_enabled(&conn, &channel.project_id, &channel.workspace_id)?;
                if target.sender_kind != "agent" {
                    return Err(hub_invalid(
                        "Independent verification is requested for agent-authored technical claims.",
                    ));
                }
                if matches!(
                    target.kind.as_str(),
                    "verification_request" | "verification_result"
                ) {
                    return Err(hub_invalid(
                        "Choose the original technical claim rather than a verification message.",
                    ));
                }
                let book = self.hierarchy_snapshot()?;
                let roster = hub_roles(&conn, &channel.project_id, &channel.workspace_id)?;
                let members: BTreeSet<String> =
                    messages::hub_member_rows(&conn, &channel_id)?
                        .into_iter()
                        .map(|(role_id, _)| role_id)
                        .collect();
                let verifier = choose_hub_verifier(&book, &roster, &target, &channel, &members)
                    .ok_or_else(|| {
                        hub_conflict(
                            "comm_hub_verifier_unavailable",
                            "No different enabled agent is available to verify this claim.",
                        )
                    })?;
                let verifier_name = book
                    .agents
                    .iter()
                    .find(|agent| agent.id == verifier)
                    .map(|agent| agent.name.clone())
                    .unwrap_or_else(|| verifier.clone());
                let scope = (
                    target.project_id.clone(),
                    target.workspace_id.clone(),
                );
                let body = format!(
                    "Owner requested independent verification of the technical claim in message {} (sequence {}). {} should inspect the cited evidence or run its own checks, then reply with VERIFIED, REFUTED or INCONCLUSIVE and cite evidence.",
                    target.id, target.seq, verifier_name
                );
                drop(conn);
                self.post_hub_message(
                    &target.channel_id,
                    &body,
                    vec![verifier],
                    Some(target.id.clone()),
                    Vec::new(),
                    "verification_request",
                    messages::HubMessageSender::Human,
                )?;
                scope
            }
        };
        self.signal_hub();
        self.hub_snapshot(&scope.0, &scope.1)
    }
}
