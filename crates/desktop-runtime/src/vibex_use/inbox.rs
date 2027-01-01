//! Owner-facing agent inbox: every pending request and the latest report from
//! each chat, read from the durable runtime database so the Home page can show
//! them together instead of the owner hunting through each conversation.

use super::*;
use std::collections::HashMap;

/// One request needing the owner's attention, or one latest agent message.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CryosphereInboxItem {
    /// `permission` (an approval card), `elicitation` (a question from an
    /// agent) or `agent_message` (the latest completed report of a chat).
    pub kind: String,
    pub session_id: String,
    pub session_title: String,
    pub agent_id: String,
    pub title: String,
    pub detail: String,
    pub at_ms: i64,
}

/// The Home page inbox, newest first in both lists.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CryosphereInbox {
    /// Pending permission cards and agent questions across every chat.
    pub requests: Vec<CryosphereInboxItem>,
    /// The latest completed agent message of each chat, newest first.
    pub messages: Vec<CryosphereInboxItem>,
    pub generated_at_ms: i64,
}

/// Collapses whitespace and clips long command lines or reports so one row
/// cannot grow unbounded on the Home page.
fn clip(text: &str, max_chars: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max_chars {
        return line;
    }
    let mut out = line
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect::<String>();
    out.push('…');
    out
}

fn risk_label(category: &vibex_core::PermissionRiskCategory) -> String {
    serde_json::to_value(category)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
        .replace('_', " ")
}

impl VibexUseService {
    /// Reads the owner inbox: pending permission requests, pending agent
    /// questions and the latest completed agent message of each live chat.
    /// The query is read-only and bounded (10 messages, 40 requests).
    pub fn cryosphere_inbox(&self) -> VibexResult<CryosphereInbox> {
        let conn = self.open()?;
        let sessions = vibex_db::SessionRepository::list(&conn, false)?;
        let by_id: HashMap<&str, &AgentSession> = sessions
            .iter()
            .map(|session| (session.id.as_str(), session))
            .collect();
        let meta = |session_id: &str| -> (String, String) {
            by_id
                .get(session_id)
                .map(|session| (session.title.clone(), session.agent_id.to_string()))
                .unwrap_or_else(|| ("Unknown chat".to_string(), String::new()))
        };

        let mut requests = Vec::new();
        for request in vibex_db::PermissionRepository::list_all_pending(&conn)? {
            let (session_title, agent_id) = meta(request.session_id.as_str());
            let risk = risk_label(&request.risk_category);
            requests.push(CryosphereInboxItem {
                kind: "permission".into(),
                session_id: request.session_id.as_str().to_owned(),
                session_title,
                agent_id,
                title: if risk.is_empty() {
                    "Approval needed".into()
                } else {
                    format!("Approval needed · {risk}")
                },
                detail: clip(&request.title, 320),
                at_ms: request.requested_at_ms,
            });
        }
        for request in vibex_db::ElicitationRepository::list_all_pending(&conn)? {
            let (session_title, agent_id) = meta(request.session_id.as_str());
            let title = request
                .title
                .clone()
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| "Question from agent".into());
            requests.push(CryosphereInboxItem {
                kind: "elicitation".into(),
                session_id: request.session_id.as_str().to_owned(),
                session_title,
                agent_id,
                title,
                detail: clip(&request.message, 320),
                at_ms: request.requested_at_ms,
            });
        }
        requests.sort_by(|left, right| right.at_ms.cmp(&left.at_ms));
        requests.truncate(40);

        // One latest completed agent message per chat; newest chats first so a
        // large history cannot hide what just arrived.
        let mut ordered: Vec<&AgentSession> = sessions
            .iter()
            .filter(|session| session.deleted_at_ms.is_none() && session.archived_at_ms.is_none())
            .collect();
        ordered.sort_by(|left, right| right.updated_at_ms.cmp(&left.updated_at_ms));
        let mut messages = Vec::new();
        for session in ordered {
            let latest: Option<(String, i64)> = conn
                .query_row(
                    "SELECT payload_json, timestamp_ms FROM agent_timeline_items \
                     WHERE session_id = ?1 AND kind = 'agent_message' \
                     ORDER BY sequence DESC LIMIT 1",
                    [session.id.as_str()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .ok()
                .flatten();
            let Some((raw, at_ms)) = latest else {
                continue;
            };
            let text = serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|value| {
                    value
                        .get("data")
                        .and_then(|data| data.get("text"))
                        .or_else(|| value.get("text"))
                        .and_then(|text| text.as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            let detail = clip(&text, 420);
            if detail.is_empty() {
                continue;
            }
            messages.push(CryosphereInboxItem {
                kind: "agent_message".into(),
                session_id: session.id.as_str().to_owned(),
                session_title: session.title.clone(),
                agent_id: session.agent_id.to_string(),
                title: session.title.clone(),
                detail,
                at_ms,
            });
            if messages.len() >= 10 {
                break;
            }
        }
        messages.sort_by(|left, right| right.at_ms.cmp(&left.at_ms));

        Ok(CryosphereInbox {
            requests,
            messages,
            generated_at_ms: unix_timestamp_ms(),
        })
    }
}
