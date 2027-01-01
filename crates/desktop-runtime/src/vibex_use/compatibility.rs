//! Provider-neutral projection of the current runtime catalog. Capability
//! declarations, observed execution and simulated checks have distinct origins.
use super::*;
use vibex_core::{
    AgentUsageExecutionStatus, RuntimeAuthSource, RuntimeAuthSourceAvailability,
    RuntimeOptionAvailability, SessionRuntimeOption, SessionRuntimeOptionCatalog,
};
use vibex_db::{AgentUsageRepository, ProviderProfileRepository};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Verification {
    FullyVerified,
    Partial,
    Unavailable,
    Untested,
    Simulated,
}
impl Verification {
    pub fn label(self) -> &'static str {
        match self {
            Self::FullyVerified => "Fully verified",
            Self::Partial => "Partially supported",
            Self::Unavailable => "Unavailable",
            Self::Untested => "Untested",
            Self::Simulated => "Simulated",
        }
    }
}
#[derive(Clone, Default)]
pub struct Checks {
    pub conversations: bool,
    pub selection: bool,
    pub reasoning: bool,
    pub repository: bool,
    pub file_edit: bool,
    pub tools: bool,
    pub delegation: bool,
    pub context: bool,
    pub continuation: bool,
    pub usage: bool,
    pub permissions: bool,
    pub recovery: bool,
    pub plugins: bool,
    pub handoff: bool,
    pub concurrent: bool,
    pub limits: bool,
}
impl Checks {
    pub fn results(&self) -> [(&'static str, bool); 16] {
        [
            ("Chat", self.conversations),
            ("Model selection", self.selection),
            ("Reasoning", self.reasoning),
            ("Repository", self.repository),
            ("Edit files", self.file_edit),
            ("Tools", self.tools),
            ("Delegation", self.delegation),
            ("Context", self.context),
            ("Continue chat", self.continuation),
            ("Usage", self.usage),
            ("Permissions", self.permissions),
            ("Recovery", self.recovery),
            ("Extensions", self.plugins),
            ("Handoff", self.handoff),
            ("Concurrent work", self.concurrent),
            ("Limits", self.limits),
        ]
    }
    fn classify(&self, available: bool, simulated: bool) -> Verification {
        if !available {
            return Verification::Unavailable;
        }
        if simulated {
            return Verification::Simulated;
        }
        if self.results().iter().all(|(_, passed)| *passed) {
            Verification::FullyVerified
        } else if self.results().iter().any(|(_, passed)| *passed) {
            Verification::Partial
        } else {
            Verification::Untested
        }
    }
}
#[derive(Clone)]
pub struct Model {
    pub option: SessionRuntimeOption,
    pub provider: String,
    pub auth: &'static str,
    pub state: Verification,
    pub checks: Checks,
    pub last_seen: Option<i64>,
    pub context: Option<u64>,
    pub vision: Option<bool>,
    pub auth_status: String,
    pub latest: String,
    pub source_revision: Option<i64>,
    pub turns: usize,
    pub last_ms: Option<i64>,
    pub tokens: Option<u64>,
    pub switching: Option<&'static str>,
}
fn project(
    catalog: &SessionRuntimeOptionCatalog,
    option: &SessionRuntimeOption,
    profiles: &[vibex_core::ProviderProfile],
    facts: &[vibex_db::AgentUsageFactProjection],
) -> Model {
    let selection = &option.selection;
    let source = catalog
        .auth_sources
        .iter()
        .find(|a| a.source == selection.auth_source);
    let profile = profiles.iter().find(|p| {
        Some(&p.id) == selection.provider_profile_id() && p.agent_id == selection.agent_id
    });
    let declared = profile.and_then(|p| {
        p.configured_models
            .iter()
            .find(|m| Some(m.id.as_str()) == selection.model_id())
    });
    let auth = match &selection.auth_source {
        RuntimeAuthSource::ProviderProfile { .. } => "Provider profile",
        RuntimeAuthSource::AgentAccount { .. } => "Agent account",
        RuntimeAuthSource::ModelRoute { .. } => "Model route",
    };
    let available = option.availability == RuntimeOptionAvailability::Available
        && source.is_some_and(|s| s.availability == RuntimeAuthSourceAvailability::Available);
    let simulated = selection.agent_id.as_str() == "fake-agent";
    let mut checks = Checks::default();
    let mut latest = None;
    let mut turns = 0;
    let mut context = declared
        .and_then(|v| v.capabilities.context_tokens)
        .map(u64::from);
    for row in facts {
        let f = &row.fact;
        if f.agent_id != selection.agent_id
            || f.auth_source != selection.auth_source
            || selection.model_id().is_none()
            || f.model_id.as_deref() != selection.model_id()
            || source.is_none_or(|s| s.auth_source_revision != f.auth_source_revision)
        {
            continue;
        }
        if f.execution_status == AgentUsageExecutionStatus::Completed {
            turns += 1;
            checks.conversations = true;
            checks.usage |= f.delta.total_tokens.is_some();
        }
        if latest
            .is_none_or(|old: &vibex_core::AgentTurnUsageFact| old.updated_at_ms < f.updated_at_ms)
        {
            latest = Some(f)
        }
    }
    if let Some(f) = latest {
        context = f.context_window_size_tokens.or(context)
    }
    let auth_status = match source.map(|s| s.availability) {
        Some(RuntimeAuthSourceAvailability::Available) => "Available",
        Some(RuntimeAuthSourceAvailability::RequiresAuthentication) => "Sign-in required",
        Some(RuntimeAuthSourceAvailability::RequiresConfiguration) => "Setup required",
        Some(RuntimeAuthSourceAvailability::DiscoveringModels) => "Checking models",
        Some(RuntimeAuthSourceAvailability::Verifying) => "Checking connection",
        Some(RuntimeAuthSourceAvailability::Unsupported) => "Unsupported",
        Some(RuntimeAuthSourceAvailability::TemporarilyUnavailable) => "Temporarily unavailable",
        None => "Unknown",
    };
    let result = match latest.map(|f| f.execution_status) {
        Some(AgentUsageExecutionStatus::Completed) => "Turn completed",
        Some(AgentUsageExecutionStatus::Failed) => "Turn failed",
        Some(AgentUsageExecutionStatus::Interrupted) => "Turn interrupted",
        Some(AgentUsageExecutionStatus::Dispatched) => "Turn started",
        None => "No recent execution",
    };
    Model {
        option: option.clone(),
        provider: profile
            .map(|p| format!("{:?}", p.kind))
            .unwrap_or_else(|| option.agent_label.clone()),
        auth,
        auth_status: auth_status.into(),
        state: checks.classify(available, simulated),
        checks,
        latest: result.into(),
        last_seen: latest.map(|f| f.updated_at_ms),
        context,
        vision: declared.and_then(|m| m.capabilities.image_input),
        source_revision: source.map(|s| s.auth_source_revision),
        turns,
        last_ms: latest.and_then(|f| {
            f.completed_at_ms
                .map(|end| end.saturating_sub(f.dispatched_at_ms))
        }),
        tokens: latest.and_then(|f| f.delta.total_tokens),
        switching: None,
    }
}
pub struct Registry {
    pub revision: i64,
    pub models: Vec<Model>,
}
impl VibexUseService {
    pub async fn compatibility(&self) -> VibexResult<Registry> {
        let catalog = self.runtime_catalog.list_cached().await?;
        let db = self.open()?;
        let profiles = ProviderProfileRepository::list_all(&db)?;
        let now = unix_timestamp_ms();
        let rows = AgentUsageRepository::list_facts_in_range(
            &db,
            now.saturating_sub(30 * 86_400_000),
            now + 1,
            4096,
        )?;
        let mut models: Vec<_> = catalog
            .options
            .iter()
            .map(|o| project(&catalog, o, &profiles, &rows))
            .collect();
        observe(&db, &mut models)?;
        models.sort_by_key(|m| {
            (
                !matches!(m.option.selection.agent_id.as_str(), "codex" | "deepseek"),
                m.option.agent_label.clone(),
                m.option.model_label.clone(),
            )
        });
        Ok(Registry {
            revision: catalog.revision,
            models,
        })
    }
}

/// Read public, model-attributed activity only. Tool output, account secrets,
/// private reasoning and file contents never enter the compatibility projection.
fn observe(db: &DbConnection, models: &mut [Model]) -> VibexResult<()> {
    let book = super::adaptive::Book::load(db)?;
    for change in book
        .events
        .iter()
        .rev()
        .take(64)
        .filter(|e| e.status == "Applied")
    {
        let Some(switch) = vibex_db::RuntimeSwitchRepository::get_by_idempotency_key(
            db,
            &change.session,
            &change.id,
        )?
        else {
            continue;
        };
        if switch.status != vibex_core::RuntimeSwitchStatus::Committed {
            continue;
        }
        let Some(binding) = switch.target_binding_id else {
            continue;
        };
        let Some(binding) = vibex_db::RuntimeBindingRepository::get(db, &binding)? else {
            continue;
        };
        if binding.binding_state != vibex_core::BindingState::Current {
            continue;
        }
        let Some(model) = models.iter_mut().find(|m| {
            m.option.selection.agent_id == binding.agent_id
                && m.option.selection.auth_source == binding.auth_source
                && m.source_revision == Some(binding.auth_source_revision)
                && m.option.selection.model_id().is_some()
                && m.option.selection.model_id()
                    == binding
                        .session_runtime_config_state
                        .effective_model
                        .as_deref()
        }) else {
            continue;
        };
        model.checks.selection |= change.changes_model;
        model.checks.reasoning |= change.changes_effort
            && binding
                .session_runtime_config_state
                .effective_reasoning_effort
                .as_deref()
                == change.effort.as_deref();
        let strategy = if switch.source_binding_id.as_ref() == Some(&binding.binding_id) {
            "Live setting change"
        } else if switch.restore_compatibility_result.is_some() {
            "Restart with restore attempt"
        } else {
            "New runtime binding"
        };
        if model.switching.is_none() {
            model.switching = Some(strategy)
        }
    }
    let mut sessions = SessionRepository::list(db, false)?;
    sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at_ms));
    for session in sessions.iter().take(16) {
        let Some(state) = AgentSessionRuntimeRepository::get_runtime_state(db, &session.id)? else {
            continue;
        };
        let Some(binding) = state.current_binding_id else {
            continue;
        };
        let Some(binding) = vibex_db::RuntimeBindingRepository::get(db, &binding)? else {
            continue;
        };
        let Some(model) = models.iter_mut().find(|m| {
            m.option.selection.agent_id == session.agent_id
                && m.option.selection.auth_source == binding.auth_source
                && m.source_revision == Some(binding.auth_source_revision)
                && m.option.selection.model_id().is_some()
                && m.option.selection.model_id()
                    == binding
                        .session_runtime_config_state
                        .effective_model
                        .as_deref()
        }) else {
            continue;
        };
        let page = TimelineRepository::fetch_window(
            db,
            &session.id,
            None,
            None,
            32,
            None,
            Some(128 * 1024),
            vibex_core::TimelinePayloadDepth::Summary,
        )?;
        for item in page.items {
            // Only activity produced under this exact binding counts. Timeline
            // rows from an earlier binding (possibly another account or model
            // with the same display labels) cannot lend capability evidence to
            // the current binding.
            if item.timestamp_ms < binding.created_at_ms {
                continue;
            }
            if !item.execution_attribution.as_ref().is_some_and(|a| {
                a.auth_source.as_ref() == Some(&binding.auth_source)
                    && a.model_label == model.option.model_label
                    && a.agent_label == model.option.agent_label
            }) {
                continue;
            }
            match item.payload {
                vibex_core::TimelinePayload::AgentMessage(m) if m.is_final => {
                    model.checks.conversations = true
                }
                vibex_core::TimelinePayload::ToolCall(t)
                    if t.status == vibex_core::ToolCallStatus::Completed =>
                {
                    model.checks.tools = true
                }
                vibex_core::TimelinePayload::FileOperation(op) => match op.operation {
                    vibex_core::FileOperationKind::Read => model.checks.repository = true,
                    vibex_core::FileOperationKind::Write | vibex_core::FileOperationKind::Edit => {
                        model.checks.file_edit = true
                    }
                    _ => {}
                },
                vibex_core::TimelinePayload::PermissionResolution(_) => {
                    model.checks.permissions = true
                }
                _ => {}
            }
        }
    }
    for m in models {
        m.state = m.checks.classify(
            m.state != Verification::Unavailable,
            m.state == Verification::Simulated,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adaptive_compatibility_requires_every_check() {
        let mut checks = Checks::default();
        assert!(checks.classify(true, false) == Verification::Untested);
        checks.conversations = true;
        assert!(checks.classify(true, false) == Verification::Partial);
        assert!(checks.classify(false, false) == Verification::Unavailable);
        assert!(checks.classify(true, true) == Verification::Simulated);
    }
    #[test]
    fn adaptive_discovery_uses_only_the_current_model_vocabulary() {
        let mut option = SessionRuntimeOption::default();
        option.selection.agent_id = AgentId::parse("claude-code").unwrap();
        option
            .reasoning_efforts
            .push(vibex_core::SessionConfigValue {
                value: "provider-only".into(),
                label: None,
            });
        let mut catalog = SessionRuntimeOptionCatalog {
            revision: 1,
            agents: vec![],
            auth_sources: vec![],
            options: vec![option.clone()],
        };
        let m = project(&catalog, &option, &[], &[]);
        assert!(m.state == Verification::Unavailable);
        assert_eq!(m.option.reasoning_efforts[0].value, "provider-only");
        assert!(m.context.is_none());
        catalog
            .auth_sources
            .push(vibex_core::RuntimeAuthSourceSummary {
                source: option.selection.auth_source.clone(),
                auth_source_revision: 1,
                agent_id: option.selection.agent_id.clone(),
                label: "Simulated".into(),
                kind: vibex_core::RuntimeAuthSourceKind::ProviderProfile,
                availability: RuntimeAuthSourceAvailability::Available,
                account_hint: None,
                model_catalog_status: vibex_core::AgentAuthModelCatalogStatus::Available,
                supported_actions: vec![],
            });
        assert_eq!(
            super::super::adaptive::choices(&catalog, &option.selection).count(),
            1
        );
        catalog.auth_sources[0].availability =
            RuntimeAuthSourceAvailability::RequiresAuthentication;
        assert_eq!(
            super::super::adaptive::choices(&catalog, &option.selection).count(),
            0
        );
        catalog.auth_sources[0].availability = RuntimeAuthSourceAvailability::Available;
        catalog.options.clear();
        assert_eq!(
            super::super::adaptive::choices(&catalog, &option.selection).count(),
            0
        );
    }
}
