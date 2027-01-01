//! Owner-authored messages to two to six local ACP chats.
//!
//! Group chat is deliberately not a tool, broker or remote capability: only the
//! local desktop owner reaches this boundary. Every recipient is re-read from
//! the durable runtime at dispatch, its queued submission is the ordinary
//! per-chat `MessageSubmissionCoordinator` entry, and each recipient outcome is
//! reconciled from that submission's durable status. A dispatch key keeps a
//! retry after a partial failure from submitting to a chat that already has
//! its message.
use super::*;
use serde::{Deserialize, Serialize};
use vibex_core::{
    MessageSubmissionId, MessageSubmissionStatus, SendAgentMessageRequest, UserMessageDelivery,
};
use vibex_db::MessageSubmissionRepository;

pub const GROUP_MIN_RECIPIENTS: usize = 2;
pub const GROUP_MAX_RECIPIENTS: usize = 6;
pub const GROUP_MAX_MESSAGE_BYTES: usize = 16_000;

/// One chat the owner selected, with the binding and selection that were on
/// screen during review. Both are optional for compatibility, but the desktop
/// sends them so an account, model or attachment change fails that recipient.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupRecipient {
    pub session_id: VibexSessionId,
    #[serde(default)]
    pub binding_id: Option<vibex_core::RuntimeBindingId>,
    #[serde(default)]
    pub selection: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupSendRequest {
    pub dispatch_key: String,
    pub message: String,
    pub recipients: Vec<GroupRecipient>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupOutcomeStatus {
    Queued,
    Delivered,
    Failed,
    Uncertain,
    Skipped,
}
impl GroupOutcomeStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Delivered => "Delivered",
            Self::Failed => "Failed",
            Self::Uncertain => "Delivery uncertain",
            Self::Skipped => "Not sent",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupRecipientOutcome {
    pub session_id: VibexSessionId,
    pub status: GroupOutcomeStatus,
    pub submission_id: Option<MessageSubmissionId>,
    pub message_idempotency_key: String,
    pub error_code: Option<String>,
    #[serde(default)]
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupSendResult {
    pub dispatch_key: String,
    pub outcomes: Vec<GroupRecipientOutcome>,
}

#[derive(Clone)]
struct Verified {
    effective: SessionRuntimeSelection,
}

fn rejected(code: &str, message: &str) -> VibexError {
    VibexError::conflict(code, message)
}

/// Provider/storage error details never enter a recipient outcome. Only our
/// fixed, owner-readable validation copy crosses this boundary.
fn safe_error(error: &VibexError) -> (String, String) {
    if error.code.starts_with("group_") {
        (error.code.clone(), error.message.clone())
    } else {
        (
            "group_unavailable".into(),
            "The runtime could not verify this chat. Review the chats and try again.".into(),
        )
    }
}

fn key_for(dispatch_key: &str, session: &VibexSessionId) -> String {
    let key = format!("group-{dispatch_key}-{}", session.as_str());
    key.chars().take(256).collect()
}

fn validate_request(request: GroupSendRequest) -> VibexResult<GroupSendRequest> {
    let dispatch_key = request.dispatch_key.trim();
    if dispatch_key.is_empty()
        || dispatch_key.len() > 96
        || !dispatch_key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return Err(VibexError::validation(
            "group_dispatch_key_invalid",
            "The group dispatch key is invalid.",
        ));
    }
    if request.message.trim().is_empty() || request.message.len() > GROUP_MAX_MESSAGE_BYTES {
        return Err(VibexError::validation(
            "group_message_invalid",
            "Enter a message of up to 16,000 bytes.",
        ));
    }
    if !(GROUP_MIN_RECIPIENTS..=GROUP_MAX_RECIPIENTS).contains(&request.recipients.len()) {
        return Err(VibexError::validation(
            "group_recipients_invalid",
            "Choose between 2 and 6 chats for a group message.",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    if !request
        .recipients
        .iter()
        .all(|recipient| seen.insert(recipient.session_id.as_str()))
    {
        return Err(VibexError::validation(
            "group_recipients_invalid",
            "Each chat can appear only once in a group message.",
        ));
    }
    Ok(GroupSendRequest {
        dispatch_key: dispatch_key.to_owned(),
        ..request
    })
}

fn verify_recipient(
    conn: &DbConnection,
    manager: &AgentManager,
    recipient: &GroupRecipient,
) -> VibexResult<Verified> {
    let id = &recipient.session_id;
    let session = SessionRepository::get(conn, id)?
        .ok_or_else(|| rejected("group_session_missing", "This chat no longer exists."))?;
    if session.deleted_at_ms.is_some() {
        return Err(rejected(
            "group_session_missing",
            "This chat no longer exists.",
        ));
    }
    if session.archived_at_ms.is_some() {
        return Err(rejected(
            "group_session_archived",
            "This chat is archived and cannot receive group messages.",
        ));
    }
    if session.transport != vibex_core::SessionTransport::Acp {
        return Err(rejected(
            "group_transport",
            "Only local ACP chats can receive group messages.",
        ));
    }
    if session.safety.bypass_all_permissions
        || !session.safety.ask_on_risk
        || session.safety.permission_mode == vibex_core::PermissionMode::BypassAll
    {
        return Err(rejected(
            "group_permissions",
            "This chat bypasses permission checks and is not eligible.",
        ));
    }
    if vibex_db::BotSessionRepository::get_by_session(conn, id)?.is_some() {
        return Err(rejected(
            "group_bot",
            "Bot chats use their own group rooms and are not eligible here.",
        ));
    }
    if vibex_db::SessionSideChatRepository::is_side_chat(conn, id)? {
        return Err(rejected(
            "group_side_chat",
            "Side chats cannot receive group messages.",
        ));
    }
    if vibex_db::delegation_cancellation_fence(conn, id)?.is_some() {
        return Err(rejected(
            "group_busy",
            "This chat is being reassigned or cancelled.",
        ));
    }
    if session.state != AgentSessionState::Idle || manager.session_turn_in_flight(id) {
        return Err(rejected(
            "group_busy",
            "This chat is busy. Wait for it to finish and review again.",
        ));
    }
    if vibex_db::agent_threads::awaiting_owner(conn, id)? {
        return Err(rejected(
            "group_approval",
            "This chat has a pending decision. Resolve it before sending.",
        ));
    }
    if MessageSubmissionRepository::has_non_terminal_for_session(conn, id)? {
        return Err(rejected(
            "group_busy",
            "This chat already has a queued or running message.",
        ));
    }
    let state = AgentSessionRuntimeRepository::get_runtime_state(conn, id)?
        .ok_or_else(|| rejected("group_runtime", "This chat has no runtime yet."))?;
    if state.runtime_selection_status != Some(vibex_core::SessionRuntimeSelectionStatus::Ready)
        || state.pending_switch_id.is_some()
    {
        return Err(rejected(
            "group_runtime",
            "This chat's model or account is still changing. Review the chats again.",
        ));
    }
    let effective = state
        .effective_runtime_selection
        .clone()
        .ok_or_else(|| rejected("group_runtime", "This chat has no effective runtime."))?;
    if state.desired_runtime_selection.as_ref() != Some(&effective)
        || effective.agent_id != session.agent_id
    {
        return Err(rejected(
            "group_runtime",
            "This chat's model or account changed. Review the chats again.",
        ));
    }
    let binding_id = state
        .current_binding_id
        .clone()
        .ok_or_else(|| rejected("group_runtime", "This chat has no runtime binding."))?;
    let binding = vibex_db::RuntimeBindingRepository::get(conn, &binding_id)?
        .ok_or_else(|| rejected("group_runtime", "This chat has no runtime binding."))?;
    if binding.session_id != session.id
        || binding.agent_id != session.agent_id
        || binding.auth_source != effective.auth_source
    {
        return Err(rejected(
            "group_changed",
            "A chat changed account or runtime. Review the message again.",
        ));
    }
    if recipient
        .binding_id
        .as_ref()
        .is_some_and(|expected| expected != &binding_id)
        || (!recipient.selection.is_empty()
            && recipient.selection != selection_fingerprint(&effective))
    {
        return Err(rejected(
            "group_changed",
            "A chat changed since you reviewed it. Review the message again.",
        ));
    }
    Ok(Verified { effective })
}

fn outcome_from_record(record: &vibex_db::MessageSubmissionRecord) -> GroupRecipientOutcome {
    let (status, message) = match record.status {
        MessageSubmissionStatus::AwaitingRuntime
        | MessageSubmissionStatus::ReadyToDispatch
        | MessageSubmissionStatus::AboutToPrompt => {
            (GroupOutcomeStatus::Queued, "Queued for this chat.")
        }
        MessageSubmissionStatus::Dispatched | MessageSubmissionStatus::Completed => {
            (GroupOutcomeStatus::Delivered, "Delivered to this chat.")
        }
        MessageSubmissionStatus::Failed => (
            GroupOutcomeStatus::Failed,
            "The message failed before reaching this chat.",
        ),
        MessageSubmissionStatus::Cancelled => (
            GroupOutcomeStatus::Failed,
            "This message was cancelled before it reached this chat.",
        ),
        MessageSubmissionStatus::AmbiguousPromptDispatch => (
            GroupOutcomeStatus::Uncertain,
            "The runtime could not confirm delivery. Check this chat before trying again.",
        ),
    };
    GroupRecipientOutcome {
        session_id: record.session_id.clone(),
        status,
        submission_id: Some(record.submission_id.clone()),
        message_idempotency_key: record.message_idempotency_key.clone(),
        error_code: record.error_code.clone(),
        message: message.into(),
    }
}

fn missing_outcome(
    session: &VibexSessionId,
    key: &str,
    status: GroupOutcomeStatus,
    message: &str,
) -> GroupRecipientOutcome {
    GroupRecipientOutcome {
        session_id: session.clone(),
        status,
        submission_id: None,
        message_idempotency_key: key.to_owned(),
        error_code: None,
        message: message.into(),
    }
}

impl VibexUseService {
    /// Owner-only dispatch. No tool, broker or remote RPC exposes this method.
    /// All recipients are re-validated from the durable database before the
    /// first submission is prepared. Once a submission exists, retrying the
    /// same dispatch key reports it instead of submitting it again.
    pub fn group_send(&self, request: GroupSendRequest) -> VibexResult<GroupSendResult> {
        let request = validate_request(request)?;
        let coordinator = self.require_coordinator()?;
        let conn = self.open()?;
        let keys = request
            .recipients
            .iter()
            .map(|recipient| key_for(&request.dispatch_key, &recipient.session_id))
            .collect::<Vec<_>>();
        let mut outcomes: Vec<Option<GroupRecipientOutcome>> =
            (0..request.recipients.len()).map(|_| None).collect();
        let mut pending = Vec::new();
        for (index, (recipient, key)) in request.recipients.iter().zip(keys.iter()).enumerate() {
            if let Some(record) =
                MessageSubmissionRepository::get_by_key(&conn, &recipient.session_id, key)?
            {
                if let Some(payload) =
                    MessageSubmissionRepository::get_payload(&conn, &record.submission_id)?
                    && payload.request.text != request.message
                {
                    return Err(VibexError::conflict(
                        "group_dispatch_conflict",
                        "This dispatch key was already used for a different message.",
                    ));
                }
                outcomes[index] = Some(outcome_from_record(&record));
            } else {
                pending.push(index);
            }
        }
        if pending.is_empty() {
            return Ok(GroupSendResult {
                dispatch_key: request.dispatch_key.clone(),
                outcomes: outcomes.into_iter().flatten().collect(),
            });
        }
        // Scope: every recipient that still exists must share one project and
        // workspace with every other recipient. Missing chats fail their own
        // outcome below; they do not widen the scope of the others.
        let mut scope: Option<(vibex_core::ProjectId, vibex_core::WorkspaceId)> = None;
        let mut scope_mismatch = false;
        for recipient in &request.recipients {
            if let Some(session) = SessionRepository::get(&conn, &recipient.session_id)? {
                match &scope {
                    Some((project, workspace))
                        if *project != session.project_id
                            || *workspace != session.workspace_id =>
                    {
                        scope_mismatch = true
                    }
                    None => {
                        scope = Some((session.project_id.clone(), session.workspace_id.clone()))
                    }
                    _ => {}
                }
            }
        }
        if scope_mismatch {
            return Err(VibexError::validation(
                "group_scope",
                "All chats in a group message must share one project and workspace.",
            ));
        }
        let mut verified = std::collections::BTreeMap::new();
        let mut failures = std::collections::BTreeMap::new();
        for &index in &pending {
            match verify_recipient(
                &conn,
                &self.manager,
                &request.recipients[index],
            ) {
                Ok(value) => {
                    verified.insert(index, value);
                }
                Err(error) => {
                    failures.insert(index, safe_error(&error));
                }
            }
        }
        if !failures.is_empty() {
            // All-or-nothing admission: do not queue a subset when the
            // reviewed set cannot be verified as a whole.
            for &index in &pending {
                let session = &request.recipients[index].session_id;
                let key = &keys[index];
                outcomes[index] = Some(match failures.get(&index) {
                    Some((code, message)) => {
                        let mut outcome =
                            missing_outcome(session, key, GroupOutcomeStatus::Failed, message);
                        outcome.error_code = Some(code.clone());
                        outcome
                    }
                    None => missing_outcome(
                        session,
                        key,
                        GroupOutcomeStatus::Skipped,
                        "Not sent because another chat could not be verified.",
                    ),
                });
            }
            return Ok(GroupSendResult {
                dispatch_key: request.dispatch_key.clone(),
                outcomes: outcomes.into_iter().flatten().collect(),
            });
        }
        for &index in &pending {
            let recipient = &request.recipients[index];
            let key = &keys[index];
            let Some(Verified { effective }) = verified.get(&index) else {
                continue;
            };
            let message = SendAgentMessageRequest {
                session_id: recipient.session_id.clone(),
                message_idempotency_key: key.clone(),
                text: request.message.clone(),
                attachments: vec![],
                mentions: vec![],
                reasoning_effort: effective.reasoning_effort.clone(),
                desired_runtime: effective.clone(),
                correlation_id: None,
                delivery: UserMessageDelivery::Prompt,
                prompt_context: None,
                provenance: vibex_core::MessageProvenance::HumanInput,
            };
            match coordinator.submit_in_background_with_mentions(message, vec![], "human:local") {
                Ok(_) => {
                    outcomes[index] = Some(
                        MessageSubmissionRepository::get_by_key(&conn, &recipient.session_id, key)?
                            .map(|record| outcome_from_record(&record))
                            .unwrap_or_else(|| {
                                missing_outcome(
                                    &recipient.session_id,
                                    key,
                                    GroupOutcomeStatus::Queued,
                                    "Queued for this chat.",
                                )
                            }),
                    );
                }
                Err(error) => {
                    let (code, message) = safe_error(&error);
                    outcomes[index] = Some(match MessageSubmissionRepository::get_by_key(
                        &conn,
                        &recipient.session_id,
                        key,
                    )? {
                        Some(record) => outcome_from_record(&record),
                        None => {
                            let mut outcome = missing_outcome(
                                &recipient.session_id,
                                key,
                                GroupOutcomeStatus::Failed,
                                &message,
                            );
                            outcome.error_code = Some(code);
                            outcome
                        }
                    });
                }
            }
        }
        Ok(GroupSendResult {
            dispatch_key: request.dispatch_key.clone(),
            outcomes: outcomes.into_iter().flatten().collect(),
        })
    }

    /// Reconciles the durable per-recipient submission status for a group
    /// dispatch. Recipients without a submission for this key were not sent.
    pub fn group_status(
        &self,
        dispatch_key: &str,
        recipients: &[VibexSessionId],
    ) -> VibexResult<Vec<GroupRecipientOutcome>> {
        let conn = self.open()?;
        let mut outcomes = Vec::with_capacity(recipients.len());
        for session in recipients {
            let key = key_for(dispatch_key, session);
            let outcome = match MessageSubmissionRepository::get_by_key(&conn, session, &key)? {
                Some(record) => outcome_from_record(&record),
                None => missing_outcome(
                    session,
                    &key,
                    GroupOutcomeStatus::Skipped,
                    "Not sent yet.",
                ),
            };
            outcomes.push(outcome);
        }
        Ok(outcomes)
    }
}
