use super::*;
use crate::{GroupOutcomeStatus, GroupRecipient, GroupSendRequest};
use vibex_core::MessageProvenance;

struct Target {
    session: AgentSession,
    selection: SessionRuntimeSelection,
    binding: RuntimeBinding,
}
impl Target {
    fn new(f: &Fixture, title: &str) -> Self {
        Self::in_workspace(f, title, "workspace")
    }
    fn in_workspace(f: &Fixture, title: &str, workspace: &str) -> Self {
        let session = f.session_in(title, workspace);
        let (selection, binding) = ready_binding(f, &session);
        Self {
            session,
            selection,
            binding,
        }
    }
    fn recipient(&self) -> GroupRecipient {
        GroupRecipient {
            session_id: self.session.id.clone(),
            binding_id: Some(self.binding.binding_id.clone()),
            selection: crate::selection_fingerprint(&self.selection),
        }
    }
    fn id(&self) -> VibexSessionId {
        self.session.id.clone()
    }
}

fn request(key: &str, text: &str, targets: &[&Target]) -> GroupSendRequest {
    GroupSendRequest {
        dispatch_key: key.into(),
        message: text.into(),
        recipients: targets.iter().map(|t| t.recipient()).collect(),
    }
}

fn group_key(dispatch_key: &str, session: &VibexSessionId) -> String {
    format!("group-{dispatch_key}-{}", session.as_str())
}

struct Harness {
    coordinator: Arc<vibex_agent::MessageSubmissionCoordinator>,
    _dispatcher: Arc<dyn vibex_agent::MessageDispatchExecutor>,
}
fn install_coordinator(f: &Fixture) -> Harness {
    let db_path = f.directory.path().join("runtime.db");
    let dispatched = Arc::new(Mutex::new(Vec::new()));
    let dispatcher: Arc<dyn vibex_agent::MessageDispatchExecutor> = Arc::new(CapturingDispatcher {
        db_path: db_path.clone(),
        dispatched,
        notify: Arc::new(tokio::sync::Notify::new()),
    });
    let coordinator = Arc::new(
        vibex_agent::MessageSubmissionCoordinator::new(
            &db_path,
            Arc::new(StaticSelection { db_path: db_path.clone() }),
            Arc::downgrade(&dispatcher),
            vibex_agent::MessageSubmissionCoordinatorConfig {
                poll_interval: Duration::from_millis(5),
                fallback_poll_interval: Duration::from_millis(5),
            },
        )
        .unwrap(),
    );
    f.service
        .manager
        .install_message_submission_coordinator(&coordinator)
        .unwrap();
    Harness {
        coordinator,
        _dispatcher: dispatcher,
    }
}

async fn wait_for(
    service: &VibexUseService,
    key: &str,
    ids: &[VibexSessionId],
    want: GroupOutcomeStatus,
) -> Vec<crate::GroupRecipientOutcome> {
    let mut last = Vec::new();
    let result = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let outcomes = service.group_status(key, ids).unwrap();
            last = outcomes.clone();
            if outcomes.iter().all(|outcome| outcome.status == want) {
                break outcomes;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    match result {
        Ok(outcomes) => outcomes,
        Err(_) => panic!("timed out waiting for {want:?}; last outcomes: {last:?}"),
    }
}

#[tokio::test]
async fn group_dispatch_is_idempotent_rechecks_scope_and_exposes_no_tool() {
    let f = Fixture::new();
    let _harness = install_coordinator(&f);
    let a = Target::new(&f, "Implementation");
    let b = Target::new(&f, "Review");
    let text = "Please review the same patch independently and report concrete findings.";
    let send = request("scope-check-1", text, &[&a, &b]);
    let first = f.service.group_send(send.clone()).unwrap();
    assert!(
        first
            .outcomes
            .iter()
            .all(|o| matches!(o.status, GroupOutcomeStatus::Queued | GroupOutcomeStatus::Delivered))
    );
    let delivered =
        wait_for(&f.service, "scope-check-1", &[a.id(), b.id()], GroupOutcomeStatus::Delivered).await;
    assert_eq!(delivered.len(), 2);
    assert_eq!(delivered[0].session_id, a.id());
    assert_eq!(delivered[1].session_id, b.id());
    // Replaying the same dispatch key reports the existing submissions and
    // never starts a second message for either chat.
    let again = f.service.group_send(send).unwrap();
    assert!(
        again
            .outcomes
            .iter()
            .all(|o| o.status == GroupOutcomeStatus::Delivered)
    );
    let db = f.service.open().unwrap();
    for target in [&a, &b] {
        let key = group_key("scope-check-1", &target.id());
        let record = MessageSubmissionRepository::get_by_key(&db, &target.id(), &key)
            .unwrap()
            .unwrap();
        assert_eq!(record.status, vibex_core::MessageSubmissionStatus::Completed);
        assert_eq!(record.message_idempotency_key, key);
    }
    let counts = db
        .query_row(
            "SELECT COUNT(*) FROM agent_message_submissions WHERE session_id IN (?1, ?2)",
            [a.id().as_str(), b.id().as_str()],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(counts, 2);
    drop(db);
    // Recipients in two workspaces are rejected before any submission.
    let c = Target::in_workspace(&f, "Elsewhere", "separate");
    let error = f
        .service
        .group_send(request("scope-check-2", text, &[&a, &c]))
        .unwrap_err();
    assert_eq!(error.code, "group_scope");
    let db = f.service.open().unwrap();
    assert!(
        MessageSubmissionRepository::get_by_key(
            &db,
            &c.id(),
            &group_key("scope-check-2", &c.id())
        )
        .unwrap()
        .is_none()
    );
    drop(db);
    // No agent-facing tool exposes a group broadcast.
    for definition in f.service.dynamic_tool_definitions(&f.actor(&a.session)) {
        assert!(!definition.name.contains("group"));
    }
}

#[tokio::test]
async fn group_dispatch_rejects_stale_bindings_busy_chats_and_pending_approvals() {
    // A binding that changed after review fails that recipient and the whole
    // reviewed set is held back; nothing is submitted.
    let f = Fixture::new();
    let _harness = install_coordinator(&f);
    let a = Target::new(&f, "A");
    let b = Target::new(&f, "B");
    let mut send = request("binding-check", "Check the reviewed change.", &[&a, &b]);
    send.recipients[0].binding_id = Some(RuntimeBindingId::new());
    let result = f.service.group_send(send).unwrap();
    assert_eq!(result.outcomes[0].status, GroupOutcomeStatus::Failed);
    assert_eq!(
        result.outcomes[0].error_code.as_deref(),
        Some("group_changed")
    );
    assert_eq!(result.outcomes[1].status, GroupOutcomeStatus::Skipped);
    let db = f.service.open().unwrap();
    assert!(
        MessageSubmissionRepository::get_by_key(&db, &a.id(), &group_key("binding-check", &a.id()))
            .unwrap()
            .is_none()
    );
    drop(db);

    // A changed selection fingerprint is equally stale.
    let mut send = request("selection-check", "Check the reviewed change.", &[&a, &b]);
    send.recipients[0].selection = "stale-selection".into();
    let result = f.service.group_send(send).unwrap();
    assert_eq!(result.outcomes[0].status, GroupOutcomeStatus::Failed);
    assert_eq!(
        result.outcomes[0].error_code.as_deref(),
        Some("group_changed")
    );

    // A busy chat (either state or an in-flight turn) blocks the reviewed set.
    let db = f.service.open().unwrap();
    SessionRepository::update_state(&db, &b.id(), AgentSessionState::Running).unwrap();
    drop(db);
    let result = f
        .service
        .group_send(request("busy-check", "Check the reviewed change.", &[&a, &b]))
        .unwrap();
    assert_eq!(result.outcomes[0].status, GroupOutcomeStatus::Skipped);
    assert_eq!(result.outcomes[1].status, GroupOutcomeStatus::Failed);
    assert_eq!(result.outcomes[1].error_code.as_deref(), Some("group_busy"));
    let db = f.service.open().unwrap();
    SessionRepository::update_state(&db, &b.id(), AgentSessionState::Idle).unwrap();

    // A pending permission request is an unresolved decision and blocks send.
    let card = PermissionRequest {
        id: RequestId::new(),
        session_id: b.id(),
        project_id: None,
        workspace_id: None,
        provider_request_id: None,
        risk_category: PermissionRiskCategory::FileWrite,
        title: "Review write".into(),
        details: Vec::new(),
        allowed_responses: vec![PermissionResponseKind::Approve],
        response_options: Vec::new(),
        status: PermissionRequestStatus::Pending,
        requested_at_ms: unix_timestamp_ms(),
        expires_at_ms: None,
    };
    PermissionRepository::insert_request(&db, &card).unwrap();
    drop(db);
    let result = f
        .service
        .group_send(request("approval-check", "Check the reviewed change.", &[&a, &b]))
        .unwrap();
    assert_eq!(result.outcomes[0].status, GroupOutcomeStatus::Skipped);
    assert_eq!(result.outcomes[1].status, GroupOutcomeStatus::Failed);
    assert_eq!(
        result.outcomes[1].error_code.as_deref(),
        Some("group_approval")
    );

    // A deleted chat cannot receive a message even while the UI cache still
    // shows it. Use a fresh pair because the pending permission stays attached.
    let f = Fixture::new();
    let _harness = install_coordinator(&f);
    let a = Target::new(&f, "A");
    let b = Target::new(&f, "B");
    let db = f.service.open().unwrap();
    db.execute(
        "UPDATE agent_sessions SET deleted_at_ms = ?2 WHERE session_id = ?1",
        rusqlite::params![b.id().as_str(), unix_timestamp_ms()],
    )
    .unwrap();
    drop(db);
    let result = f
        .service
        .group_send(request("deleted-check", "Check the reviewed change.", &[&a, &b]))
        .unwrap();
    assert_eq!(result.outcomes[0].status, GroupOutcomeStatus::Skipped);
    assert_eq!(result.outcomes[1].status, GroupOutcomeStatus::Failed);
    assert_eq!(
        result.outcomes[1].error_code.as_deref(),
        Some("group_session_missing")
    );

    // Two busy agents: both fail and nothing is dispatched.
    let f = Fixture::new();
    let _harness = install_coordinator(&f);
    let a = Target::new(&f, "A");
    let b = Target::new(&f, "B");
    let db = f.service.open().unwrap();
    SessionRepository::update_state(&db, &a.id(), AgentSessionState::Running).unwrap();
    SessionRepository::update_state(&db, &b.id(), AgentSessionState::NeedsInput).unwrap();
    drop(db);
    let result = f
        .service
        .group_send(request("both-busy", "Check the reviewed change.", &[&a, &b]))
        .unwrap();
    assert!(
        result
            .outcomes
            .iter()
            .all(|o| o.status == GroupOutcomeStatus::Failed
                && o.error_code.as_deref() == Some("group_busy"))
    );
}

#[tokio::test]
async fn group_retry_after_partial_progress_does_not_duplicate_existing_recipient() {
    let f = Fixture::new();
    let harness = install_coordinator(&f);
    let a = Target::new(&f, "Already queued");
    let b = Target::new(&f, "Not yet sent");
    let text = "Independent review of the same patch.";
    let key = "partial-retry";
    // Seed the first recipient exactly as an interrupted earlier dispatch
    // would have: its durable submission exists under the group key.
    harness
        .coordinator
        .submit_in_background_with_mentions(
            SendAgentMessageRequest {
                session_id: a.id(),
                message_idempotency_key: group_key(key, &a.id()),
                text: text.into(),
                attachments: vec![],
                mentions: vec![],
                reasoning_effort: a.selection.reasoning_effort.clone(),
                desired_runtime: a.selection.clone(),
                correlation_id: None,
                delivery: UserMessageDelivery::Prompt,
                prompt_context: None,
                provenance: MessageProvenance::HumanInput,
            },
            vec![],
            "human:local",
        )
        .unwrap();
    wait_for(&f.service, key, std::slice::from_ref(&a.id()), GroupOutcomeStatus::Delivered).await;
    // Retrying the dispatch key reports the first recipient and queues the
    // second, without submitting to the first one again.
    let result = f
        .service
        .group_send(request(key, text, &[&a, &b]))
        .unwrap();
    assert_eq!(result.outcomes[0].status, GroupOutcomeStatus::Delivered);
    assert!(matches!(
        result.outcomes[1].status,
        GroupOutcomeStatus::Queued | GroupOutcomeStatus::Delivered
    ));
    wait_for(&f.service, key, &[a.id(), b.id()], GroupOutcomeStatus::Delivered).await;
    let db = f.service.open().unwrap();
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM agent_message_submissions WHERE session_id = ?1",
            [a.id().as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1, "the already-delivered recipient was not sent twice");
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM agent_message_submissions WHERE session_id = ?1",
            [b.id().as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1, "the retried recipient received exactly one message");
}
