use super::*;
use crate::vibex_use::hierarchy::{
    HierarchyAction, RoleKind, SwitchPolicy, WorkforceDraft, WorkforceSettings,
};
use crate::adaptive::{Mode, Scope};

fn draft_of(book: &crate::WorkforceBook) -> WorkforceDraft {
    WorkforceDraft {
        agents: book.agents.clone(),
        settings: book.settings.clone(),
        label: Some("Manual edit".into()),
    }
}

#[tokio::test]
async fn hierarchy_default_persists_and_undo_redo_are_revisioned() {
    let f = Fixture::new();
    let book = f.service.hierarchy_snapshot().unwrap();
    assert_eq!(book.revision, 0);
    assert_eq!(book.agents.len(), 9);
    assert!(book.presets.len() >= 7);
    let mut next = draft_of(&book);
    // The fixture has no configured provider, so it must preview structurally
    // valid while warning that model choices are not yet connected.
    let preview = f.service.hierarchy_preview(&next).await.unwrap();
    assert!(preview.ok, "{:?}", preview.errors);
    assert!(preview.agents.iter().all(|a| !a.available));
    assert!(!preview.warnings.is_empty());

    next.agents[2].name = "Implementation Lead".into();
    let applied = f.service.hierarchy_apply(0, next.clone()).await.unwrap();
    assert_eq!(applied.revision, 1);
    assert_eq!(applied.agents[2].name, "Implementation Lead");
    assert_eq!(applied.undo.len(), 1);

    let restored = Fixture::service_at(&f.directory.path().join("runtime.db"));
    let restored_book = restored.hierarchy_snapshot().unwrap();
    assert_eq!(restored_book.agents[2].name, "Implementation Lead");
    assert_eq!(
        restored_book.agents[2].supervisor.as_deref(),
        Some("chief-technical-advisor")
    );

    let error = f.service.hierarchy_apply(0, next).await.unwrap_err();
    assert_eq!(error.code, "hierarchy_revision");

    let undone = f
        .service
        .hierarchy_action(HierarchyAction::Undo)
        .unwrap();
    assert_eq!(undone.agents[2].name, "Lead Developer");
    assert_eq!(
        undone.agents[2].supervisor.as_deref(),
        Some("chief-technical-advisor")
    );
    let redone = f
        .service
        .hierarchy_action(HierarchyAction::Redo)
        .unwrap();
    assert_eq!(redone.agents[2].name, "Implementation Lead");
    assert!(f.service.hierarchy_action(HierarchyAction::Redo).is_err());
}

#[tokio::test]
async fn hierarchy_rejects_invalid_drafts_and_preserves_essential_roles() {
    let f = Fixture::new();
    let book = f.service.hierarchy_snapshot().unwrap();

    // Cycle: the chief reports to its own specialist.
    let mut cyclic = draft_of(&book);
    cyclic.agents[0].supervisor = Some("lead-developer".into());
    let error = f.service.hierarchy_apply(0, cyclic).await.unwrap_err();
    assert_eq!(error.code, "hierarchy_invalid");

    // Removing the independent technical advisor is rejected.
    let mut no_advisor = draft_of(&book);
    no_advisor
        .agents
        .retain(|a| a.role_kind != RoleKind::ChiefTechnicalAdvisor);
    assert!(f.service.hierarchy_apply(0, no_advisor).await.is_err());

    // Disabling the advisor is rejected too.
    let mut disabled_advisor = draft_of(&book);
    let advisor = disabled_advisor
        .agents
        .iter_mut()
        .find(|a| a.role_kind == RoleKind::ChiefTechnicalAdvisor)
        .unwrap();
    advisor.enabled = false;
    assert!(
        f.service
            .hierarchy_apply(0, disabled_advisor)
            .await
            .is_err()
    );

    // An explicit unsupported model is an error, not a silent substitution.
    let mut bad_model = draft_of(&book);
    bad_model.agents[2].default_model = Some("not-a-real-model".into());
    let preview = f.service.hierarchy_preview(&bad_model).await.unwrap();
    assert!(!preview.ok);
    assert!(
        preview
            .errors
            .iter()
            .any(|e| e.contains("not available")),
        "{:?}",
        preview.errors
    );

    // Promote a manager tier and confirm a valid edit can still be saved.
    let mut team = draft_of(&book);
    team.agents[2].tier = 2;
    team.agents[2].supervisor = Some("chief-orchestrator".into());
    team.agents[2].role_kind = RoleKind::Manager;
    team.agents[2].name = "Delivery Manager".into();
    let preview = f.service.hierarchy_preview(&team).await.unwrap();
    assert!(preview.ok, "{:?}", preview.errors);
    f.service.hierarchy_apply(0, team).await.unwrap();
}

#[tokio::test]
async fn hierarchy_presets_and_session_binding_work() {
    let f = Fixture::new();
    let single = f
        .service
        .hierarchy_action(HierarchyAction::ResetToPreset {
            preset_id: "single-provider".into(),
        })
        .unwrap();
    assert!(
        single
            .agents
            .iter()
            .all(|a| a.provider_agent.as_deref() == Some("codex"))
    );
    let renamed = f
        .service
        .hierarchy_action(HierarchyAction::RenamePreset {
            preset_id: "custom".into(),
            name: "Owner team".into(),
        })
        .unwrap();
    assert!(renamed.presets.iter().any(|p| p.name == "Owner team"));
    let duplicated = f
        .service
        .hierarchy_action(HierarchyAction::DuplicatePreset {
            preset_id: "custom".into(),
            name: "Copy team".into(),
        })
        .unwrap();
    assert!(
        duplicated
            .presets
            .iter()
            .any(|p| p.name == "Copy team" && !p.builtin)
    );
    let saved = f
        .service
        .hierarchy_action(HierarchyAction::SavePreset {
            preset_id: None,
            name: "My team".into(),
            draft: WorkforceDraft {
                agents: renamed.agents.clone(),
                settings: WorkforceSettings::default(),
                label: None,
            },
        })
        .unwrap();
    assert!(saved.presets.iter().any(|p| p.name == "My team"));
    assert!(f
        .service
        .hierarchy_action(HierarchyAction::DeletePreset {
            preset_id: "custom".into()
        })
        .is_ok());

    f.service
        .hierarchy_action(HierarchyAction::ResetToPreset {
            preset_id: "recommended".into(),
        })
        .unwrap();
    let chat = f.session("Integration chat");
    ready_binding(&f, &chat);
    let bound = f
        .service
        .hierarchy_action(HierarchyAction::BindSession {
            agent_id: "general-software-engineer".into(),
            session_id: Some(chat.id.clone()),
        })
        .unwrap();
    assert_eq!(
        bound
            .agents
            .iter()
            .find(|a| a.id == "general-software-engineer")
            .unwrap()
            .session_id
            .as_ref(),
        Some(&chat.id)
    );
    // A Codex chat cannot be linked to the DeepSeek provider role.
    let error = f
        .service
        .hierarchy_action(HierarchyAction::BindSession {
            agent_id: "lead-developer".into(),
            session_id: Some(chat.id.clone()),
        })
        .unwrap_err();
    assert_eq!(error.code, "hierarchy_session_provider");
    // The same chat cannot be linked to two logical agents.
    let error = f
        .service
        .hierarchy_action(HierarchyAction::BindSession {
            agent_id: "algorithm-ml-specialist".into(),
            session_id: Some(chat.id.clone()),
        })
        .unwrap_err();
    // Provider mismatch is reported before the duplicate check; bind a second
    // Codex role only after unbinding or use a distinct chat.
    assert!(matches!(
        error.code.as_str(),
        "hierarchy_session_provider" | "hierarchy_session_bound"
    ));

    let db = f.service.open().unwrap();
    SessionRepository::update_state(&db, &chat.id, AgentSessionState::Running).unwrap();
    drop(db);
    let live = f.service.hierarchy_live().unwrap();
    let row = live
        .iter()
        .find(|l| l.agent_id == "general-software-engineer")
        .unwrap();
    assert_eq!(row.state, "running");
    assert_eq!(row.session_id.as_ref(), Some(&chat.id));
    let unbound = live
        .iter()
        .find(|l| l.agent_id == "chief-orchestrator")
        .unwrap();
    assert_eq!(unbound.state, "not_bound");
}

#[tokio::test]
async fn hierarchy_apply_syncs_linked_chat_policy_and_respects_revision() {
    let f = Fixture::new();
    let chat = f.session("Linked policy chat");
    ready_binding(&f, &chat);
    let bound = f
        .service
        .hierarchy_action(HierarchyAction::BindSession {
            agent_id: "general-software-engineer".into(),
            session_id: Some(chat.id.clone()),
        })
        .unwrap();
    let mut draft = draft_of(&bound);
    let agent = draft
        .agents
        .iter_mut()
        .find(|a| a.id == "general-software-engineer")
        .unwrap();
    agent.switching = SwitchPolicy::Automatic;
    agent.adaptive_reasoning = true;
    agent.allowed_alternatives = vec!["alt-model".into()];
    agent.limits.max_switches_per_task = 3;
    agent.limits.cooldown_minutes = 15;
    let applied = f.service.hierarchy_apply(bound.revision, draft).await.unwrap();
    let db = f.service.open().unwrap();
    let session = SessionRepository::get(&db, &chat.id).unwrap().unwrap();
    drop(db);
    let book = f.service.adaptive_snapshot().unwrap();
    let policy = book.policy(&session, Scope::Chat);
    assert_eq!(policy.mode, Mode::Automatic);
    assert!(policy.increase && policy.decrease);
    assert_eq!(policy.switches, 3);
    assert_eq!(policy.cooldown_minutes, 15);
    assert_eq!(policy.models, vec!["alt-model".to_string()]);
    assert!(policy.source.is_some());
    assert!(book
        .events
        .iter()
        .all(|e| e.session != chat.id || e.status == "Policy changed"));
    // A second save with the stale revision is rejected before changing policy.
    let mut stale = draft_of(&applied);
    let agent = stale
        .agents
        .iter_mut()
        .find(|a| a.id == "general-software-engineer")
        .unwrap();
    agent.adaptive_reasoning = false;
    agent.switching = SwitchPolicy::Disabled;
    let error = f.service.hierarchy_apply(bound.revision, stale).await.unwrap_err();
    assert_eq!(error.code, "hierarchy_revision");
    let book = f.service.adaptive_snapshot().unwrap();
    assert_eq!(book.policy(&session, Scope::Chat).mode, Mode::Automatic);
}

fn store_book(f: &Fixture, book: &crate::WorkforceBook) {
    let conn = f.service.open().unwrap();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS cryosphere_workforce_v1(id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL)",
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO cryosphere_workforce_v1 VALUES(1, ?1)",
        [serde_json::to_string(book).unwrap()],
    )
    .unwrap();
}

#[test]
fn hierarchy_role_target_defaults_follow_the_role_configuration() {
    let f = Fixture::new();
    let conn = f.service.open().unwrap();
    let lead = crate::vibex_use::hierarchy::role_target_defaults(&conn, "lead-developer")
        .expect("the default lead developer has a resolved target");
    assert_eq!(lead.0, "deepseek-harness");
    assert_eq!(lead.1, "deepseek-official::deepseek-flash");
    assert_eq!(lead.2.as_deref(), Some("high"));
    let advisor = crate::vibex_use::hierarchy::role_target_defaults(&conn, "chief-technical-advisor")
        .expect("the default technical advisor has a resolved target");
    assert_eq!(advisor.0, "codex");
    assert_eq!(advisor.1, "gpt-6.3-astra");
    assert_eq!(advisor.2.as_deref(), Some("xhigh"));
    assert!(crate::vibex_use::hierarchy::role_target_defaults(&conn, "no-such-role").is_none());
}

#[tokio::test]
async fn hierarchy_delegation_gate_enforces_authority_lineage_limits_and_audits() {
    use crate::vibex_use::hierarchy::delegation_plan;

    let f = Fixture::new();
    let boss_chat = f.session("Boss chat");
    let other_chat = f.session("Unlinked chat");
    let mut book = f.service.hierarchy_snapshot().unwrap();
    let codex_models = |book: &mut crate::WorkforceBook, id: &str, model: &str| {
        let agent = book.agents.iter_mut().find(|a| a.id == id).unwrap();
        agent.provider_agent = Some("codex".into());
        agent.default_model = Some(model.into());
        agent.current_model = Some(model.into());
        agent.preferred_model = Some(model.into());
    };
    codex_models(&mut book, "chief-orchestrator", "gpt-5.6-luna");
    codex_models(&mut book, "chief-technical-advisor", "gpt-6.1-sol");
    codex_models(&mut book, "lead-developer", "gpt-6.3-astra");
    codex_models(&mut book, "general-software-engineer", "gpt-6.2-sol");
    {
        let boss = book
            .agents
            .iter_mut()
            .find(|a| a.id == "lead-developer")
            .unwrap();
        boss.role_kind = RoleKind::Manager;
        boss.supervisor = None;
        boss.tier = 2;
        boss.session_id = Some(boss_chat.id.clone());
        boss.permissions.can_delegate = true;
        boss.permissions.max_child_depth = 2;
        boss.permissions.max_concurrent = 2;
        boss.limits.max_concurrent_tasks = 2;
    }
    book.agents
        .iter_mut()
        .find(|a| a.id == "general-software-engineer")
        .unwrap()
        .supervisor = Some("lead-developer".into());
    // Other Codex roles share models with the roles under test; keep this
    // routing test focused on the boss, the advisor and one direct report.
    for id in [
        "algorithm-ml-specialist",
        "frontend-ui-ux-specialist",
        "visual-gui-testing-specialist",
        "routine-maintenance-specialist",
        "independent-reviewer",
    ] {
        book.agents.iter_mut().find(|a| a.id == id).unwrap().enabled = false;
    }
    store_book(&f, &book);

    // Unlinked chats keep the ordinary Vibex delegation behaviour.
    {
        let conn = f.service.open().unwrap();
        let plan = delegation_plan(&conn, &other_chat.id, "codex", Some("gpt-6.2-sol")).unwrap();
        assert!(plan.is_none());
    }
    // A caller cannot delegate to itself (that would duplicate reasoning), but
    // a report below it in the reporting line is valid.
    {
        let conn = f.service.open().unwrap();
        let error = delegation_plan(&conn, &boss_chat.id, "codex", Some("gpt-6.3-astra"))
            .unwrap_err();
        assert_eq!(error.code, "hierarchy_self_delegation");
        let plan = delegation_plan(&conn, &boss_chat.id, "codex", Some("gpt-6.2-sol"))
            .unwrap()
            .expect("a direct report is in the line");
        assert_eq!(plan.target_agent_id, "general-software-engineer");
    }
    // The independent Technical Advisor does not report to this manager.
    {
        let conn = f.service.open().unwrap();
        let error = delegation_plan(&conn, &boss_chat.id, "codex", Some("gpt-6.1-sol"))
            .unwrap_err();
        assert_eq!(error.code, "hierarchy_reporting");
    }
    // A target that no enabled agent owns is refused, not guessed.
    {
        let conn = f.service.open().unwrap();
        let error =
            delegation_plan(&conn, &boss_chat.id, "fake-agent", Some("fake-gpt-5")).unwrap_err();
        assert_eq!(error.code, "hierarchy_target_required");
    }
    // The Chief Orchestrator may route to any enabled agent.
    book.agents
        .iter_mut()
        .find(|a| a.id == "lead-developer")
        .unwrap()
        .role_kind = RoleKind::ChiefOrchestrator;
    store_book(&f, &book);
    {
        let conn = f.service.open().unwrap();
        let plan = delegation_plan(&conn, &boss_chat.id, "codex", Some("gpt-6.1-sol"))
            .unwrap()
            .expect("the chief orchestrator may route across teams");
        assert_eq!(plan.target_agent_id, "chief-technical-advisor");
    }
    book.agents
        .iter_mut()
        .find(|a| a.id == "lead-developer")
        .unwrap()
        .role_kind = RoleKind::Manager;
    // Delegation permission is required.
    book.agents
        .iter_mut()
        .find(|a| a.id == "lead-developer")
        .unwrap()
        .permissions
        .can_delegate = false;
    store_book(&f, &book);
    {
        let conn = f.service.open().unwrap();
        let error = delegation_plan(&conn, &boss_chat.id, "codex", Some("gpt-6.2-sol"))
            .unwrap_err();
        assert_eq!(error.code, "hierarchy_delegation_denied");
    }
    // A zero depth budget refuses further delegation from this agent.
    {
        let boss = book
            .agents
            .iter_mut()
            .find(|a| a.id == "lead-developer")
            .unwrap();
        boss.permissions.can_delegate = true;
        boss.permissions.max_child_depth = 0;
    }
    store_book(&f, &book);
    {
        let conn = f.service.open().unwrap();
        let error = delegation_plan(&conn, &boss_chat.id, "codex", Some("gpt-6.2-sol"))
            .unwrap_err();
        assert_eq!(error.code, "hierarchy_depth_limit");
    }
    // One active task fills a per-agent limit of one.
    {
        let boss = book
            .agents
            .iter_mut()
            .find(|a| a.id == "lead-developer")
            .unwrap();
        boss.permissions.max_child_depth = 2;
        boss.limits.max_concurrent_tasks = 1;
    }
    store_book(&f, &book);
    let _active = f.task(&boss_chat, &other_chat, "active-hierarchy-task", None);
    {
        let conn = f.service.open().unwrap();
        let error = delegation_plan(&conn, &boss_chat.id, "codex", Some("gpt-6.2-sol"))
            .unwrap_err();
        assert_eq!(error.code, "hierarchy_agent_busy");
    }
    // The workforce-wide limit applies across agents and providers.
    book.agents
        .iter_mut()
        .find(|a| a.id == "lead-developer")
        .unwrap()
        .limits
        .max_concurrent_tasks = 2;
    book.settings.max_concurrent_agents = 1;
    store_book(&f, &book);
    {
        let conn = f.service.open().unwrap();
        let error = delegation_plan(&conn, &boss_chat.id, "codex", Some("gpt-6.2-sol"))
            .unwrap_err();
        assert_eq!(error.code, "hierarchy_concurrency");
    }
    // The provider-specific limit is checked after the workforce limit.
    book.settings.max_concurrent_agents = 6;
    book.settings.provider_concurrency.insert("codex".into(), 1);
    store_book(&f, &book);
    {
        let conn = f.service.open().unwrap();
        let error = delegation_plan(&conn, &boss_chat.id, "codex", Some("gpt-6.2-sol"))
            .unwrap_err();
        assert_eq!(error.code, "hierarchy_provider_concurrency");
    }
    // Raising the provider limit lets the delegation through again.
    book.settings.provider_concurrency.insert("codex".into(), 2);
    store_book(&f, &book);
    let plan = {
        let conn = f.service.open().unwrap();
        let plan = delegation_plan(&conn, &boss_chat.id, "codex", Some("gpt-6.2-sol"))
            .unwrap()
            .expect("limits allow the second task");
        crate::vibex_use::hierarchy::record_delegation_started(
            &conn,
            &plan,
            "delegation_audit_test",
        );
        plan
    };
    assert_eq!(plan.target_agent_id, "general-software-engineer");
    let entries = f.service.hierarchy_audit(100).unwrap();
    assert!(entries.iter().any(|e| e.kind == "delegation.denied"
        && e.detail.contains("hierarchy_reporting")
        && e.agent_id.as_deref() == Some("lead-developer")));
    assert!(entries.iter().any(|e| e.kind == "delegation.denied"
        && e.detail.contains("hierarchy_provider_concurrency")));
    assert!(entries.iter().any(|e| e.kind == "delegation.started"
        && e.detail.contains("delegation_audit_test")
        && e.detail.contains("General Software Engineer")
        && e.session_id.as_deref() == Some(boss_chat.id.as_str())));
}

fn insert_usage_fact(
    f: &Fixture,
    chat: &AgentSession,
    agent: &str,
    key: &str,
    tokens: u64,
    at_ms: i64,
) {
    let conn = f.service.open().unwrap();
    let key = format!("usage_execution_{key}");
    conn.execute(
        "INSERT INTO agent_turn_usage_facts(
            usage_execution_id, session_id, project_id, workspace_id, binding_id,
            activation_generation, reset_epoch, agent_id, auth_source_kind, auth_source_id,
            auth_source_revision, execution_status, total_delta, reported_fields, coverage,
            dispatched_at_ms, created_at_ms, updated_at_ms
        ) VALUES (?1,?2,?3,?4,'binding_budget_test',0,0,?5,'agent_account','agent_auth_context_budgettest0000000000000001',1,'completed',?6,32,'complete',?7,?7,?7)",
        rusqlite::params![
            key,
            chat.id.as_str(),
            chat.project_id.as_str(),
            chat.workspace_id.as_str(),
            agent,
            tokens as i64,
            at_ms
        ],
    )
    .unwrap();
}

#[tokio::test]
async fn hierarchy_delegation_gate_enforces_token_budgets() {
    use crate::vibex_use::hierarchy::delegation_plan;
    use chrono::{Datelike, TimeZone, Utc};

    let f = Fixture::new();
    let chat = f.session("Budget chat");
    let now = unix_timestamp_ms();
    let date = Utc.timestamp_millis_opt(now).single().unwrap();
    let month_start = Utc
        .with_ymd_and_hms(date.year(), date.month(), 1, 0, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis();
    let mut book = f.service.hierarchy_snapshot().unwrap();
    {
        let boss = book
            .agents
            .iter_mut()
            .find(|a| a.id == "lead-developer")
            .unwrap();
        boss.provider_agent = Some("codex".into());
        boss.default_model = Some("gpt-6.3-astra".into());
        boss.current_model = Some("gpt-6.3-astra".into());
        boss.preferred_model = Some("gpt-6.3-astra".into());
        boss.role_kind = RoleKind::Manager;
        boss.supervisor = None;
        boss.tier = 2;
        boss.session_id = Some(chat.id.clone());
        boss.permissions.can_delegate = true;
        boss.permissions.max_child_depth = 2;
        boss.permissions.max_concurrent = 2;
        boss.limits.max_concurrent_tasks = 2;
        boss.limits.daily_tokens = Some(1);
    }
    book.agents
        .iter_mut()
        .find(|a| a.id == "general-software-engineer")
        .unwrap()
        .supervisor = Some("lead-developer".into());
    store_book(&f, &book);
    let plan = |f: &Fixture| {
        let conn = f.service.open().unwrap();
        let result = delegation_plan(&conn, &chat.id, "codex", Some("gpt-6.2-sol"));
        drop(conn);
        result
    };
    // Unknown usage never blocks a positive budget.
    assert!(plan(&f).unwrap().is_some());

    insert_usage_fact(&f, &chat, "codex", "usage-today", 500, now);
    insert_usage_fact(&f, &chat, "other-agent", "usage-other", 100, now);
    insert_usage_fact(&f, &chat, "codex", "usage-month", 50, month_start);

    // Agent daily budget: exactly 500 observed tokens for this agent today.
    book.agents
        .iter_mut()
        .find(|a| a.id == "lead-developer")
        .unwrap()
        .limits
        .daily_tokens = Some(500);
    store_book(&f, &book);
    let error = plan(&f).unwrap_err();
    assert_eq!(error.code, "hierarchy_token_budget");
    assert!(error.message.contains("daily token budget"), "{}", error.message);
    // Another agent's usage in the same project is not charged to this agent.
    book.agents
        .iter_mut()
        .find(|a| a.id == "lead-developer")
        .unwrap()
        .limits
        .daily_tokens = Some(501);
    store_book(&f, &book);
    assert!(plan(&f).unwrap().is_some());

    // Agent monthly budget: 500 today + 50 earlier this month.
    {
        let boss = book
            .agents
            .iter_mut()
            .find(|a| a.id == "lead-developer")
            .unwrap();
        boss.limits.daily_tokens = None;
        boss.limits.monthly_tokens = Some(550);
    }
    store_book(&f, &book);
    let error = plan(&f).unwrap_err();
    assert_eq!(error.code, "hierarchy_token_budget");
    assert!(error.message.contains("monthly token budget"), "{}", error.message);
    book.agents
        .iter_mut()
        .find(|a| a.id == "lead-developer")
        .unwrap()
        .limits
        .monthly_tokens = Some(551);
    store_book(&f, &book);
    assert!(plan(&f).unwrap().is_some());
    book.agents
        .iter_mut()
        .find(|a| a.id == "lead-developer")
        .unwrap()
        .limits
        .monthly_tokens = None;

    // Workforce daily budget: all agents in this project today = 600.
    book.settings.daily_token_budget = Some(600);
    store_book(&f, &book);
    let error = plan(&f).unwrap_err();
    assert_eq!(error.code, "hierarchy_token_budget");
    assert!(error.message.contains("daily workforce"), "{}", error.message);
    book.settings.daily_token_budget = Some(601);
    store_book(&f, &book);
    assert!(plan(&f).unwrap().is_some());

    // Workforce monthly budget: all agents in this project this month = 650.
    book.settings.daily_token_budget = None;
    book.settings.monthly_token_budget = Some(650);
    store_book(&f, &book);
    let error = plan(&f).unwrap_err();
    assert_eq!(error.code, "hierarchy_token_budget");
    assert!(error.message.contains("monthly workforce"), "{}", error.message);
    book.settings.monthly_token_budget = Some(651);
    store_book(&f, &book);
    assert!(plan(&f).unwrap().is_some());

    // Raising every budget lets the delegation through, and refusals are audited.
    book.settings.monthly_token_budget = None;
    store_book(&f, &book);
    assert!(plan(&f).unwrap().is_some());
    let entries = f.service.hierarchy_audit(100).unwrap();
    assert!(entries
        .iter()
        .any(|e| e.kind == "delegation.denied" && e.detail.contains("hierarchy_token_budget")));
}

#[tokio::test]
async fn delegate_tool_call_from_a_linked_chat_is_refused_by_the_hierarchy_gate() {
    let f = Fixture::new();
    let chat = f.session("Bound tool caller");
    let selection = SessionRuntimeSelection::provider(
        chat.agent_id.clone(),
        ProviderProfileId::parse("provider_fixture").unwrap(),
        "fixture-model",
    );
    {
        let mut conn = f.service.open().unwrap();
        let now = unix_timestamp_ms();
        let binding = RuntimeBinding {
            binding_id: RuntimeBindingId::new(),
            session_id: chat.id.clone(),
            agent_id: chat.agent_id.clone(),
            transport_kind: TransportKind::Acp,
            auth_source: selection.auth_source.clone(),
            auth_source_revision: 1,
            adapter_id: AcpAdapterId::parse("codex-acp").unwrap(),
            adapter_version: "1.0.0".to_string(),
            adapter_compatibility_identity: "codex-acp@1".to_string(),
            native_session_id: Some("fixture-native-hierarchy-gate".to_string()),
            native_state_home_id: NativeStateHomeId::new(),
            provider_resume_identity: None,
            process_spawn_fingerprint: "hierarchy-gate-test".to_string(),
            session_runtime_config_state: Default::default(),
            capability_snapshot: None,
            restore_compatibility_key: None,
            last_context_sequence: 0,
            last_summary_sequence: 0,
            context_bridge_version: 0,
            activation_generation: 0,
            binding_state: BindingState::Current,
            created_by_switch_id: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        AgentSessionRuntimeRepository::initialize_runtime_selection(
            &mut conn, &binding, &selection,
        )
        .unwrap();
    }
    let mut book = f.service.hierarchy_snapshot().unwrap();
    let boss = book
        .agents
        .iter_mut()
        .find(|a| a.id == "lead-developer")
        .unwrap();
    boss.provider_agent = Some("codex".into());
    boss.default_model = Some("fixture-model".into());
    boss.current_model = Some("fixture-model".into());
    boss.preferred_model = Some("fixture-model".into());
    boss.session_id = Some(chat.id.clone());
    boss.permissions.can_delegate = false;
    store_book(&f, &book);

    let actor = f.actor(&chat);
    let arguments = serde_json::json!({
        "idempotencyKey": "hierarchy-tool-gate",
        "task": {"prompt": "Do the work and report back", "title": "Hierarchy gate"},
        "session": {"kind": "new"}
    });
    let error = f
        .service
        .call(actor, VibexUseTool::Delegate, arguments)
        .await
        .unwrap_err();
    assert_eq!(error.code, "hierarchy_delegation_denied", "{}", error.message);
    let conn = f.service.open().unwrap();
    assert!(AgentDelegationRepository::list_active(&conn)
        .unwrap()
        .is_empty());
    drop(conn);
    let entries = f.service.hierarchy_audit(10).unwrap();
    assert!(entries.iter().any(|e| e.kind == "delegation.denied"
        && e.detail.contains("hierarchy_delegation_denied")
        && e.session_id.as_deref() == Some(chat.id.as_str())));
}

#[tokio::test]
async fn hierarchy_routes_shared_models_to_a_unique_report_or_an_explicit_role() {
    use crate::vibex_use::hierarchy::delegation_plan_with;

    let f = Fixture::new();
    let chat = f.session("Orchestrator routing chat");
    let mut book = f.service.hierarchy_snapshot().unwrap();
    book.agents
        .iter_mut()
        .find(|a| a.id == "chief-orchestrator")
        .unwrap()
        .session_id = Some(chat.id.clone());
    store_book(&f, &book);
    let conn = f.service.open().unwrap();
    // GPT-6.2 Sol serves both the Orchestrator and the General Software
    // Engineer. Without an explicit role the one other candidate wins, so the
    // Orchestrator reaches its report instead of failing on an ambiguous model.
    let plan = delegation_plan_with(&conn, &chat.id, "codex", Some("gpt-6.2-sol"), None)
        .unwrap()
        .expect("the general software engineer is the only other Sol role");
    assert_eq!(plan.caller_agent_id, "chief-orchestrator");
    assert_eq!(plan.target_agent_id, "general-software-engineer");
    // GPT-6.3 Astra serves several roles; model alone cannot decide.
    let error = delegation_plan_with(&conn, &chat.id, "codex", Some("gpt-6.3-astra"), None)
        .unwrap_err();
    assert_eq!(error.code, "hierarchy_target_required");
    // Naming the role resolves it.
    let plan = delegation_plan_with(
        &conn,
        &chat.id,
        "codex",
        Some("gpt-6.3-astra"),
        Some("independent-reviewer"),
    )
    .unwrap()
    .expect("explicit hierarchyAgent selects the reviewer");
    assert_eq!(plan.target_agent_id, "independent-reviewer");
    // Naming the caller itself is a self-delegation refusal.
    let error = delegation_plan_with(
        &conn,
        &chat.id,
        "codex",
        Some("gpt-6.2-sol"),
        Some("chief-orchestrator"),
    )
    .unwrap_err();
    assert_eq!(error.code, "hierarchy_self_delegation");
}

#[tokio::test]
async fn hierarchy_switching_policies_and_reasoning_range_map_to_chat_policy() {
    let f = Fixture::new();
    let chat = f.session("Policy mapping chat");
    ready_binding(&f, &chat);
    let bound = f
        .service
        .hierarchy_action(HierarchyAction::BindSession {
            agent_id: "general-software-engineer".into(),
            session_id: Some(chat.id.clone()),
        })
        .unwrap();
    let db = f.service.open().unwrap();
    let session = SessionRepository::get(&db, &chat.id).unwrap().unwrap();
    drop(db);
    // The default assignment for this role is Automatic / Medium, with the
    // provider's reasoning range and the GPT-6.3 Astra allowlist.
    let auto = f
        .service
        .adaptive_snapshot()
        .unwrap()
        .policy(&session, Scope::Chat);
    assert_eq!(auto.mode, Mode::Automatic);
    assert!(auto.increase && auto.decrease);
    assert_eq!(auto.preferred, Some(1));
    assert_eq!(auto.models, vec!["gpt-6.3-astra".to_string()]);
    assert!(auto.source.is_some());
    assert_eq!((auto.minimum, auto.maximum), (0, 4));

    // Approval: the system may recommend, but the owner must approve.
    let mut draft = draft_of(&bound);
    let agent = draft
        .agents
        .iter_mut()
        .find(|a| a.id == "general-software-engineer")
        .unwrap();
    agent.switching = SwitchPolicy::Approval;
    agent.effort_min = Some("low".into());
    agent.effort_max = Some("high".into());
    agent.default_effort = Some("high".into());
    let applied = f.service.hierarchy_apply(bound.revision, draft).await.unwrap();
    let policy = f
        .service
        .adaptive_snapshot()
        .unwrap()
        .policy(&session, Scope::Chat);
    assert_eq!(policy.mode, Mode::Recommendation);
    assert!(policy.increase && policy.decrease);
    assert_eq!(
        (policy.minimum, policy.maximum, policy.preferred),
        (0, 2, Some(2))
    );

    // Manual: only the owner changes model or reasoning. The system may not
    // propose or auto-apply anything, and allowlists are not used.
    let mut draft = draft_of(&applied);
    let agent = draft
        .agents
        .iter_mut()
        .find(|a| a.id == "general-software-engineer")
        .unwrap();
    agent.switching = SwitchPolicy::Manual;
    agent.adaptive_reasoning = true;
    let applied = f.service.hierarchy_apply(applied.revision, draft).await.unwrap();
    let manual = f
        .service
        .adaptive_snapshot()
        .unwrap()
        .policy(&session, Scope::Chat);
    assert_eq!(manual.mode, Mode::Disabled);
    assert!(!manual.increase && !manual.decrease);
    assert!(manual.models.is_empty() && manual.source.is_none());
    assert_eq!((manual.minimum, manual.maximum), (0, 2));

    // An inverted range or a default outside it blocks preview and apply.
    let mut inverted = draft_of(&applied);
    let agent = inverted
        .agents
        .iter_mut()
        .find(|a| a.id == "general-software-engineer")
        .unwrap();
    agent.effort_min = Some("high".into());
    agent.effort_max = Some("low".into());
    let preview = f.service.hierarchy_preview(&inverted).await.unwrap();
    assert!(!preview.ok);
    assert!(preview.errors.iter().any(|e| e.contains("above its maximum")));
    let mut outside = draft_of(&applied);
    let agent = outside
        .agents
        .iter_mut()
        .find(|a| a.id == "general-software-engineer")
        .unwrap();
    agent.effort_min = Some("low".into());
    agent.effort_max = Some("high".into());
    agent.default_effort = Some("max".into());
    let preview = f.service.hierarchy_preview(&outside).await.unwrap();
    assert!(!preview.ok);
    assert!(
        preview
            .errors
            .iter()
            .any(|e| e.contains("inside its allowed range")),
        "{:?}",
        preview.errors
    );
    assert_eq!(
        f.service
            .hierarchy_apply(applied.revision, outside)
            .await
            .unwrap_err()
            .code,
        "hierarchy_invalid"
    );
}
