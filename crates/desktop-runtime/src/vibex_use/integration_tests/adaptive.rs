use super::*;
use crate::adaptive::{Action, Mode, Policy, Scope};

#[test]
fn adaptive_long_history_keeps_assignment_and_ignores_plain_commands() {
    use vibex_core::{
        AgentMessagePayload, CommandPayload, CommandStatus, MessageProvenance, TimelinePayload,
        TimelineSource, UserMessagePayload,
    };
    let f = Fixture::new();
    let s = f.session("Long task");
    ready_binding(&f, &s);
    let mut db = f.service.open().unwrap();
    TimelineRepository::append(
        &mut db,
        &s.id,
        TimelineSource::User,
        TimelinePayload::UserMessage(UserMessagePayload {
            text: "Implement the feature and verify the tests".into(),
            provenance: MessageProvenance::HumanInput,
            ..Default::default()
        }),
        None,
        None,
        TimelineRedactionState::None,
    )
    .unwrap();
    for index in 0..120 {
        TimelineRepository::append(
            &mut db,
            &s.id,
            TimelineSource::Agent,
            TimelinePayload::AgentMessage(AgentMessagePayload {
                text: format!("progress {index}"),
                is_final: false,
            }),
            None,
            None,
            TimelineRedactionState::None,
        )
        .unwrap();
    }
    for (command, exit_code) in [("ls -la", 0), ("cargo test -p vibex", 0)] {
        TimelineRepository::append(
            &mut db,
            &s.id,
            TimelineSource::Agent,
            TimelinePayload::Command(CommandPayload {
                command: command.into(),
                cwd: None,
                status: CommandStatus::Completed,
                exit_code: Some(exit_code),
                output_summary: None,
                raw_extension: None,
            }),
            None,
            None,
            TimelineRedactionState::None,
        )
        .unwrap();
    }
    let (assignment, progress, failures, evidence) =
        crate::adaptive::facts_for_test(&db, &s, unix_timestamp_ms()).unwrap();
    assert_eq!(assignment, 1, "the original task is older than the 96-item tail");
    assert_eq!(progress, 1, "only the verification command is progress");
    assert_eq!(failures, 0);
    assert!(evidence.contains("User task #1"));
    assert!(evidence.contains("Check #"));
}

#[tokio::test]
async fn adaptive_restart_recovery_returns_interrupted_changes_to_review() {
    let f = Fixture::new();
    let s = f.session("Recovered");
    ready_binding(&f, &s);
    let now = unix_timestamp_ms();
    let entry = serde_json::json!({
        "id": "adaptive-recovered",
        "session": s.id,
        "at": now,
        "direction": "lighter",
        "reason": "Completed work supports a lower effort level.",
        "before": "fixture-model · high (high)",
        "after": "fixture-model · balanced (medium)",
        "status": "Applying",
        "warning": "",
        "evidence": "",
        "changes_model": false,
        "changes_effort": true,
        "assignment": 1,
        "sequence": 2,
        "progress": 0,
        "revision": 0,
        "catalog": 0,
        "target_model": "fixture-model",
        "effort": "medium",
        "fingerprint": "fingerprint",
        "automatic": true
    });
    let book = serde_json::json!({"rules": {}, "events": [entry], "revision": 3});
    let db = f.service.open().unwrap();
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS cryosphere_adaptive_v1(id INTEGER PRIMARY KEY CHECK(id=1),data TEXT NOT NULL)",
    )
    .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO cryosphere_adaptive_v1 VALUES(1,?1)",
        [book.to_string()],
    )
    .unwrap();
    drop(db);
    f.service.recover_adaptive().unwrap();
    let snapshot = f.service.adaptive_snapshot().unwrap();
    assert_eq!(snapshot.events[0].status, "Check configuration");
    assert!(snapshot.events[0].pending());
    assert!(!snapshot.events[0].needs_guidance());
    let encoded = serde_json::to_value(&snapshot.events[0]).unwrap();
    assert_eq!(encoded["automatic"], false);
    assert!(snapshot.events[0].warning.contains("Restarted"));
    // The owner can now explicitly dismiss or re-apply the uncertain change.
    f.service
        .adaptive_action(
            s.id.clone(),
            Action::Dismiss("adaptive-recovered".into()),
        )
        .await
        .unwrap();
    let snapshot = f.service.adaptive_snapshot().unwrap();
    assert_eq!(snapshot.events[0].status, "Dismissed");
}

#[tokio::test]
async fn adaptive_scope_precedence_and_lock_survive_restart() {
    let f = Fixture::new();
    let a = f.session("Lead");
    let b = f.session_in("Other", "separate");
    ready_binding(&f, &a);
    ready_binding(&f, &b);
    let service = &f.service;
    let book = service.adaptive_snapshot().unwrap();
    assert_eq!(book.policy(&a, Scope::Chat).mode, Mode::Recommendation);
    let p = Policy {
        mode: Mode::Economy,
        decrease: false,
        ..Default::default()
    };
    service
        .adaptive_action(
            a.id.clone(),
            Action::Configure(Scope::Project, Some(p), book.revision),
        )
        .await
        .unwrap();
    let book = service.adaptive_snapshot().unwrap();
    assert_eq!(book.policy(&a, Scope::Chat).mode, Mode::Economy);
    assert_eq!(book.policy(&b, Scope::Chat).mode, Mode::Recommendation);
    let lock = Policy {
        locked: true,
        ..Default::default()
    };
    service
        .adaptive_action(
            a.id.clone(),
            Action::Configure(Scope::Global, Some(lock), book.revision),
        )
        .await
        .unwrap();
    assert!(
        service
            .adaptive_action(
                a.id.clone(),
                Action::Configure(Scope::Chat, None, book.revision)
            )
            .await
            .is_err()
    );
    let restored = Fixture::service_at(&f.directory.path().join("runtime.db"));
    assert!(
        restored
            .adaptive_snapshot()
            .unwrap()
            .policy(&a, Scope::Chat)
            .locked
    );
    assert!(!restored.adaptive_enabled(&f.actor(&a)));
}
#[tokio::test]
async fn adaptive_agent_cannot_inject_a_target_or_override_policy() {
    let f = Fixture::new();
    let session = f.session("Work");
    ready_binding(&f, &session);
    let actor = f.actor(&session);
    let tool = "cryosphere_request_adjustment";
    let request = json!({"direction":"deeper","reason":"A failing regression needs investigation.","model":"other"});
    assert!(
        f.service
            .call_dynamic_tool(actor.clone(), tool, request)
            .await
            .is_err()
    );
    assert!(
        f.service
            .call_dynamic_tool(
                actor.clone(),
                tool,
                json!({"direction":"deeper","reason":"too short"})
            )
            .await
            .is_err()
    );
    assert!(
        f.service
            .call_dynamic_tool(
                actor,
                tool,
                json!({"direction":"lighter","reason":"Several checks have finished successfully."})
            )
            .await
            .is_err()
    );
    assert!(f.service.adaptive_snapshot().unwrap().events.is_empty());
}

#[test]
fn adaptive_simulated_catalog_rejects_another_account_and_removed_models() {
    use vibex_core::{
        AgentAuthModelCatalogStatus, RuntimeAuthSourceAvailability as Availability,
        RuntimeAuthSourceSummary, SessionRuntimeOption, SessionRuntimeOptionCatalog,
    };
    let f = Fixture::new();
    let chat = f.session("Design");
    let (base, _) = ready_binding(&f, &chat);
    let mut option = SessionRuntimeOption {
        selection: base.clone(),
        ..Default::default()
    };
    let mut alternative = option.clone();
    alternative.selection.model = vibex_core::RuntimeModelSelection::explicit("alternate");
    option.reasoning_efforts = vec![vibex_core::SessionConfigValue {
        value: "high".into(),
        label: None,
    }];
    let mut registry = SessionRuntimeOptionCatalog {
        revision: 1,
        agents: vec![],
        auth_sources: vec![RuntimeAuthSourceSummary {
            agent_id: base.agent_id.clone(),
            source: base.auth_source.clone(),
            auth_source_revision: 1,
            label: "Synthetic provider".into(),
            kind: base.auth_source.kind(),
            availability: Availability::Available,
            account_hint: None,
            model_catalog_status: AgentAuthModelCatalogStatus::Available,
            supported_actions: vec![],
        }],
        options: vec![option, alternative],
    };
    assert_eq!(crate::adaptive::choices(&registry, &base).count(), 2);
    registry.options[1].selection.auth_source = vibex_core::RuntimeAuthSource::provider_profile(
        vibex_core::ProviderProfileId::parse("provider_other").unwrap(),
    );
    assert_eq!(crate::adaptive::choices(&registry, &base).count(), 1);
    registry.auth_sources[0].availability = Availability::RequiresAuthentication;
    assert_eq!(crate::adaptive::choices(&registry, &base).count(), 0);
    registry.auth_sources[0].availability = Availability::Available;
    registry.options.clear();
    assert_eq!(crate::adaptive::choices(&registry, &base).count(), 0);
}
#[tokio::test]
async fn adaptive_disabled_agent_and_cross_workspace_requests_are_rejected() {
    let f = Fixture::new();
    let lead = f.session("Lead");
    let other = f.session_in("Separate", "different");
    ready_binding(&f, &lead);
    ready_binding(&f, &other);
    let service = &f.service;
    let disabled = Policy {
        mode: Mode::Disabled,
        ..Default::default()
    };
    service
        .adaptive_action(
            lead.id.clone(),
            Action::Configure(Scope::Project, Some(disabled), 0),
        )
        .await
        .unwrap();
    assert!(!service.adaptive_enabled(&f.actor(&lead)));
    assert!(service.adaptive_enabled(&f.actor(&other)));
    let tool = "cryosphere_request_adjustment";
    let request = json!({"direction":"deeper","reason":"Investigate the most recent failed check.","target":other.id});
    assert!(
        service
            .call_dynamic_tool(f.actor(&lead), tool, request)
            .await
            .is_err()
    );
    assert!(service.adaptive_snapshot().unwrap().events.is_empty());
}
