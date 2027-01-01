//! Owner-controlled Full access for hub agents.
//!
//! This never grants permissions itself. It asks the existing runtime
//! selection service to switch the linked chat to the mode its Agent runtime
//! advertises as unrestricted, and restores the previous mode when disabled.

use super::*;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use vibex_core::{
    AgentSessionState, RuntimeSelectionInteraction, SetDesiredAgentSessionRuntimeRequest,
    VibexError, VibexResult, is_full_access_mode, unix_timestamp_ms,
};
use vibex_db::SessionRepository;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubFullAccessRequest {
    pub project_id: String,
    pub workspace_id: String,
    pub role_id: String,
    pub enabled: bool,
    /// Must be true when enabling. The desktop shows a high-risk confirmation
    /// before setting it; a missing confirmation is rejected.
    #[serde(default)]
    pub confirm_high_risk: bool,
}

fn access_error(code: &str, message: &str) -> VibexError {
    VibexError::conflict(code, message)
}

fn stored_previous_mode(
    conn: &DbConnection,
    project_id: &str,
    workspace_id: &str,
    role_id: &str,
) -> VibexResult<Option<String>> {
    conn.query_row(
        "SELECT previous_mode FROM cryosphere_comm_access_v1
         WHERE project_id = ?1 AND workspace_id = ?2 AND role_id = ?3",
        params![project_id, workspace_id, role_id],
        |row| row.get::<_, Option<String>>(0),
    )
    .optional()
    .map_err(|_| hub_storage())?
    .flatten()
    .map_or(Ok(None), |value| Ok(Some(value)))
}

fn remember_access(
    conn: &DbConnection,
    project_id: &str,
    workspace_id: &str,
    role_id: &str,
    previous_mode: Option<&str>,
    requested: bool,
) -> VibexResult<()> {
    conn.execute(
        "INSERT INTO cryosphere_comm_access_v1
         (project_id, workspace_id, role_id, previous_mode, full_access_requested, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(project_id, workspace_id, role_id) DO UPDATE SET
           previous_mode = CASE
             WHEN ?5 = 1 THEN COALESCE(cryosphere_comm_access_v1.previous_mode, excluded.previous_mode)
             ELSE NULL
           END,
           full_access_requested = ?5,
           updated_at_ms = ?6",
        params![
            project_id,
            workspace_id,
            role_id,
            previous_mode,
            if requested { 1i64 } else { 0i64 },
            unix_timestamp_ms()
        ],
    )
    .map_err(|_| hub_storage())?;
    Ok(())
}

impl VibexUseService {
    /// Explicitly turn an agent chat's native Full access mode on or off.
    ///
    /// Enabling requires `confirmHighRisk = true` from the owner's desktop
    /// confirmation. The operation fails closed when the chat is busy, has
    /// pending owner input or queued work, is switching runtimes, or its
    /// runtime does not advertise a full-access mode. The resulting mode is
    /// applied through the ordinary revision-checked runtime selection service.
    pub async fn hub_set_full_access(
        &self,
        request: HubFullAccessRequest,
    ) -> VibexResult<HubSnapshot> {
        validate_scope_id(&request.project_id, "project")?;
        validate_scope_id(&request.workspace_id, "workspace")?;
        if request.enabled && !request.confirm_high_risk {
            return Err(VibexError::validation(
                "comm_hub_full_access_confirmation",
                "Full access requires an explicit owner confirmation.",
            ));
        }
        let book = self.hierarchy_snapshot()?;
        let agent = book
            .agents
            .iter()
            .find(|agent| agent.id == request.role_id)
            .filter(|agent| agent.enabled)
            .ok_or_else(|| hub_invalid("Choose an enabled agent role."))?;
        let session_id = agent
            .session_id
            .clone()
            .ok_or_else(|| hub_invalid("This agent has no linked working chat."))?;
        let conn = self.open()?;
        require_hub_enabled(&conn, &request.project_id, &request.workspace_id)?;
        ensure_hub_tables(&conn)?;
        let roster = hub_roles(&conn, &request.project_id, &request.workspace_id)?;
        if !roster.contains(&request.role_id) {
            return Err(hub_invalid("That role is not authorized in this hub."));
        }
        let session = SessionRepository::get(&conn, &session_id)
            .map_err(|_| hub_storage())?
            .ok_or_else(|| hub_invalid("This agent's linked chat was not found."))?;
        if session.project_id.as_str() != request.project_id
            || session.workspace_id.as_str() != request.workspace_id
            || session.deleted_at_ms.is_some()
            || session.archived_at_ms.is_some()
            || session.transport != vibex_core::SessionTransport::Acp
        {
            return Err(hub_scope_error(
                "The agent's linked chat is not available in this project and workspace.",
            ));
        }
        if session.state != AgentSessionState::Idle
            || self.manager.session_turn_in_flight(&session_id)
            || vibex_db::MessageSubmissionRepository::has_non_terminal_for_session(
                &conn, &session_id,
            )
            .map_err(|_| hub_storage())?
            || vibex_db::agent_threads::awaiting_owner(&conn, &session_id).map_err(|_| hub_storage())?
        {
            return Err(access_error(
                "comm_hub_full_access_busy",
                "Finish the agent's current turn and pending input before changing Full access.",
            ));
        }
        drop(conn);
        let service = self
            .adaptive_selection
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| {
                VibexError::capability(
                    "comm_hub_runtime_unavailable",
                    "The runtime selection service is unavailable.",
                )
            })?;
        let state = service.get_selection_state(&session_id)?;
        if state.status != vibex_core::SessionRuntimeSelectionStatus::Ready
            || state.pending_switch_id.is_some()
            || state.desired != state.effective
        {
            return Err(access_error(
                "comm_hub_full_access_switching",
                "The agent's runtime has a pending change. Wait for it to finish, then try again.",
            ));
        }
        let current = state.effective.clone();
        let current_is_full = current
            .mode_id
            .as_deref()
            .is_some_and(is_full_access_mode);
        if request.enabled && current_is_full {
            let conn = self.open()?;
            remember_access(
                &conn,
                &request.project_id,
                &request.workspace_id,
                &request.role_id,
                current.mode_id.as_deref(),
                true,
            )?;
            drop(conn);
            self.signal_hub();
            return self.hub_snapshot(&request.project_id, &request.workspace_id);
        }
        if !request.enabled && !current_is_full {
            let conn = self.open()?;
            remember_access(
                &conn,
                &request.project_id,
                &request.workspace_id,
                &request.role_id,
                None,
                false,
            )?;
            log_hub_event(
                &conn,
                &request.project_id,
                &request.workspace_id,
                None,
                "full_access_disabled",
                "owner",
                &format!("Confirmed '{}' is not using Full access.", agent.name),
            );
            drop(conn);
            self.signal_hub();
            return self.hub_snapshot(&request.project_id, &request.workspace_id);
        }
        let catalog = self.runtime_catalog.list_cached().await?;
        let option = catalog.options.iter().find(|option| {
            option.selection.agent_id == current.agent_id
                && option.selection.auth_source == current.auth_source
                && option.selection.model == current.model
        });
        let Some(option) = option else {
            return Err(VibexError::capability(
                "comm_hub_full_access_unsupported",
                "This agent's current runtime option could not be matched to its advertised modes.",
            ));
        };
        let full_mode = option
            .modes
            .iter()
            .find(|mode| is_full_access_mode(&mode.value))
            .map(|mode| mode.value.clone());
        let target_mode = if request.enabled {
            let Some(mode) = full_mode else {
                return Err(VibexError::capability(
                    "comm_hub_full_access_unsupported",
                    "This agent runtime does not advertise a Full access mode.",
                ));
            };
            Some(mode)
        } else {
            let conn = self.open()?;
            let previous = stored_previous_mode(
                &conn,
                &request.project_id,
                &request.workspace_id,
                &request.role_id,
            )?;
            if let Some(previous) = previous
                && option.modes.iter().any(|mode| mode.value == previous)
                && !is_full_access_mode(&previous)
            {
                Some(previous)
            } else if option
                .selection
                .mode_id
                .as_deref()
                .is_some_and(|mode| !is_full_access_mode(mode))
            {
                option.selection.mode_id.clone()
            } else {
                None
            }
        };
        if target_mode == current.mode_id {
            return self.hub_snapshot(&request.project_id, &request.workspace_id);
        }
        let mut desired = current.clone();
        desired.mode_id = target_mode.clone();
        let switch_request = SetDesiredAgentSessionRuntimeRequest {
            session_id: session_id.clone(),
            idempotency_key: format!(
                "comm-hub-full-access-{}-{}",
                session_id.as_str(),
                unix_timestamp_ms()
            ),
            expected_revision: state.session_revision,
            expected_selection_revision: state.selection_revision,
            desired: desired.clone(),
            interaction: RuntimeSelectionInteraction::Seamless,
        };
        let next = service.set_desired_runtime(switch_request).await?;
        if next.desired != desired {
            return Err(access_error(
                "comm_hub_full_access_not_applied",
                "The runtime selection service did not accept the requested mode.",
            ));
        }
        let conn = self.open()?;
        remember_access(
            &conn,
            &request.project_id,
            &request.workspace_id,
            &request.role_id,
            current.mode_id.as_deref(),
            request.enabled,
        )?;
        log_hub_event(
            &conn,
            &request.project_id,
            &request.workspace_id,
            None,
            if request.enabled {
                "full_access_enabled"
            } else {
                "full_access_disabled"
            },
            "owner",
            &format!(
                "{} Full access for '{}' using runtime mode {}.",
                if request.enabled {
                    "Enabled"
                } else {
                    "Disabled"
                },
                agent.name,
                target_mode.as_deref().unwrap_or("agent default")
            ),
        );
        drop(conn);
        self.signal_hub();
        self.hub_snapshot(&request.project_id, &request.workspace_id)
    }
}
