//! Local owner policy. The model can request an assessment of its own chat.
//! Only the desktop owner can create rules, authorize a target or reset a review.
use super::*;
use chrono::{Datelike, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use vibex_core::{
    PlanStepStatus, RuntimeOptionAvailability, RuntimeSelectionInteraction, SessionRuntimeOption,
    SessionRuntimeOptionCatalog, SessionRuntimeSelectionStatus,
    SetDesiredAgentSessionRuntimeRequest, TimelinePayload, TimelinePayloadDepth,
};
use vibex_db::{AgentUsageRepository, RuntimeBindingRepository, VibexUseBudgetRepository};

pub(super) const TOOL: &str = "cryosphere_request_adjustment";
pub(super) fn definition() -> VibexUseToolDefinition {
    VibexUseToolDefinition{
        name:TOOL.into(),
        description:"Request a review of your own model or reasoning. Explain the obstacle or recent progress. The owner controls the options. A request does not guarantee a change.".into(),
        input_schema:serde_json::json!({"type":"object","additionalProperties":false,"required":["direction","reason"],"properties":{"direction":{"type":"string","enum":["deeper","lighter","different_model","help"]},"reason":{"type":"string","minLength":20,"maxLength":280}}}),
    }
}
fn unavailable() -> VibexError {
    VibexError::conflict(
        "adaptive_unavailable",
        "Check the chat, current model and permissions. Open Model settings to review again.",
    )
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Disabled,
    #[default]
    Recommendation,
    Automatic,
    Economy,
}
impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disabled => "Disabled",
            Self::Recommendation => "Recommendation",
            Self::Automatic => "Automatic",
            Self::Economy => "Adaptive Economy",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Deeper,
    Lighter,
    DifferentModel,
    Help,
    Preferred,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    direction: Direction,
    reason: String,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub mode: Mode,
    pub locked: bool,
    pub increase: bool,
    pub decrease: bool,
    pub models: Vec<String>,
    #[serde(default)]
    pub source: Option<String>,
    pub minimum: u8,
    pub maximum: u8,
    pub preferred: Option<u8>,
    pub cooldown_minutes: u16,
    pub switches: u8,
    pub adjustments: u8,
    pub daily: u64,
    pub monthly: u64,
    #[serde(default)]
    pub agent_daily: u64,
    #[serde(default)]
    pub agent_monthly: u64,
    pub concurrent: u8,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            mode: Mode::Recommendation,
            locked: false,
            increase: false,
            decrease: false,
            models: vec![],
            source: None,
            minimum: 0,
            maximum: 4,
            preferred: None,
            cooldown_minutes: 10,
            switches: 2,
            adjustments: 4,
            daily: 0,
            monthly: 0,
            agent_daily: 0,
            agent_monthly: 0,
            concurrent: 2,
        }
    }
}
impl Policy {
    fn valid(&self) -> bool {
        self.minimum <= self.maximum
            && self.maximum <= 4
            && self
                .preferred
                .is_none_or(|v| v >= self.minimum && v <= self.maximum)
            && self.cooldown_minutes <= 1440
            && self.switches <= 8
            && self.adjustments <= 12
            && (1..=16).contains(&self.concurrent)
            && self.models.len() <= 12
            && self
                .models
                .iter()
                .all(|id| !id.is_empty() && id.len() <= 160 && !id.chars().any(char::is_control))
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Global,
    Project,
    Agent,
    Chat,
}
fn key(scope: Scope, s: &AgentSession) -> String {
    match scope {
        Scope::Global => "global".into(),
        Scope::Project => format!("project:{}", s.project_id),
        Scope::Agent => format!("agent:{}", s.agent_id),
        Scope::Chat => format!("chat:{}", s.id),
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub session: VibexSessionId,
    pub at: i64,
    pub direction: Direction,
    pub reason: String,
    pub before: String,
    pub after: String,
    pub status: String,
    pub warning: String,
    pub evidence: String,
    #[serde(default)]
    pub handoff: Vec<String>,
    pub changes_model: bool,
    pub changes_effort: bool,
    assignment: i64,
    sequence: i64,
    progress: u32,
    revision: i64,
    catalog: i64,
    target_model: Option<String>,
    pub(super) effort: Option<String>,
    fingerprint: String,
    /// The scope the owner approved. Older ledgers leave these empty, in which
    /// case the fingerprint and current-binding checks remain authoritative.
    #[serde(default)]
    project: String,
    #[serde(default)]
    workspace: String,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    binding: String,
    #[serde(default)]
    source: String,
    /// Effective policy at proposal time. A narrower or wider policy edit that
    /// changes what this chat is allowed to do invalidates the proposal.
    #[serde(default)]
    policy: String,
    automatic: bool,
}
impl Entry {
    pub fn needs_guidance(&self) -> bool {
        self.status == "Needs guidance"
    }
    pub fn pending(&self) -> bool {
        matches!(
            self.status.as_str(),
            "Review" | "Waiting for idle" | "Check configuration"
        )
    }
    fn counted(&self) -> bool {
        matches!(
            self.status.as_str(),
            "Applying" | "Applied" | "Failed" | "Check configuration"
        )
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Book {
    rules: BTreeMap<String, Policy>,
    pub events: Vec<Entry>,
    pub revision: u64,
}
impl Book {
    pub fn policy(&self, s: &AgentSession, scope: Scope) -> Policy {
        let mut result = Policy::default();
        let mut locked = false;
        for level in [Scope::Global, Scope::Project, Scope::Agent, Scope::Chat] {
            if let Some(p) = self.rules.get(&key(level, s)) {
                result = p.clone();
                locked |= p.locked;
            }
            if level == scope {
                break;
            }
        }
        result.locked = locked;
        result
    }
    pub fn override_exists(&self, s: &AgentSession, scope: Scope) -> bool {
        self.rules.contains_key(&key(scope, s))
    }
    pub fn pending(&self, id: &VibexSessionId) -> Option<&Entry> {
        self.events
            .iter()
            .rev()
            .find(|e| e.session == *id && (e.pending() || e.needs_guidance()))
    }
    pub(super) fn load(db: &DbConnection) -> VibexResult<Self> {
        if !db
            .table_exists(None, "cryosphere_adaptive_v1")
            .map_err(|_| unavailable())?
        {
            return Ok(Self::default());
        }
        let data: String = db
            .query_row(
                "SELECT data FROM cryosphere_adaptive_v1 WHERE id=1",
                [],
                |r| r.get(0),
            )
            .map_err(|_| unavailable())?;
        let book: Self = serde_json::from_str(&data).map_err(|_| unavailable())?;
        if book.rules.values().any(|r| !r.valid())
            || book.events.len() > 512
            || book.rules.len() > 256
        {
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
        if book.events.len() > 512 || book.rules.len() > 256 {
            return Err(unavailable());
        }
        book.revision = book.revision.checked_add(1).ok_or_else(unavailable)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS cryosphere_adaptive_v1(id INTEGER PRIMARY KEY CHECK(id=1),data TEXT NOT NULL)").map_err(|_|unavailable())?;
        tx.execute(
            "INSERT OR REPLACE INTO cryosphere_adaptive_v1 VALUES(1,?1)",
            [serde_json::to_string(&book).map_err(|_| unavailable())?],
        )
        .map_err(|_| unavailable())?;
        tx.commit().map_err(|_| unavailable())?;
        Ok(result)
    }
}

/// Derives the per-chat adaptive policy from the owner's hierarchy settings.
/// Only the local hierarchy service calls this; a disabled or unavailable
/// provider never widens what the adaptive layer may do.
pub(super) fn sync_policy(
    db: &mut DbConnection,
    session: &AgentSession,
    policy: Policy,
) -> VibexResult<()> {
    Book::update(db, |_, book| {
        book.rules.insert(key(Scope::Chat, session), policy);
        for entry in &mut book.events {
            if entry.session == session.id && (entry.pending() || entry.needs_guidance()) {
                entry.status = "Policy changed".into();
            }
        }
        Ok(())
    })
}
pub fn rank(value: &str) -> Option<u8> {
    match value.to_ascii_lowercase().as_str() {
        "minimal" | "low" | "quick" => Some(0),
        "medium" | "balanced" | "normal" => Some(1),
        "high" | "deep" => Some(2),
        "xhigh" | "extra_high" | "extended" => Some(3),
        "max" | "maximum" => Some(4),
        _ => None,
    }
}
pub fn effort_label(value: &str) -> String {
    rank(value)
        .map(|n| {
            format!(
                "{} ({value})",
                ["Quick", "Balanced", "Deep", "Extended", "Maximum"][n as usize]
            )
        })
        .unwrap_or_else(|| value.into())
}
fn display(model: Option<&str>, effort: Option<&str>) -> String {
    format!(
        "{} · {}",
        model.unwrap_or("Agent default"),
        effort
            .map(effort_label)
            .unwrap_or_else(|| "Default effort".into())
    )
}
fn policy_fingerprint(policy: &Policy) -> String {
    let encoded = serde_json::to_string(policy).unwrap_or_default();
    fingerprint_of(&[&encoded])
}

/// A successful command is only progress evidence when it is a verification
/// step (tests, builds, checks, lint, type checks). `ls -la` or `echo ok` must
/// never justify lowering reasoning effort. The check inspects only command
/// position tokens, never quoted arguments or commit messages.
fn verification(command: &str) -> bool {
    const RUNNERS: &[&str] = &[
        "pytest",
        "py.test",
        "vitest",
        "jest",
        "mocha",
        "ctest",
        "nextest",
        "cargo-nextest",
        "tsc",
        "eslint",
        "rustfmt",
        "clippy-driver",
        "biome",
        "prettier",
        "shellcheck",
    ];
    const SCRIPTS: &[&str] = &[
        "test", "tests", "check", "lint", "typecheck", "type-check", "build", "compile",
        "verify", "fmt", "format", "clippy",
    ];
    const CARGO_SUBCOMMANDS: &[&str] = &[
        "test", "check", "build", "clippy", "fmt", "nextest", "bench", "doc",
    ];
    let base = |token: &str| -> String {
        token
            .trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | '{' | '}' | ',' | ';'))
            .rsplit(|c: char| c == '/' || c == '\\')
            .next()
            .unwrap_or(token)
            .to_ascii_lowercase()
    };
    let is_script = |token: &str| -> bool {
        let word = base(token);
        SCRIPTS.contains(&word.as_str())
            || word.starts_with("test:")
            || word.starts_with("test-")
            || word.starts_with("check:")
            || word.starts_with("lint:")
            || word.starts_with("typecheck")
    };
    // A shell line can chain several commands. Only the head of each pipeline
    // segment decides whether that segment is a verification command.
    for segment in command.split(|c: char| matches!(c, '&' | '|' | ';' | '\n' | '\r')) {
        let mut words = segment
            .split_whitespace()
            .filter(|w| !w.contains('=') && *w != "sudo" && *w != "env")
            .map(base);
        let Some(head) = words.next() else {
            continue;
        };
        if head.ends_with(".sh") || head.ends_with(".bat") || head.ends_with(".ps1") {
            if head.contains("test") || head.contains("check") || head.contains("verify") {
                return true;
            }
            continue;
        }
        if RUNNERS.contains(&head.as_str()) || head.starts_with("pytest") {
            return true;
        }
        let rest = words.collect::<Vec<_>>();
        if head == "cargo"
            && rest
                .iter()
                .any(|w| CARGO_SUBCOMMANDS.contains(&w.as_str()))
        {
            return true;
        }
        if matches!(
            head.as_str(),
            "npm" | "pnpm" | "yarn" | "bun" | "make" | "just" | "task" | "nx" | "turbo" | "mix" | "rake"
        ) && rest.iter().any(|w| is_script(w))
        {
            return true;
        }
        if head == "go" && rest.iter().any(|w| matches!(w.as_str(), "test" | "vet" | "build")) {
            return true;
        }
        if head == "dotnet" && rest.iter().any(|w| matches!(w.as_str(), "test" | "build")) {
            return true;
        }
        if matches!(head.as_str(), "mvn" | "mvnw" | "gradle" | "gradlew")
            && rest
                .iter()
                .any(|w| matches!(w.as_str(), "test" | "verify" | "check" | "build"))
        {
            return true;
        }
        if matches!(head.as_str(), "python" | "python3" | "py")
            && rest
                .windows(2)
                .any(|w| w[0] == "-m" && matches!(w[1].as_str(), "pytest" | "unittest" | "build"))
        {
            return true;
        }
    }
    false
}
pub fn source_key(base: &SessionRuntimeSelection) -> String {
    fingerprint_of(&[
        base.agent_id.as_str(),
        &serde_json::to_string(&base.auth_source).unwrap_or_default(),
    ])
}
pub fn choices<'a>(
    catalog: &'a SessionRuntimeOptionCatalog,
    base: &SessionRuntimeSelection,
) -> impl Iterator<Item = &'a SessionRuntimeOption> {
    let agent = base.agent_id.clone();
    let authorized = catalog.auth_sources.iter().any(|source| {
        source.source == base.auth_source
            && source.availability == vibex_core::RuntimeAuthSourceAvailability::Available
    });
    let source = base.auth_source.clone();
    catalog.options.iter().filter(move |o| {
        authorized
            && o.selection.agent_id == agent
            && o.selection.auth_source == source
            && o.availability == RuntimeOptionAvailability::Available
    })
}
fn choose<'a>(
    options: &'a SessionRuntimeOption,
    level: u8,
    up: bool,
    p: &Policy,
) -> Option<&'a str> {
    options
        .reasoning_efforts
        .iter()
        .filter_map(|v| rank(&v.value).map(|n| (n, v.value.as_str())))
        .filter(|(n, _)| {
            *n >= p.minimum && *n <= p.maximum && if up { *n > level } else { *n < level }
        })
        .min_by_key(|(n, _)| {
            if !up && p.mode == Mode::Economy {
                *n
            } else {
                n.abs_diff(level)
            }
        })
        .map(|(_, v)| v)
}
#[derive(Default)]
struct Facts {
    assignment: i64,
    sequence: i64,
    progress: u32,
    failures: u32,
    evidence: String,
    handoff: Vec<String>,
    context: Option<(u64, u64)>,
    daily: Option<u64>,
    monthly: Option<u64>,
    agent_daily: Option<u64>,
    agent_monthly: Option<u64>,
    active: usize,
}
/// The newest 96 items usually contain the current task. When they do not
/// (long agent histories), page backwards with a fixed budget so the original
/// human assignment is still found; fail closed if it is beyond the budget.
const ASSIGNMENT_SCAN_PAGES: usize = 8;
fn older_human_assignment(
    db: &DbConnection,
    session_id: &VibexSessionId,
    mut before: Option<i64>,
) -> VibexResult<i64> {
    for _ in 0..ASSIGNMENT_SCAN_PAGES {
        let Some(cursor) = before else {
            break;
        };
        let page = TimelineRepository::fetch_window(
            db,
            session_id,
            None,
            Some(cursor),
            200,
            None,
            Some(256 * 1024),
            TimelinePayloadDepth::Summary,
        )?;
        if page.items.is_empty() {
            break;
        }
        if let Some(sequence) = page.items.iter().rev().find_map(|item| match &item.payload {
            TimelinePayload::UserMessage(m)
                if matches!(m.provenance, vibex_core::MessageProvenance::HumanInput) =>
            {
                Some(item.sequence)
            }
            _ => None,
        }) {
            return Ok(sequence);
        }
        if !page.has_older || page.start_sequence.is_none() || page.start_sequence == before {
            break;
        }
        before = page.start_sequence;
    }
    Ok(0)
}
fn facts(db: &DbConnection, s: &AgentSession, now: i64) -> VibexResult<Facts> {
    let mut f = Facts::default();
    let page = TimelineRepository::fetch_window(
        db,
        &s.id,
        None,
        None,
        96,
        None,
        Some(256 * 1024),
        TimelinePayloadDepth::Summary,
    )?;
    f.sequence = page.end_sequence.unwrap_or(0);
    let mut plan = false;
    let mut objective = false;
    let mut details = Vec::new();
    for item in page.items.iter().rev() {
        match &item.payload {
            TimelinePayload::UserMessage(m)
                if matches!(m.provenance, vibex_core::MessageProvenance::HumanInput) =>
            {
                f.assignment = item.sequence;
                details.push(format!("User task #{}", item.sequence));
                f.handoff
                    .push(format!("Original instructions · #{}", item.sequence));
                break;
            }
            TimelinePayload::Goal(g) if !objective => {
                objective = true;
                if g.goal.is_some() {
                    details.push(format!("Goal #{}", item.sequence));
                    f.handoff
                        .push(format!("Current objective · #{}", item.sequence));
                }
            }
            TimelinePayload::Plan(p) if !plan => {
                plan = true;
                f.handoff.push(format!(
                    "Completed and outstanding work · Plan #{}",
                    item.sequence
                ));
                f.progress += p
                    .steps
                    .iter()
                    .filter(|v| v.status == PlanStepStatus::Completed)
                    .count() as u32;
                f.failures += p
                    .steps
                    .iter()
                    .filter(|v| v.status == PlanStepStatus::Failed)
                    .count() as u32;
                details.push(format!(
                    "Plan #{} · {} of {} steps done",
                    item.sequence,
                    f.progress,
                    p.steps.len()
                ));
            }
            TimelinePayload::Command(c) if c.exit_code.is_some() => {
                let code = c.exit_code.unwrap_or_default();
                let check = verification(&c.command);
                if check && code == 0 {
                    f.progress += 1
                } else if code != 0 {
                    f.failures += 1
                }
                if f.handoff.len() < 9 && (check || code != 0) {
                    f.handoff.push(format!(
                        "{} · #{} · exit {code}",
                        if check { "Verification" } else { "Failed command" },
                        item.sequence
                    ));
                }
                if details.len() < 6 {
                    details.push(format!(
                        "{} #{} · exit {code}",
                        if check { "Check" } else { "Command" },
                        item.sequence
                    ))
                }
            }
            TimelinePayload::FileOperation(_) if f.handoff.len() < 9 => f
                .handoff
                .push(format!("File activity · #{}", item.sequence)),
            TimelinePayload::Error(_) => {
                f.failures += 1;
                if f.handoff.len() < 9 {
                    f.handoff
                        .push(format!("Outstanding error · #{}", item.sequence));
                }
            }
            _ => {}
        }
    }
    if f.assignment == 0 {
        f.assignment = older_human_assignment(db, &s.id, page.start_sequence)?;
        if f.assignment != 0 {
            if f.handoff.len() < 9 {
                f.handoff
                    .push(format!("Original instructions · #{}", f.assignment));
            }
            if details.len() < 6 {
                details.insert(0, format!("User task #{}", f.assignment));
            }
        }
    }
    f.evidence = details.join(" · ");
    f.active = SessionRepository::list(db, false)?
        .iter()
        .filter(|v| {
            v.project_id == s.project_id
                && matches!(
                    v.state,
                    AgentSessionState::Running
                        | AgentSessionState::Initializing
                        | AgentSessionState::NeedsInput
                )
        })
        .count();
    let date = Utc
        .timestamp_millis_opt(now)
        .single()
        .ok_or_else(unavailable)?;
    let month = Utc
        .with_ymd_and_hms(date.year(), date.month(), 1, 0, 0, 0)
        .single()
        .ok_or_else(unavailable)?
        .timestamp_millis();
    let day = now - now.rem_euclid(86_400_000);
    let rows = AgentUsageRepository::list_facts_in_range(db, month, now.saturating_add(1), 10001)?;
    if rows.len() <= 10000 {
        let mut totals = [Some(0u64); 4];
        let mut observed = [false; 4];
        for row in rows
            .into_iter()
            .filter(|r| r.fact.project_id == s.project_id)
        {
            let fact = row.fact;
            if fact.session_id == s.id {
                f.context = fact
                    .context_window_used_tokens
                    .zip(fact.context_window_size_tokens);
            }
            let today = fact.dispatched_at_ms >= day;
            let agent = fact.agent_id == s.agent_id;
            for (i, include) in [today, true, today && agent, agent].into_iter().enumerate() {
                if include {
                    observed[i] = true;
                    totals[i] = totals[i]
                        .zip(fact.delta.total_tokens)
                        .and_then(|(a, b)| a.checked_add(b));
                }
            }
        }
        if observed[0] {
            f.daily = totals[0]
        }
        if observed[2] {
            f.agent_daily = totals[2]
        }
        if observed[3] {
            f.agent_monthly = totals[3]
        }
        if observed[1] {
            f.monthly = totals[1]
        }
    }
    Ok(f)
}

fn warning(policy: &Policy, f: &Facts) -> String {
    let mut notes = Vec::new();
    for (name, limit, used) in [
        ("Daily", policy.daily, f.daily),
        ("Monthly", policy.monthly, f.monthly),
        ("Agent daily", policy.agent_daily, f.agent_daily),
        ("Agent monthly", policy.agent_monthly, f.agent_monthly),
    ] {
        if limit > 0 && used.is_none_or(|u| u >= limit) {
            notes.push(format!(
                "{name} tokens {}",
                if used.is_none() {
                    "unknown"
                } else {
                    "at limit"
                }
            ))
        }
    }
    if f.active >= policy.concurrent as usize {
        notes.push("Concurrent work limit reached".into())
    }
    if f.assignment == 0 {
        notes.push("No recent user task to verify".into())
    }
    notes.join(" · ")
}
fn decide(
    policy: &Policy,
    f: &Facts,
    previous: &[&Entry],
    direction: Direction,
    now: i64,
) -> VibexResult<bool> {
    let switches = previous.iter().filter(|e| e.changes_model).count();
    let adjustments = previous.iter().filter(|e| e.changes_effort).count();
    if policy.locked
        || policy.mode == Mode::Disabled
        || switches >= policy.switches as usize && direction == Direction::DifferentModel
        || adjustments >= policy.adjustments as usize && direction != Direction::DifferentModel
    {
        return Err(unavailable());
    }
    if let Some(last) = previous.last() {
        if now.saturating_sub(last.at) < i64::from(policy.cooldown_minutes) * 60_000
            || last.sequence >= f.sequence
        {
            return Err(VibexError::conflict(
                "adaptive_cooldown",
                "Wait for new work and the switch cooldown.",
            ));
        }
        if f.progress <= last.progress && f.failures < 2 {
            return Err(VibexError::conflict(
                "adaptive_progress",
                "No new completed steps or successful checks. Review the work first.",
            ));
        }
    }
    let automatic = match direction {
        // Automatic model escalation is deliberate: it needs repeated failed
        // attempts, an owner-defined allowlist, a known source, a settled
        // previous change and the usage/limit checks above. `proposal` also
        // requires that reasoning effort was raised first (or is already at the
        // top of the allowed range) before a model change may apply by itself.
        Direction::DifferentModel => {
            matches!(policy.mode, Mode::Automatic | Mode::Economy)
                && warning(policy, f).is_empty()
                && f.failures >= 2
                && !policy.models.is_empty()
                && policy.source.is_some()
                && previous
                    .last()
                    .is_none_or(|last| last.status == "Applied")
        }
        Direction::Deeper => {
            matches!(policy.mode, Mode::Automatic | Mode::Economy)
                && warning(policy, f).is_empty()
                && f.failures == 1
                && policy.increase
                && previous
                    .last()
                    .is_none_or(|last| last.status == "Applied" && f.progress > last.progress)
        }
        Direction::Lighter => {
            matches!(policy.mode, Mode::Automatic | Mode::Economy)
                && warning(policy, f).is_empty()
                && f.failures == 0
                && f.progress > 0
                && policy.decrease
                && previous
                    .last()
                    .is_none_or(|last| last.status == "Applied" && f.progress > last.progress)
        }
        _ => false,
    };
    Ok(automatic)
}
/// Whether repeated failures should ask for an allowed model instead of the
/// owner. This mirrors the proposal gates: the policy must be Automatic with an
/// allowlist on the same source, the switch budget must remain, and reasoning
/// effort must already have been raised for this task or be at the top of the
/// allowed range.
fn automatic_model_escalation_ready(
    policy: &Policy,
    events: &[Entry],
    session: &VibexSessionId,
    assignment: i64,
    effort_rank: Option<u8>,
) -> bool {
    if !matches!(policy.mode, Mode::Automatic | Mode::Economy)
        || policy.switches == 0
        || policy.models.is_empty()
        || policy.source.is_none()
    {
        return false;
    }
    let counted: Vec<&Entry> = events
        .iter()
        .filter(|entry| entry.session == *session && entry.assignment == assignment && entry.counted())
        .collect();
    let switches = counted.iter().filter(|entry| entry.changes_model).count();
    if switches >= policy.switches as usize {
        return false;
    }
    let at_top = effort_rank.is_some_and(|level| level >= policy.maximum);
    let last_model = counted.iter().rposition(|entry| entry.changes_model);
    let raised_first = counted.iter().enumerate().any(|(index, entry)| {
        entry.changes_effort
            && entry.direction == Direction::Deeper
            && matches!(entry.status.as_str(), "Applied" | "Applying")
            && last_model.is_none_or(|model_index| index > model_index)
    });
    at_top || raised_first
}
/// Effort-first guard for automatic model switches: the task's reasoning
/// effort must already be at the top of the owner's allowed range, or an
/// applied reasoning increase must precede this model change.
fn automatic_model_switch_ready(
    effort: Option<&str>,
    policy: &Policy,
    previous: &[&Entry],
) -> bool {
    let at_top = effort
        .and_then(rank)
        .is_some_and(|level| level >= policy.maximum);
    let last_model = previous.iter().rposition(|entry| entry.changes_model);
    let raised_first = previous.iter().enumerate().any(|(index, entry)| {
        entry.changes_effort
            && entry.direction == Direction::Deeper
            && matches!(entry.status.as_str(), "Applied" | "Applying")
            && last_model.is_none_or(|model_index| index > model_index)
    });
    at_top || raised_first
}
/// The durable reason recorded on every automatic model switch (shown in the
/// model history and the hierarchy audit trail).
fn automatic_model_switch_reason(
    failures: u32,
    effort: Option<&str>,
    policy: &Policy,
    target: &str,
) -> String {
    let effort_note = match effort.and_then(rank) {
        Some(level) if level >= policy.maximum => format!(
            "reasoning effort was already at {}",
            effort.unwrap_or("the allowed maximum")
        ),
        _ => "reasoning effort had been increased first".to_string(),
    };
    format!(
        "Automatic model switch after {failures} failed attempt(s): {effort_note}; selected allowed model '{target}' within the {}-model-switch limit.",
        policy.switches
    )
}
fn proposal(
    db: &DbConnection,
    book: &mut Book,
    s: &AgentSession,
    req: Request,
    catalog: &SessionRuntimeOptionCatalog,
    owner: bool,
) -> VibexResult<String> {
    let now = unix_timestamp_ms();
    let policy = book.policy(s, Scope::Chat);
    if policy.mode == Mode::Disabled
        || policy.locked
        || book.pending(&s.id).is_some()
        || book
            .events
            .iter()
            .any(|e| e.session == s.id && e.status == "Applying")
    {
        return Err(unavailable());
    }
    let peer = vibex_db::agent_threads::peer(db, s)?;
    if vibex_db::SessionSideChatRepository::is_side_chat(db, &s.id)?
        || vibex_db::agent_threads::awaiting_owner(db, &s.id)?
    {
        return Err(unavailable());
    }
    let state =
        AgentSessionRuntimeRepository::get_runtime_state(db, &s.id)?.ok_or_else(unavailable)?;
    if state.runtime_selection_status != Some(SessionRuntimeSelectionStatus::Ready) {
        return Err(unavailable());
    }
    let current = state.effective_runtime_selection.ok_or_else(unavailable)?;
    let binding = RuntimeBindingRepository::get(
        db,
        &vibex_core::RuntimeBindingId::parse(peer.binding.clone())?,
    )?
            .ok_or_else(unavailable)?;
    let config = binding.session_runtime_config_state;
    let model = current.model_id();
    let effort = current
        .reasoning_effort
        .as_deref()
        .or(config.effective_reasoning_effort.as_deref());
    if config
        .effective_model
        .as_deref()
        .is_some_and(|m| Some(m) != model)
        || config
            .effective_reasoning_effort
            .as_deref()
            .is_some_and(|v| Some(v) != effort)
    {
        return Err(unavailable());
    }
    let options = choices(catalog, &current)
        .find(|o| o.selection.model_id() == model)
        .ok_or_else(unavailable)?;
    let f = facts(db, s, now)?;
    let previous: Vec<_> = book
        .events
        .iter()
        .filter(|e| e.session == s.id && e.assignment == f.assignment && e.counted())
        .collect();
    let direction = req.direction;
    let mut notes = warning(&policy, &f);
    let mut automatic =
        direction != Direction::Help && decide(&policy, &f, &previous, direction, now)? && !owner;
    let mut target = model.map(str::to_owned);
    let mut next = effort.map(str::to_owned);
    let mut human = direction == Direction::Help;
    if direction == Direction::Preferred {
        let preferred = options
            .reasoning_efforts
            .iter()
            .find(|v| rank(&v.value) == policy.preferred && policy.preferred.is_some());
        if let Some(value) = preferred.filter(|v| Some(v.value.as_str()) != effort) {
            next = Some(value.value.clone());
        } else {
            human = true;
        }
    } else if direction == Direction::DifferentModel {
        let alternative = policy
            .models
            .iter()
            .filter(|_| policy.source.as_ref() == Some(&source_key(&current)))
            .find_map(|id| {
                choices(catalog, &current).find(|o| {
                    o.selection.model_id() == Some(id.as_str())
                        && Some(id.as_str()) != model
                        && current
                            .mode_id
                            .as_ref()
                            .is_none_or(|mode| o.modes.iter().any(|v| v.value == *mode))
                        && current.config_values.iter().all(|(k, v)| {
                            o.features
                                .iter()
                                .any(|feature| feature.id == *k && feature.accepts_value(v))
                        })
                        && effort.is_none_or(|level| {
                            o.reasoning_efforts.iter().any(|v| v.value == level)
                        })
                })
            });
        if let Some(option) = alternative {
            target = option.selection.model_id().map(str::to_owned)
        } else {
            human = true
        }
    } else if !human {
        if let Some(value) = effort
            .and_then(rank)
            .and_then(|level| choose(options, level, direction == Direction::Deeper, &policy))
        {
            next = Some(value.into());
        } else {
            human = true
        }
    }
    if direction != Direction::DifferentModel
        && (f.failures >= 2 || previous.iter().any(|e| e.status == "Failed"))
    {
        automatic = false;
        notes.push_str(" · Repeated problems. Check the failed work before proceeding.");
    }
    if let Some((used, capacity)) = f.context.filter(|(_, c)| *c > 0) {
        if used.saturating_mul(10) >= capacity.saturating_mul(9) {
            notes.push_str(" · Context nearly full");
            automatic = false;
        }
    }
    if f.progress > 0 && direction == Direction::Deeper {
        automatic = false;
    }
    // Automatic model switching is blocked unless the model actually changes
    // and growing reasoning effort was tried first (or is already at the top of
    // the owner's allowed range). The allowlist and matching source were
    // enforced when `target` was chosen above; an unavailable model left
    // `target` unchanged and therefore never becomes an automatic switch.
    if direction == Direction::DifferentModel && automatic && target.as_deref() == model {
        automatic = false;
    }
    if direction == Direction::DifferentModel && automatic {
        if !automatic_model_switch_ready(effort, &policy, &previous) {
            automatic = false;
            notes.push_str(
                " · Raise reasoning effort before switching to a more resource-intensive model.",
            );
        }
    }
    let mut desired = current.clone();
    desired.model = target
        .as_ref()
        .map(|m| vibex_core::RuntimeModelSelection::explicit(m.clone()))
        .unwrap_or(vibex_core::RuntimeModelSelection::AgentDefault);
    desired.reasoning_effort = next.clone();
    let changes_model = target.as_deref() != model;
    let changes_effort = next.as_deref() != effort;
    if changes_effort
        && previous.iter().filter(|e| e.changes_effort).count() >= policy.adjustments as usize
    {
        return Err(unavailable());
    }
    let id = format!("adaptive-{}", AgentDelegationId::new());
    let mut reason = req.reason;
    if automatic && changes_model {
        reason = automatic_model_switch_reason(
            f.failures,
            effort,
            &policy,
            target.as_deref().unwrap_or("unknown"),
        );
    }
    let status = if human {
        "Needs guidance"
    } else if automatic {
        "Waiting for idle"
    } else {
        "Review"
    };
    if book.events.iter().rev().take(32).any(|e| {
        e.session == s.id && e.sequence == f.sequence && e.direction == direction && !owner
    }) {
        return Err(unavailable());
    }
    if book.events.len() >= 512 {
        let old = book
            .events
            .iter()
            .position(|e| !e.pending() && !e.counted() && e.status != "Needs guidance")
            .ok_or_else(unavailable)?;
        book.events.remove(old);
    }
    book.events.push(Entry {
        id: id.clone(),
        session: s.id.clone(),
        at: now,
        direction,
        reason,
        before: display(model, effort),
        after: if human {
            "Ask the owner for guidance".into()
        } else {
            display(target.as_deref(), next.as_deref())
        },
        status: status.into(),
        warning: notes.trim_start_matches(" · ").into(),
        evidence: f.evidence,
        handoff: f.handoff,
        changes_model,
        changes_effort,
        assignment: f.assignment,
        sequence: f.sequence,
        progress: f.progress,
        revision: state.selection_revision,
        catalog: catalog.revision,
        target_model: target,
        effort: next,
        fingerprint: selection_fingerprint(&desired),
        project: s.project_id.as_str().into(),
        workspace: s.workspace_id.as_str().into(),
        agent: s.agent_id.as_str().into(),
        binding: peer.binding,
        source: source_key(&current),
        policy: policy_fingerprint(&policy),
        automatic: automatic && !human,
    });
    Ok(id)
}

#[derive(Clone)]
pub enum Action {
    Configure(Scope, Option<Policy>, u64),
    Assess(Direction),
    Dismiss(String),
    Apply(String, bool),
}
impl VibexUseService {
    pub fn adaptive_snapshot(&self) -> VibexResult<Book> {
        Book::load(&self.open()?)
    }
    pub(super) fn adaptive_enabled(&self, a: &VibexUseActor) -> bool {
        self.open()
            .and_then(|db| {
                let s = SessionRepository::get(&db, &a.session_id)?.ok_or_else(unavailable)?;
                let p = Book::load(&db)?.policy(&s, Scope::Chat);
                Ok(p.mode != Mode::Disabled
                    && !p.locked
                    && vibex_db::agent_threads::peer(&db, &s).is_ok()
                    && !vibex_db::SessionSideChatRepository::is_side_chat(&db, &s.id)?)
            })
            .unwrap_or(false)
    }
    pub(super) async fn adaptive_tool(
        &self,
        a: &VibexUseActor,
        args: serde_json::Value,
    ) -> VibexResult<serde_json::Value> {
        let req: Request = serde_json::from_value(args).map_err(|_| unavailable())?;
        if req.direction == Direction::Preferred {
            return Err(unavailable());
        }
        if !(20..=280).contains(&req.reason.trim().chars().count())
            || req.reason.chars().any(char::is_control)
            || req.reason.contains("sk-")
            || req.reason.contains("://")
            || req.reason.split_whitespace().any(|word| word.len() > 48)
        {
            return Err(unavailable());
        }
        let catalog = self.runtime_catalog.list_cached().await?;
        let _gate = self.adaptive_gate.lock().await;
        self.authorize_actor(a)?;
        let mut db = self.open()?;
        let id = Book::update(&mut db, |conn, book| {
            if Self::is_read_only_run(conn, a)? {
                return Err(unavailable());
            }
            let s = SessionRepository::get(conn, &a.session_id)?.ok_or_else(unavailable)?;
            if s.state != AgentSessionState::Running {
                return Err(unavailable());
            }
            proposal(conn, book, &s, req, &catalog, false)
        })?;
        self.signal_adaptive();
        Ok(
            serde_json::json!({"request":id,"result":"Recorded for review. Continue within your current permissions."}),
        )
    }
    pub fn watch_adaptive(&self) -> tokio::sync::watch::Receiver<u64> {
        self.adaptive_updates.subscribe()
    }
    pub(super) fn signal_adaptive(&self) {
        self.adaptive_updates
            .send_modify(|n| *n = n.wrapping_add(1))
    }
    pub async fn adaptive_action(
        &self,
        session: VibexSessionId,
        action: Action,
    ) -> VibexResult<()> {
        let _gate = self.adaptive_gate.lock().await;
        let mut db = self.open()?;
        let s = SessionRepository::get(&db, &session)?.ok_or_else(unavailable)?;
        match action {
            Action::Configure(scope, policy, revision) => Book::update(&mut db, |_, book| {
                if book.revision != revision || policy.as_ref().is_some_and(|p| !p.valid()) {
                    return Err(unavailable());
                }
                let key = key(scope, &s);
                if let Some(p) = policy {
                    book.rules.insert(key, p);
                } else {
                    book.rules.remove(&key);
                }
                for e in &mut book.events {
                    if e.pending() || e.needs_guidance() {
                        e.status = "Policy changed".into()
                    }
                }
                Ok(())
            })?,
            Action::Assess(direction) => {
                let catalog = self.runtime_catalog.list_cached().await?;
                let request = Request {
                    direction,
                    reason: "Requested from Model settings".into(),
                };
                Book::update(&mut db, |conn, book| {
                    proposal(conn, book, &s, request, &catalog, true)
                })?;
            }
            Action::Dismiss(id) => Book::update(&mut db, |_, book| {
                let e = book
                    .events
                    .iter_mut()
                    .find(|e| {
                        e.session == session && e.id == id && (e.pending() || e.needs_guidance())
                    })
                    .ok_or_else(unavailable)?;
                e.status = "Dismissed".into();
                Ok(())
            })?,
            Action::Apply(id, confirmed) => self.apply_adaptive(&s, &id, confirmed, false).await?,
        }
        self.signal_adaptive();
        Ok(())
    }

    async fn apply_adaptive(
        &self,
        s: &AgentSession,
        id: &str,
        confirmed: bool,
        automatic: bool,
    ) -> VibexResult<()> {
        let service = self
            .adaptive_selection
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(unavailable)?;
        let catalog = self.runtime_catalog.list_cached().await?;
        let mut db = self.open()?;
        let state = service.get_selection_state(&s.id)?;
        let request = Book::update(&mut db, |conn, book| {
            let current = SessionRepository::get(conn, &s.id)?.ok_or_else(unavailable)?;
            let policy = book.policy(&current, Scope::Chat);
            let entry = book
                .events
                .iter_mut()
                .find(|e| e.session == s.id && e.id == id && e.pending())
                .ok_or_else(unavailable)?;
            if current.state != AgentSessionState::Idle
                || policy.locked
                || policy.mode == Mode::Disabled
                || vibex_db::agent_threads::awaiting_owner(conn, &s.id)?
                || vibex_db::MessageSubmissionRepository::has_non_terminal_for_session(conn, &s.id)?
                || vibex_db::SessionSideChatRepository::is_side_chat(conn, &s.id)?
            {
                return Err(unavailable());
            }
            let peer = vibex_db::agent_threads::peer(conn, &current)?;
            let durable = AgentSessionRuntimeRepository::get_runtime_state(conn, &s.id)?
                .ok_or_else(unavailable)?;
            if durable.selection_revision != state.selection_revision
                || durable.revision != state.session_revision
            {
                return Err(unavailable());
            }
            // A switch interrupted by a restart is reviewed before replay. If
            // the requested selection is already durable, the proposal is
            // complete rather than stale: confirm it without a second switch.
            let already = selection_fingerprint(&state.effective) == entry.fingerprint;
            if entry.status == "Check configuration" && already {
                entry.status = "Applied".into();
                entry.warning.clear();
                entry.automatic = false;
                return Ok(None);
            }
            if !entry.policy.is_empty() && entry.policy != policy_fingerprint(&policy) {
                entry.status = "Policy changed".into();
                entry.automatic = false;
                return Ok(None);
            }
            if (!entry.project.is_empty()
                && (entry.project != current.project_id.as_str()
                    || entry.workspace != current.workspace_id.as_str()
                    || entry.agent != current.agent_id.as_str()))
                || (!entry.binding.is_empty() && entry.binding != peer.binding)
                || (!entry.source.is_empty() && entry.source != source_key(&state.effective))
            {
                entry.status = "Out of date".into();
                entry.automatic = false;
                return Ok(None);
            }
            let f = facts(conn, &current, unix_timestamp_ms())?;
            let mut notes = warning(&policy, &f);
            if f.failures >= 2 || f.failures > 0 && entry.direction == Direction::Lighter {
                notes.push_str(" · Check failed work")
            }
            if entry.revision != state.selection_revision
                || entry.catalog != catalog.revision
                || state.status != SessionRuntimeSelectionStatus::Ready
                || f.assignment != entry.assignment
                || state
                    .current_binding_id
                    .as_ref()
                    .is_none_or(|b| b.as_str() != peer.binding)
            {
                entry.status = "Out of date".into();
                return Ok(None);
            }
            let mut desired = state.effective.clone();
            desired.model = entry
                .target_model
                .as_ref()
                .map(|id| vibex_core::RuntimeModelSelection::explicit(id.clone()))
                .unwrap_or(vibex_core::RuntimeModelSelection::AgentDefault);
            desired.reasoning_effort = entry.effort.clone();
            if selection_fingerprint(&desired) != entry.fingerprint
                || !choices(&catalog, &desired).any(|o| {
                    o.selection.model == desired.model
                        && desired.reasoning_effort.as_ref().is_none_or(|effort| {
                            o.reasoning_efforts.iter().any(|v| v.value == *effort)
                        })
                })
            {
                return Err(unavailable());
            }
            let root = vibex_db::vibex_use_root_session(conn, &s.id)?;
            VibexUseBudgetRepository::check_session_deadline(conn, &s.id, unix_timestamp_ms())?;
            VibexUseBudgetRepository::check_admission(conn, &root, Some(&s.agent_id), 0)?;
            if !notes.is_empty() && !entry.warning.contains(notes.trim_start_matches(" · ")) {
                entry.warning = notes.trim_start_matches(" · ").to_string();
                entry.status = "Review".into();
                entry.automatic = false;
                return Ok(None);
            }
            if automatic
                && (!entry.automatic
                    || !notes.is_empty()
                    || !entry.warning.is_empty()
                    || (entry.changes_model && entry.direction != Direction::DifferentModel)
                    || (entry.direction == Direction::Deeper
                        && (f.failures != 1 || f.progress > entry.progress))
                    || (entry.direction == Direction::Lighter && f.failures > 0)
                    || (entry.direction == Direction::DifferentModel
                        && (f.failures < 2 || !entry.changes_model)))
            {
                entry.status = "Review".into();
                entry.automatic = false;
                return Ok(None);
            }
            if !entry.warning.is_empty() && !confirmed {
                return Err(unavailable());
            }
            entry.status = "Applying".into();
            entry.at = unix_timestamp_ms();
            entry.sequence = f.sequence;
            entry.progress = f.progress;
            Ok(Some(SetDesiredAgentSessionRuntimeRequest {
                session_id: s.id.clone(),
                idempotency_key: id.into(),
                expected_revision: state.session_revision,
                expected_selection_revision: state.selection_revision,
                desired,
                interaction: RuntimeSelectionInteraction::Seamless,
            }))
        })?;
        self.signal_adaptive();
        let Some(request) = request else {
            return Ok(());
        };
        let result = service.set_desired_runtime(request).await;
        if let Ok(state) = &result {
            self.settle_adaptive(&s.id, state)?;
        } else {
            Book::update(&mut db, |_, b| {
                let e = b
                    .events
                    .iter_mut()
                    .find(|e| e.id == id)
                    .ok_or_else(unavailable)?;
                e.status = "Failed".into();
                e.warning = "Check the current configuration before retrying.".into();
                Ok(())
            })?;
            self.signal_adaptive();
        }
        result.map(|_| ())
    }
    fn settle_adaptive(
        &self,
        session: &VibexSessionId,
        state: &vibex_core::AgentSessionRuntimeSelectionState,
    ) -> VibexResult<()> {
        if state.pending_switch_id.is_some()
            || !matches!(
                state.status,
                SessionRuntimeSelectionStatus::Ready
                    | SessionRuntimeSelectionStatus::FailedUsingPrevious
            )
        {
            return Ok(());
        }
        let mut db = self.open()?;
        if !Book::load(&db)?
            .events
            .iter()
            .any(|e| e.session == *session && e.status == "Applying")
        {
            return Ok(());
        }
        Book::update(&mut db, |_, b| {
            for entry in b
                .events
                .iter_mut()
                .filter(|e| e.session == *session && e.status == "Applying")
            {
                entry.status =
                    if state.status == SessionRuntimeSelectionStatus::FailedUsingPrevious {
                        "Failed"
                    } else if selection_fingerprint(&state.effective) == entry.fingerprint {
                        "Applied"
                    } else {
                        "Check configuration"
                    }
                    .into();
                if entry.status == "Failed" {
                    entry.warning =
                        "The runtime kept the previous setting. Check the provider before retrying."
                            .into()
                } else if entry.status == "Applied" {
                    entry.warning.clear();
                    entry.automatic = false;
                }
            }
            Ok(())
        })?;
        self.signal_adaptive();
        Ok(())
    }
    pub(crate) async fn adaptive_checkpoint(&self, session: &VibexSessionId, finished_turn: bool) {
        let _guard = self.adaptive_gate.lock().await;
        let Ok(book) = self.adaptive_snapshot() else {
            return;
        };
        if let Some(entry) = book
            .events
            .iter()
            .rev()
            .find(|e| e.session == *session && e.status == "Applying")
        {
            if let Some(service) = self
                .adaptive_selection
                .get()
                .and_then(std::sync::Weak::upgrade)
                && let Ok(state) = service.get_selection_state(session)
            {
                let _ = self.settle_adaptive(&entry.session, &state);
            }
            return;
        }
        let mut book = book;
        if !finished_turn {
            return;
        }
        if book.pending(session).is_none() && !book.rules.is_empty() {
            let Ok(mut db) = self.open() else { return };
            let Ok(Some(s)) = SessionRepository::get(&db, session) else {
                return;
            };
            let policy = book.policy(&s, Scope::Chat);
            if s.state == AgentSessionState::Idle
                && !policy.locked
                && matches!(policy.mode, Mode::Automatic | Mode::Economy)
                && (policy.increase || policy.decrease)
            {
                let Ok(f) = facts(&db, &s, unix_timestamp_ms()) else {
                    return;
                };
                if f.assignment == 0
                    || book
                        .events
                        .iter()
                        .any(|e| e.session == *session && e.sequence >= f.sequence)
                {
                    return;
                }
                let direction = if f.failures >= 2 {
                    let effort_rank =
                        AgentSessionRuntimeRepository::get_runtime_state(&db, session)
                            .ok()
                            .flatten()
                            .and_then(|state| state.effective_runtime_selection)
                            .and_then(|selection| selection.reasoning_effort)
                            .and_then(|effort| rank(&effort))
                            .or(policy.preferred);
                    if automatic_model_escalation_ready(
                        &policy,
                        &book.events,
                        session,
                        f.assignment,
                        effort_rank,
                    ) {
                        Direction::DifferentModel
                    } else {
                        Direction::Help
                    }
                } else if f.failures == 1 && f.progress == 0 && policy.increase {
                    Direction::Deeper
                } else if f.failures == 0 && f.progress > 0 && policy.decrease {
                    Direction::Lighter
                } else {
                    return;
                };
                let Ok(catalog) = self.runtime_catalog.list_cached().await else {
                    return;
                };
                let reason = match direction {
                    Direction::Help => "Repeated failures need a decision.",
                    Direction::Deeper => "An unsuccessful check may need more analysis.",
                    Direction::DifferentModel => {
                        "Repeated failed attempts after reasoning was raised; trying an allowed model."
                    }
                    _ => "Completed work supports a lower effort level.",
                };
                if Book::update(&mut db, |conn, b| {
                    proposal(
                        conn,
                        b,
                        &s,
                        Request {
                            direction,
                            reason: reason.into(),
                        },
                        &catalog,
                        false,
                    )
                })
                .is_err()
                {
                    return;
                }
                self.signal_adaptive();
                let Ok(updated) = Book::load(&db) else { return };
                book = updated;
            }
        }
        let Some(entry) = book.pending(session).filter(|e| e.automatic) else {
            return;
        };
        let Ok(mut db) = self.open() else { return };
        let Ok(Some(s)) = SessionRepository::get(&db, session) else {
            return;
        };
        if s.state != AgentSessionState::Idle {
            return;
        }
        if self
            .apply_adaptive(&s, &entry.id, false, true)
            .await
            .is_err()
        {
            let _ = Book::update(&mut db, |_, b| {
                if let Some(e) = b
                    .events
                    .iter_mut()
                    .find(|e| e.id == entry.id && e.pending())
                {
                    e.automatic = false;
                    e.status = "Review".into();
                    e.warning =
                        "Unable to confirm a safe change. Check the chat and try again.".into();
                }
                Ok(())
            });
            self.signal_adaptive();
        }
    }
    pub(crate) fn recover_adaptive(&self) -> VibexResult<()> {
        let mut db = self.open()?;
        if Book::load(&db)?
            .events
            .iter()
            .any(|e| e.automatic && e.pending() || e.status == "Applying")
        {
            Book::update(&mut db, |_, b| {
                for e in &mut b.events {
                    if e.status == "Applying" {
                        e.status = "Check configuration".into();
                        e.automatic = false;
                        e.warning =
                            "Restarted during a change. Check the active model, then apply or dismiss."
                                .into();
                    } else if e.automatic && e.pending() {
                        e.automatic = false;
                        e.status = "Review".into();
                        e.warning = "Restarted. Review this request again.".into();
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn facts_for_test(
    db: &DbConnection,
    session: &AgentSession,
    now: i64,
) -> VibexResult<(i64, u32, u32, String)> {
    let facts = facts(db, session, now)?;
    Ok((
        facts.assignment,
        facts.progress,
        facts.failures,
        facts.evidence,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adaptive_success_counts_only_verification_commands() {
        for command in [
            "cargo test -p vibex-desktop-runtime",
            "cargo test -- --nocapture",
            "cargo check",
            "cargo build --locked",
            "cargo clippy --all-targets",
            "pnpm test",
            "npm run lint",
            "python -m pytest -q",
            "make check",
            "./scripts/check.sh",
            "ctest --output-on-failure",
            "go test ./...",
        ] {
            assert!(verification(command), "{command}");
        }
        for command in [
            "ls -la",
            "echo cargo test",
            "git status",
            "cat src/lib.rs",
            "rg 'cargo test' src",
            "git commit -m 'test build'",
            "cargo run --bin demo",
            "npm install",
            "rm -rf target",
        ] {
            assert!(!verification(command), "{command}");
        }
    }
    #[test]
    fn adaptive_recovered_configuration_is_reviewable_and_counted() {
        let entry = Entry {
            id: "recovered".into(),
            session: VibexSessionId::new(),
            at: 0,
            direction: Direction::Lighter,
            reason: String::new(),
            before: String::new(),
            after: String::new(),
            status: "Check configuration".into(),
            warning: String::new(),
            evidence: String::new(),
            handoff: vec![],
            changes_model: false,
            changes_effort: true,
            assignment: 1,
            sequence: 2,
            progress: 0,
            revision: 0,
            catalog: 0,
            target_model: None,
            effort: None,
            fingerprint: String::new(),
            project: String::new(),
            workspace: String::new(),
            agent: String::new(),
            binding: String::new(),
            source: String::new(),
            policy: String::new(),
            automatic: false,
        };
        assert!(entry.pending());
        assert!(entry.counted());
        assert!(!entry.needs_guidance());
    }
    #[test]
    fn adaptive_unknown_levels_are_never_guessed() {
        let mut option = SessionRuntimeOption::default();
        option.reasoning_efforts = ["high", "custom", "quiet", "low", "medium"]
            .into_iter()
            .map(|value| vibex_core::SessionConfigValue {
                value: value.into(),
                label: None,
            })
            .collect();
        let mut policy = Policy::default();
        assert_eq!(choose(&option, 0, true, &policy), Some("medium"));
        assert_eq!(choose(&option, 2, true, &policy), None);
        assert_eq!(rank("custom"), None);
        assert_eq!(effort_label("quiet"), "quiet");
        policy.mode = Mode::Economy;
        assert_eq!(choose(&option, 2, false, &policy), Some("low"));
        policy.minimum = 1;
        assert_eq!(choose(&option, 2, false, &policy), Some("medium"));
    }
    #[test]
    fn adaptive_auto_gates_require_evidence_and_known_usage() {
        let mut policy = Policy {
            mode: Mode::Automatic,
            increase: true,
            decrease: true,
            daily: 500,
            ..Default::default()
        };
        let mut f = Facts {
            assignment: 2,
            sequence: 8,
            failures: 1,
            ..Default::default()
        };
        let auto = |p: &Policy, f: &Facts, direction| decide(p, f, &[], direction, 10000).unwrap();
        assert!(!auto(&policy, &f, Direction::Deeper));
        f.daily = Some(499);
        assert!(auto(&policy, &f, Direction::Deeper));
        f.failures = 2;
        assert!(!auto(&policy, &f, Direction::Deeper));
        f.failures = 0;
        f.progress = 1;
        assert!(auto(&policy, &f, Direction::Lighter));
        assert!(!auto(&policy, &f, Direction::DifferentModel));
        f.daily = Some(500);
        assert!(!auto(&policy, &f, Direction::Lighter));
        policy.locked = true;
        assert!(decide(&policy, &f, &[], Direction::Lighter, 0).is_err());
    }

    fn test_entry(
        direction: Direction,
        changes_model: bool,
        changes_effort: bool,
        status: &str,
    ) -> Entry {
        serde_json::from_value(serde_json::json!({
            "id": format!("entry-{status}-{direction:?}"),
            "session": VibexSessionId::new(),
            "at": 0,
            "direction": direction,
            "reason": "test",
            "before": "",
            "after": "",
            "status": status,
            "warning": "",
            "evidence": "",
            "changes_model": changes_model,
            "changes_effort": changes_effort,
            "assignment": 2,
            "sequence": 1,
            "progress": 0,
            "revision": 0,
            "catalog": 0,
            "target_model": "alt",
            "effort": "high",
            "fingerprint": "fp",
            "automatic": true
        }))
        .expect("test entry")
    }

    #[test]
    fn adaptive_automatic_model_switch_requires_failures_allowlist_limits_and_effort_first() {
        let mut policy = Policy {
            mode: Mode::Automatic,
            increase: true,
            decrease: true,
            models: vec!["alt".into()],
            source: Some("src".into()),
            switches: 2,
            adjustments: 4,
            preferred: Some(1),
            maximum: 4,
            cooldown_minutes: 0,
            ..Default::default()
        };
        let facts = |failures: u32, daily: Option<u64>| Facts {
            assignment: 2,
            sequence: 8,
            failures,
            daily,
            ..Default::default()
        };
        // Two failed attempts with an allowlist, known source and no usage
        // warning may switch models automatically.
        assert!(decide(&policy, &facts(2, None), &[], Direction::DifferentModel, 10_000).unwrap());
        // One failure is handled by raising reasoning effort first.
        assert!(!decide(&policy, &facts(1, None), &[], Direction::DifferentModel, 10_000).unwrap());
        let mut missing_allowlist = policy.clone();
        missing_allowlist.models.clear();
        assert!(!decide(&missing_allowlist, &facts(2, None), &[], Direction::DifferentModel, 10_000).unwrap());
        let mut no_source = policy.clone();
        no_source.source = None;
        assert!(!decide(&no_source, &facts(2, None), &[], Direction::DifferentModel, 10_000).unwrap());
        let mut recommendation = policy.clone();
        recommendation.mode = Mode::Recommendation;
        assert!(!decide(&recommendation, &facts(2, None), &[], Direction::DifferentModel, 10_000).unwrap());
        // Remaining usage allowance is a hard gate: a reached daily limit is a
        // warning, and warnings disable automatic switching.
        let mut bounded = policy.clone();
        bounded.daily = 500;
        assert!(!decide(&bounded, &facts(2, Some(500)), &[], Direction::DifferentModel, 10_000).unwrap());
        assert!(decide(&bounded, &facts(2, Some(499)), &[], Direction::DifferentModel, 10_000).unwrap());
        // A failed previous change never auto-switches again.
        let failed = test_entry(Direction::DifferentModel, true, false, "Failed");
        assert!(!decide(&policy, &facts(2, None), &[&failed], Direction::DifferentModel, 10_000).unwrap());
        // A spent switch budget is refused outright.
        policy.switches = 0;
        assert!(decide(&policy, &facts(2, None), &[], Direction::DifferentModel, 10_000).is_err());

        // Effort-first guard: at the top of the range a model switch is ready;
        // below the top it needs a prior applied reasoning increase. A raise
        // before an already-switched model does not count for the next model.
        let mut top_high = Policy {
            mode: Mode::Automatic,
            models: vec!["alt".into()],
            source: Some("src".into()),
            maximum: 2,
            ..Default::default()
        };
        assert!(automatic_model_switch_ready(Some("high"), &top_high, &[]));
        assert!(!automatic_model_switch_ready(Some("low"), &top_high, &[]));
        let raised = test_entry(Direction::Deeper, false, true, "Applied");
        assert!(automatic_model_switch_ready(Some("low"), &top_high, &[&raised]));
        let switched = test_entry(Direction::DifferentModel, true, false, "Applied");
        assert!(!automatic_model_switch_ready(Some("low"), &top_high, &[&raised, &switched]));
        top_high.maximum = 4;
        let reason = automatic_model_switch_reason(3, Some("max"), &top_high, "alt");
        assert!(reason.contains("Automatic model switch after 3 failed attempt"), "{reason}");
        assert!(reason.contains("already at max"), "{reason}");
        assert!(reason.contains("'alt'"), "{reason}");
        let raised_reason = automatic_model_switch_reason(2, Some("high"), &top_high, "alt");
        assert!(raised_reason.contains("increased first"), "{raised_reason}");
        assert!(raised_reason.contains("within the 2-model-switch limit"), "{raised_reason}");
    }
}
