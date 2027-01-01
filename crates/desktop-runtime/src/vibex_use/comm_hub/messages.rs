//! Durable message views, bounded reads, search and shared hub validation.

use super::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use vibex_core::{
    AgentSessionState, MessageProvenance, MessageSubmissionStatus, SendAgentMessageRequest,
    SessionRuntimeSelectionStatus, UserMessageDelivery, VibexError, VibexResult, VibexSessionId,
    unix_timestamp_ms,
};

pub const HUB_DUPLICATE_WINDOW_MS: i64 = 10 * 60 * 1000;
const HUB_READ_DEFAULT: u32 = 30;
const HUB_READ_MAX: u32 = 100;
const HUB_SEARCH_DEFAULT: u32 = 20;
const HUB_SEARCH_MAX: u32 = 50;
const HUB_SEARCH_EXCERPT_CHARS: usize = 600;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubMessage {
    pub seq: i64,
    pub id: String,
    pub channel_id: String,
    pub channel_name: String,
    pub project_id: String,
    pub workspace_id: String,
    pub task_ref: Option<String>,
    pub sender_kind: String,
    pub sender_role_id: Option<String>,
    pub sender_name: String,
    pub sender_model: Option<String>,
    pub body: String,
    pub reply_to: Option<String>,
    pub mentions: Vec<String>,
    pub references: Vec<HubReference>,
    pub kind: String,
    pub created_at_ms: i64,
    pub pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubPage {
    pub channel_id: String,
    pub channel_name: String,
    pub messages: Vec<HubMessage>,
    pub has_more: bool,
    pub next_before_seq: Option<i64>,
    pub next_after_seq: Option<i64>,
    /// Present when this page is a single thread view. Includes the owner's
    /// open/closed state and the automatic unproductive-discussion guard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<HubThread>,
    pub generated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubThread {
    pub root_id: String,
    pub closed: bool,
    pub closed_by: Option<String>,
    pub close_reason: Option<String>,
    pub low_novelty_streak: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubSearchHit {
    pub seq: i64,
    pub id: String,
    pub channel_id: String,
    pub channel_name: String,
    pub sender_kind: String,
    pub sender_role_id: Option<String>,
    pub sender_name: String,
    pub sender_model: Option<String>,
    pub kind: String,
    pub created_at_ms: i64,
    pub pinned: bool,
    pub excerpt: String,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubSearchResults {
    pub hits: Vec<HubSearchHit>,
    pub generated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubReadRequest {
    pub channel: String,
    #[serde(default)]
    pub after_seq: Option<i64>,
    #[serde(default)]
    pub before_seq: Option<i64>,
    #[serde(default)]
    pub limit: Option<u32>,
    /// Read one discussion thread: the message named here plus every reply
    /// beneath it, in chronological order. Sequence cursors do not apply to a
    /// thread read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_root: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubSearchRequest {
    pub project_id: String,
    pub workspace_id: String,
    pub query: String,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubPostResult {
    pub message: HubMessage,
    pub deliveries: Vec<HubDelivery>,
    pub duplicate: bool,
    pub channel_auto_paused: bool,
    /// True when this reply reached the configured low-novelty limit and
    /// automatically closed its discussion thread.
    pub thread_auto_closed: bool,
}

#[derive(Clone)]
pub(crate) struct HubActorContext {
    pub(crate) role_id: String,
    pub(crate) name: String,
    pub(crate) role: String,
    pub(crate) session_id: VibexSessionId,
    pub(crate) project_id: String,
    pub(crate) workspace_id: String,
}

pub(crate) enum HubMessageSender<'a> {
    Human,
    Agent(&'a HubActorContext),
}

pub(crate) struct MessageRow {
    pub(crate) seq: i64,
    pub(crate) id: String,
    pub(crate) channel_id: String,
    pub(crate) channel_name: String,
    pub(crate) project_id: String,
    pub(crate) workspace_id: String,
    pub(crate) task_ref: Option<String>,
    pub(crate) sender_kind: String,
    pub(crate) sender_role: Option<String>,
    pub(crate) sender_name: String,
    pub(crate) sender_model: Option<String>,
    pub(crate) body: String,
    pub(crate) reply_to: Option<String>,
    pub(crate) mentions_json: String,
    pub(crate) references_json: String,
    pub(crate) kind: String,
    pub(crate) created_at_ms: i64,
    pub(crate) pinned: bool,
}

pub(crate) const HUB_MESSAGE_SELECT: &str = "SELECT m.seq, m.id, m.channel_id, c.name,
    c.project_id, c.workspace_id, c.task_ref, m.sender_kind, m.sender_role, m.sender_name,
    m.sender_model, m.body, m.reply_to, m.mentions_json, m.references_json, m.kind,
    m.created_at_ms, m.pinned
    FROM cryosphere_comm_messages_v1 m
    JOIN cryosphere_comm_channels_v1 c ON c.id = m.channel_id";

pub(crate) fn read_message_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MessageRow> {
    Ok(MessageRow {
        seq: row.get(0)?,
        id: row.get(1)?,
        channel_id: row.get(2)?,
        channel_name: row.get(3)?,
        project_id: row.get(4)?,
        workspace_id: row.get(5)?,
        task_ref: row.get(6)?,
        sender_kind: row.get(7)?,
        sender_role: row.get(8)?,
        sender_name: row.get(9)?,
        sender_model: row.get(10)?,
        body: row.get(11)?,
        reply_to: row.get(12)?,
        mentions_json: row.get(13)?,
        references_json: row.get(14)?,
        kind: row.get(15)?,
        created_at_ms: row.get(16)?,
        pinned: row.get::<_, i64>(17)? != 0,
    })
}

impl MessageRow {
    pub(crate) fn into_message(self) -> VibexResult<HubMessage> {
        let mentions: Vec<String> =
            serde_json::from_str(&self.mentions_json).map_err(|_| hub_storage())?;
        let references: Vec<HubReference> =
            serde_json::from_str(&self.references_json).map_err(|_| hub_storage())?;
        if mentions.len() > 16 || references.len() > HUB_MAX_REFERENCES {
            return Err(hub_storage());
        }
        Ok(HubMessage {
            seq: self.seq,
            id: self.id,
            channel_id: self.channel_id,
            channel_name: self.channel_name,
            project_id: self.project_id,
            workspace_id: self.workspace_id,
            task_ref: self.task_ref,
            sender_kind: self.sender_kind,
            sender_role_id: self.sender_role,
            sender_name: self.sender_name,
            sender_model: self.sender_model,
            body: self.body,
            reply_to: self.reply_to,
            mentions,
            references,
            kind: self.kind,
            created_at_ms: self.created_at_ms,
            pinned: self.pinned,
        })
    }
}

fn has_ascii_token_after(text: &str, prefix: &str, minimum: usize) -> bool {
    text.match_indices(prefix).any(|(index, _)| {
        text[index + prefix.len()..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .take(minimum)
            .count()
            >= minimum
    })
}

fn looks_like_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if [
        "-----begin private key-----",
        "-----begin openssh private key-----",
        "-----begin rsa private key-----",
        "-----begin ec private key-----",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return true;
    }
    if [
        ("sk-", 16),
        ("ghp_", 16),
        ("github_pat_", 16),
        ("glpat-", 16),
        ("xoxb-", 16),
        ("xoxp-", 16),
        ("akia", 16),
    ]
    .iter()
    .any(|(prefix, minimum)| has_ascii_token_after(&lower, prefix, *minimum))
    {
        return true;
    }
    lower.contains("authorization: bearer ")
        || lower.contains("authorization:bearer ")
        || lower.contains("-----begin ") && lower.contains("private key")
}

fn validate_text_chars(value: &str) -> bool {
    !value
        .chars()
        .any(|c| (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

pub(crate) fn validate_hub_body(body: &str) -> VibexResult<()> {
    if body.trim().is_empty()
        || body.len() > HUB_MAX_MESSAGE_BYTES
        || body.chars().count() > HUB_MAX_MESSAGE_BYTES
    {
        return Err(hub_invalid(
            "Messages must be non-empty and at most 32,000 bytes.",
        ));
    }
    if !validate_text_chars(body) {
        return Err(hub_invalid("Messages cannot contain control or bidi characters."));
    }
    if looks_like_secret(body) {
        return Err(hub_invalid(
            "A possible credential was detected. Remove secrets before posting.",
        ));
    }
    Ok(())
}

pub(crate) fn validate_hub_reference(reference: &HubReference) -> VibexResult<()> {
    let kind = reference.kind.trim();
    let value = reference.value.trim();
    if !matches!(
        kind,
        "file" | "commit" | "pull_request" | "url" | "artifact" | "note"
    ) || value.is_empty()
        || value.len() > 512
        || !validate_text_chars(value)
        || looks_like_secret(value)
    {
        return Err(hub_invalid("One of the message references is invalid."));
    }
    if let Some(label) = &reference.label
        && (label.trim().is_empty() || label.chars().count() > 120 || !validate_text_chars(label))
    {
        return Err(hub_invalid("A reference label is invalid."));
    }
    match kind {
        "commit" => {
            if !(7..=64).contains(&value.len()) || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(hub_invalid("A commit reference must be a hexadecimal commit id."));
            }
        }
        "url" => {
            if !(value.starts_with("https://") || value.starts_with("http://"))
                || value.chars().any(char::is_whitespace)
            {
                return Err(hub_invalid("A URL reference must use http or https."));
            }
        }
        "pull_request" | "issue" => {}
        _ => {}
    }
    Ok(())
}

pub(crate) fn validate_hub_references(references: &[HubReference]) -> VibexResult<()> {
    if references.len() > HUB_MAX_REFERENCES {
        return Err(hub_invalid("A message can carry at most eight references."));
    }
    for reference in references {
        validate_hub_reference(reference)?;
    }
    Ok(())
}

pub(crate) fn normalize_hub_text(body: &str) -> String {
    body.split_whitespace().collect::<String>().to_lowercase()
}

pub(crate) fn validate_hub_kind(kind: &str, human: bool) -> VibexResult<()> {
    if human {
        if !matches!(kind, "message" | "verification_request") {
            return Err(hub_invalid(
                "Owner messages are ordinary messages or independent verification requests.",
            ));
        }
        return Ok(());
    }
    if !matches!(
        kind,
        "message"
            | "assistance_request"
            | "escalation"
            | "verification_request"
            | "verification_result"
    ) {
        return Err(hub_invalid(
            "Message kind must be message, assistance_request, escalation, verification_request or verification_result.",
        ));
    }
    Ok(())
}

pub(crate) fn verification_verdict(body: &str) -> Option<&'static str> {
    let first = body
        .split_whitespace()
        .next()?
        .trim_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_ascii_lowercase();
    match first.as_str() {
        "verified" => Some("verified"),
        "refuted" => Some("refuted"),
        "inconclusive" => Some("inconclusive"),
        _ => None,
    }
}

pub(crate) fn sanitize_hub_model(model: Option<&str>) -> Option<String> {
    model
        .filter(|model| {
            !model.is_empty()
                && model.len() <= 160
                && model
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || " ._-:/+()".contains(c))
                && !model.contains("://")
                && !model.starts_with("sk-")
        })
        .map(str::to_owned)
}

pub(crate) fn sender_model_for_session(
    conn: &Connection,
    session_id: &VibexSessionId,
    fallback: Option<&str>,
) -> Option<String> {
    let runtime_model = AgentSessionRuntimeRepository::get_runtime_state(conn, session_id)
        .ok()
        .flatten()
        .and_then(|state| state.effective_runtime_selection)
        .and_then(|selection| selection.model_id().map(str::to_owned));
    sanitize_hub_model(runtime_model.as_deref().or(fallback))
}

pub(crate) fn role_effective_model(
    conn: &Connection,
    agent: &WorkforceAgent,
) -> Option<String> {
    if let Some(session_id) = &agent.session_id
        && let Ok(Some(state)) = AgentSessionRuntimeRepository::get_runtime_state(conn, session_id)
        && let Some(model) = state
            .effective_runtime_selection
            .and_then(|selection| selection.model_id().map(str::to_owned))
    {
        return Some(model);
    }
    agent
        .current_model
        .clone()
        .or_else(|| agent.default_model.clone())
        .or_else(|| agent.preferred_model.clone())
}

pub(crate) fn role_is_standby(conn: &Connection, agent: &WorkforceAgent) -> bool {
    standby_for_model(role_effective_model(conn, agent).as_deref())
}

pub(crate) fn hub_member_rows(
    conn: &Connection,
    channel_id: &str,
) -> VibexResult<Vec<(String, String)>> {
    let mut stmt = conn
        .prepare(
            "SELECT role_id, notify FROM cryosphere_comm_members_v1
             WHERE channel_id = ?1 ORDER BY joined_at_ms, role_id",
        )
        .map_err(|_| hub_storage())?;
    let rows = stmt
        .query_map([channel_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|_| hub_storage())?;
    let mut members = Vec::new();
    for row in rows {
        let (role_id, notify) = row.map_err(|_| hub_storage())?;
        validate_notify(&notify)?;
        members.push((role_id, notify));
    }
    Ok(members)
}

pub(crate) fn hub_is_member(
    conn: &Connection,
    channel_id: &str,
    role_id: &str,
) -> VibexResult<bool> {
    conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM cryosphere_comm_members_v1
             WHERE channel_id = ?1 AND role_id = ?2
         )",
        params![channel_id, role_id],
        |row| row.get::<_, i64>(0),
    )
    .map(|value| value != 0)
    .map_err(|_| hub_storage())
}

fn hub_channel_for_read(
    conn: &Connection,
    channel_id: &str,
    actor: Option<&HubActorContext>,
) -> VibexResult<ChannelRow> {
    let channel = channel_row(conn, channel_id)?;
    if let Some(actor) = actor {
        if channel.project_id != actor.project_id || channel.workspace_id != actor.workspace_id {
            return Err(hub_unavailable());
        }
        if channel.private && !hub_is_member(conn, channel_id, &actor.role_id)? {
            return Err(hub_unavailable());
        }
    }
    Ok(channel)
}

fn message_row_to_hit(row: MessageRow) -> HubSearchHit {
    let truncated = row.body.chars().count() > HUB_SEARCH_EXCERPT_CHARS;
    let excerpt = row
        .body
        .chars()
        .take(HUB_SEARCH_EXCERPT_CHARS)
        .collect::<String>();
    HubSearchHit {
        seq: row.seq,
        id: row.id,
        channel_id: row.channel_id,
        channel_name: row.channel_name,
        sender_kind: row.sender_kind,
        sender_role_id: row.sender_role,
        sender_name: row.sender_name,
        sender_model: row.sender_model,
        kind: row.kind,
        created_at_ms: row.created_at_ms,
        pinned: row.pinned,
        excerpt,
        truncated,
    }
}

fn escape_like(query: &str) -> String {
    let mut escaped = String::with_capacity(query.len() + 2);
    escaped.push('%');
    for c in query.chars() {
        match c {
            '\\' | '%' | '_' => {
                escaped.push('\\');
                escaped.push(c);
            }
            _ => escaped.push(c),
        }
    }
    escaped.push('%');
    escaped
}

pub(crate) fn read_hub_channel_messages(
    conn: &Connection,
    request: &HubReadRequest,
    actor: Option<&HubActorContext>,
    max_limit: u32,
) -> VibexResult<HubPage> {
    let channel = hub_channel_for_read(conn, &request.channel, actor)?;
    if request.after_seq.is_some() && request.before_seq.is_some() {
        return Err(hub_invalid("Use afterSeq or beforeSeq, not both."));
    }
    if request.after_seq.is_some_and(|seq| seq < 0) || request.before_seq.is_some_and(|seq| seq < 0) {
        return Err(hub_invalid("Message sequence cursors must be non-negative."));
    }
    let limit = request.limit.unwrap_or(HUB_READ_DEFAULT);
    if limit == 0 || limit > max_limit.min(HUB_READ_MAX) {
        return Err(hub_invalid("The message page limit is outside the allowed range."));
    }
    let query_limit = i64::from(limit) + 1;
    let mut rows: Vec<MessageRow>;
    let descending;
    if let Some(root) = request.thread_root.as_deref() {
        if request.after_seq.is_some() || request.before_seq.is_some() {
            return Err(hub_invalid("Thread views do not accept message sequence cursors."));
        }
        if root.trim().is_empty() || root.len() > 200 {
            return Err(hub_invalid("A valid thread root message id is required."));
        }
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM cryosphere_comm_messages_v1
                     WHERE channel_id = ?1 AND id = ?2
                 )",
                params![request.channel, root],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|_| hub_storage())?
            != 0;
        if !exists {
            return Err(hub_invalid("The thread root is not in this channel."));
        }
        descending = false;
        let sql = format!(
            "WITH RECURSIVE hub_thread(id) AS (
                 SELECT id FROM cryosphere_comm_messages_v1
                 WHERE channel_id = ?1 AND id = ?2
                 UNION ALL
                 SELECT reply.id FROM cryosphere_comm_messages_v1 reply
                 JOIN hub_thread parent ON reply.reply_to = parent.id
                 WHERE reply.channel_id = ?1
             )
             {HUB_MESSAGE_SELECT}
             WHERE m.channel_id = ?1 AND m.id IN (SELECT id FROM hub_thread)
             ORDER BY m.seq ASC LIMIT ?3"
        );
        let mut stmt = conn.prepare(&sql).map_err(|_| hub_storage())?;
        let mapped = stmt
            .query_map(
                params![request.channel, root, query_limit],
                read_message_row,
            )
            .map_err(|_| hub_storage())?;
        rows = mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| hub_storage())?;
    } else if let Some(before) = request.before_seq {
        descending = true;
        let sql = format!(
            "{HUB_MESSAGE_SELECT} WHERE m.channel_id = ?1 AND m.seq < ?2
             ORDER BY m.seq DESC LIMIT ?3"
        );
        let mut stmt = conn.prepare(&sql).map_err(|_| hub_storage())?;
        let mapped = stmt
            .query_map(params![request.channel, before, query_limit], read_message_row)
            .map_err(|_| hub_storage())?;
        rows = mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| hub_storage())?;
    } else if let Some(after) = request.after_seq {
        descending = false;
        let sql = format!(
            "{HUB_MESSAGE_SELECT} WHERE m.channel_id = ?1 AND m.seq > ?2
             ORDER BY m.seq ASC LIMIT ?3"
        );
        let mut stmt = conn.prepare(&sql).map_err(|_| hub_storage())?;
        let mapped = stmt
            .query_map(params![request.channel, after, query_limit], read_message_row)
            .map_err(|_| hub_storage())?;
        rows = mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| hub_storage())?;
    } else {
        descending = true;
        let sql = format!(
            "{HUB_MESSAGE_SELECT} WHERE m.channel_id = ?1
             ORDER BY m.seq DESC LIMIT ?2"
        );
        let mut stmt = conn.prepare(&sql).map_err(|_| hub_storage())?;
        let mapped = stmt
            .query_map(params![request.channel, query_limit], read_message_row)
            .map_err(|_| hub_storage())?;
        rows = mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| hub_storage())?;
    }
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    if descending {
        rows.reverse();
    }
    let next_before_seq = if descending && has_more {
        rows.first().map(|row| row.seq)
    } else {
        None
    };
    let next_after_seq = if !descending && has_more {
        rows.last().map(|row| row.seq)
    } else {
        None
    };
    let channel_name = conn
        .query_row(
            "SELECT name FROM cryosphere_comm_channels_v1 WHERE id = ?1",
            [&request.channel],
            |row| row.get::<_, String>(0),
        )
        .map_err(|_| hub_storage())?;
    let mut messages = Vec::with_capacity(rows.len());
    for row in rows {
        messages.push(row.into_message()?);
    }
    if let Some(actor) = actor
        && request.thread_root.is_none()
        && request.after_seq.is_none()
        && request.before_seq.is_none()
        && let Some(last) = messages.last()
    {
        let _ = conn.execute(
            "UPDATE cryosphere_comm_members_v1
             SET last_read_seq = MAX(last_read_seq, ?3)
             WHERE channel_id = ?1 AND role_id = ?2",
            params![request.channel, actor.role_id, last.seq],
        );
    }
    let _ = channel;
    let thread = match request.thread_root.as_deref() {
        Some(root) => conn
            .query_row(
                "SELECT root_id, closed_at_ms, closed_by, close_reason, low_novelty_streak
                 FROM cryosphere_comm_threads_v1
                 WHERE channel_id = ?1 AND root_id = ?2",
                params![request.channel, root],
                |row| {
                    Ok(HubThread {
                        root_id: row.get(0)?,
                        closed: row.get::<_, Option<i64>>(1)?.is_some(),
                        closed_by: row.get(2)?,
                        close_reason: row.get(3)?,
                        low_novelty_streak: u32::try_from(row.get::<_, i64>(4)?).unwrap_or(0),
                    })
                },
            )
            .optional()
            .map_err(|_| hub_storage())?
            .or_else(|| {
                Some(HubThread {
                    root_id: root.to_owned(),
                    closed: false,
                    closed_by: None,
                    close_reason: None,
                    low_novelty_streak: 0,
                })
            }),
        None => None,
    };
    Ok(HubPage {
        channel_id: request.channel.clone(),
        channel_name,
        messages,
        has_more,
        next_before_seq,
        next_after_seq,
        thread,
        generated_at_ms: unix_timestamp_ms(),
    })
}

pub(crate) fn search_hub_messages(
    conn: &Connection,
    request: &HubSearchRequest,
    actor: Option<&HubActorContext>,
) -> VibexResult<HubSearchResults> {
    let query = request.query.trim();
    if query.chars().count() < 2 || query.chars().count() > 200 {
        return Err(hub_invalid("Search needs 2 to 200 characters."));
    }
    let limit = request.limit.unwrap_or(HUB_SEARCH_DEFAULT);
    if limit == 0 || limit > HUB_SEARCH_MAX {
        return Err(hub_invalid("Search limit is outside the allowed range."));
    }
    if let Some(actor) = actor
        && (request.project_id != actor.project_id || request.workspace_id != actor.workspace_id)
    {
        return Err(hub_unavailable());
    }
    if let Some(channel_id) = request.channel.as_deref() {
        let channel = hub_channel_for_read(conn, channel_id, actor)?;
        if channel.project_id != request.project_id || channel.workspace_id != request.workspace_id
        {
            return Err(hub_unavailable());
        }
    }
    let pattern = escape_like(query);
    let mut hits = Vec::new();
    if let Some(actor) = actor {
        let sql = format!(
            "{HUB_MESSAGE_SELECT}
             WHERE c.project_id = ?1 AND c.workspace_id = ?2
               AND (?3 IS NULL OR c.id = ?3)
               AND LOWER(m.body) LIKE ?4 ESCAPE '\\'
               AND (c.private = 0 OR EXISTS (
                   SELECT 1 FROM cryosphere_comm_members_v1 mem
                   WHERE mem.channel_id = c.id AND mem.role_id = ?5
               ))
             ORDER BY m.seq DESC LIMIT ?6"
        );
        let mut stmt = conn.prepare(&sql).map_err(|_| hub_storage())?;
        let mapped = stmt
            .query_map(
                params![
                    request.project_id,
                    request.workspace_id,
                    request.channel,
                    pattern,
                    actor.role_id,
                    i64::from(limit)
                ],
                read_message_row,
            )
            .map_err(|_| hub_storage())?;
        for row in mapped {
            hits.push(message_row_to_hit(row.map_err(|_| hub_storage())?));
        }
    } else {
        let sql = format!(
            "{HUB_MESSAGE_SELECT}
             WHERE c.project_id = ?1 AND c.workspace_id = ?2
               AND (?3 IS NULL OR c.id = ?3)
               AND LOWER(m.body) LIKE ?4 ESCAPE '\\'
             ORDER BY m.seq DESC LIMIT ?5"
        );
        let mut stmt = conn.prepare(&sql).map_err(|_| hub_storage())?;
        let mapped = stmt
            .query_map(
                params![
                    request.project_id,
                    request.workspace_id,
                    request.channel,
                    pattern,
                    i64::from(limit)
                ],
                read_message_row,
            )
            .map_err(|_| hub_storage())?;
        for row in mapped {
            hits.push(message_row_to_hit(row.map_err(|_| hub_storage())?));
        }
    }
    Ok(HubSearchResults {
        hits,
        generated_at_ms: unix_timestamp_ms(),
    })
}

pub(crate) fn recent_hub_messages(
    conn: &Connection,
    channel_id: &str,
    limit: i64,
) -> VibexResult<Vec<HubMessage>> {
    let sql = format!(
        "{HUB_MESSAGE_SELECT} WHERE m.channel_id = ?1 ORDER BY m.seq DESC LIMIT ?2"
    );
    let mut stmt = conn.prepare(&sql).map_err(|_| hub_storage())?;
    let mapped = stmt
        .query_map(params![channel_id, limit], read_message_row)
        .map_err(|_| hub_storage())?;
    let mut messages = Vec::new();
    for row in mapped {
        messages.push(row.map_err(|_| hub_storage())?.into_message()?);
    }
    Ok(messages)
}

pub(crate) fn load_hub_message_by_seq(
    conn: &Connection,
    seq: i64,
) -> VibexResult<Option<HubMessage>> {
    let sql = format!("{HUB_MESSAGE_SELECT} WHERE m.seq = ?1");
    let row = conn
        .query_row(&sql, [seq], read_message_row)
        .optional()
        .map_err(|_| hub_storage())?;
    row.map(MessageRow::into_message).transpose()
}

pub(crate) fn load_hub_message_by_id(
    conn: &Connection,
    channel_id: &str,
    id: &str,
) -> VibexResult<Option<HubMessage>> {
    let sql = format!("{HUB_MESSAGE_SELECT} WHERE m.channel_id = ?1 AND m.id = ?2");
    let row = conn
        .query_row(&sql, params![channel_id, id], read_message_row)
        .optional()
        .map_err(|_| hub_storage())?;
    row.map(MessageRow::into_message).transpose()
}

pub(crate) fn load_hub_deliveries_for_message(
    conn: &Connection,
    message_seq: i64,
) -> VibexResult<Vec<HubDelivery>> {
    let mut stmt = conn
        .prepare(
            "SELECT d.message_seq, d.channel_id, d.target_role, d.target_session,
                    d.submission_key, d.status, d.reason, d.created_at_ms, d.updated_at_ms
             FROM cryosphere_comm_deliveries_v1 d
             WHERE d.message_seq = ?1
             ORDER BY d.target_role",
        )
        .map_err(|_| hub_storage())?;
    let mapped = stmt
        .query_map([message_seq], |row| {
            Ok(HubDelivery {
                message_seq: row.get(0)?,
                channel_id: row.get(1)?,
                target_role: row.get(2)?,
                target_name: None,
                target_session: row
                    .get::<_, Option<String>>(3)?
                    .and_then(|id| VibexSessionId::parse(id).ok()),
                submission_key: row.get(4)?,
                status: row.get(5)?,
                reason: row.get(6)?,
                created_at_ms: row.get(7)?,
                updated_at_ms: row.get(8)?,
            })
        })
        .map_err(|_| hub_storage())?;
    let mut deliveries = Vec::new();
    for row in mapped {
        deliveries.push(row.map_err(|_| hub_storage())?);
    }
    Ok(deliveries)
}

fn hub_actor_context_from(
    conn: &Connection,
    book: &WorkforceBook,
    actor: &VibexUseActor,
) -> VibexResult<HubActorContext> {
    let session = SessionRepository::get(conn, &actor.session_id)
        .map_err(|_| hub_storage())?
        .ok_or_else(hub_unavailable)?;
    if session.deleted_at_ms.is_some()
        || session.archived_at_ms.is_some()
        || session.transport != vibex_core::SessionTransport::Acp
        || matches!(session.state, AgentSessionState::Closed | AgentSessionState::Archived)
        || vibex_db::BotSessionRepository::get_by_session(conn, &session.id)
            .map_err(|_| hub_storage())?
            .is_some()
        || vibex_db::SessionSideChatRepository::is_side_chat(conn, &session.id)
            .map_err(|_| hub_storage())?
    {
        return Err(hub_unavailable());
    }
    let agent = book
        .agents
        .iter()
        .find(|agent| {
            agent.enabled
                && agent.session_id.as_ref() == Some(&actor.session_id)
                && agent
                    .provider_agent
                    .as_deref()
                    .is_none_or(|provider| provider == session.agent_id.as_str())
        })
        .ok_or_else(hub_unavailable)?;
    require_hub_enabled(
        conn,
        session.project_id.as_str(),
        session.workspace_id.as_str(),
    )?;
    let roster = hub_roles(
        conn,
        session.project_id.as_str(),
        session.workspace_id.as_str(),
    )?;
    if !roster.contains(&agent.id) {
        return Err(hub_unavailable());
    }
    Ok(HubActorContext {
        role_id: agent.id.clone(),
        name: agent.name.clone(),
        role: agent.role.clone(),
        session_id: session.id,
        project_id: session.project_id.as_str().to_owned(),
        workspace_id: session.workspace_id.as_str().to_owned(),
    })
}

impl VibexUseService {
    pub fn hub_read(&self, request: HubReadRequest) -> VibexResult<HubPage> {
        if request.channel.trim().is_empty() {
            return Err(hub_invalid("A channel id is required."));
        }
        let conn = self.open()?;
        if !hub_tables_exist(&conn)? {
            return Err(hub_unavailable());
        }
        ensure_hub_tables(&conn)?;
        read_hub_channel_messages(&conn, &request, None, HUB_READ_MAX)
    }

    pub fn hub_search(&self, request: HubSearchRequest) -> VibexResult<HubSearchResults> {
        validate_scope_id(&request.project_id, "project")?;
        validate_scope_id(&request.workspace_id, "workspace")?;
        let conn = self.open()?;
        if !hub_tables_exist(&conn)? {
            return Err(hub_unavailable());
        }
        search_hub_messages(&conn, &request, None)
    }

    pub(crate) fn load_hub_actor_context(
        &self,
        actor: &VibexUseActor,
    ) -> VibexResult<HubActorContext> {
        let book = self.hierarchy_snapshot()?;
        let conn = self.open()?;
        hub_actor_context_from(&conn, &book, actor)
    }
}
