//! Testes integrados da camada de orquestração F2 (`targets`, `revisions`,
//! `plan`, `apply`, `confirm`, `rollback`, `quick_blocks`, RBAC HTTP,
//! anti-lockout `422`, trava otimista `409`, auditoria e ferramentas IA).

use std::sync::{Arc, Mutex};

use agent_protocol::firewall::{FirewallCall, QuickBlockAction};
use async_trait::async_trait;
use axum::http::HeaderValue;
use chrono::{Duration, TimeZone, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    ai::{args::ToolArgs, tools::run_handler},
    alerts::contracts::AlertEvaluationContext,
    audit::{AuditActor, AUTHENTICATED_USER_HEADER},
    devices::access::DeviceSshMode,
    events::EventBus,
    models::_entities::{audit_logs, devices, probes, users},
    notifications::NotificationMessage,
    shared::{
        client_addr::{CLIENT_EDGE_HEADER, CLIENT_IP_HEADER},
        errors::{AppError, AppResult},
    },
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectOptions, ConnectionTrait, Database, DatabaseBackend,
    EntityTrait, QueryFilter, Set, Statement,
};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{
    ai::ApplyFirewallQuickBlockTool,
    central::{Central, CentralServices},
    controllers,
    driver::{FirewallAgentCaller, TargetEnvironmentMeta, TargetHandle},
    entities::{firewall_quick_blocks, firewall_revisions, firewall_targets},
    migrations::{MigratorTrait, TestMigrator},
    model::{
        CanonicalRuleset, CoexistenceMode, DriverKind, ManagementGuard, QuickBlockDirection,
        QuickBlockStatus, TargetKind,
    },
    services::{apply, plan, quick_blocks, revisions, sse, targets, transport::TestHandleOverride},
    traffic::FirewallTrafficService,
    views::{
        ApplyChangesInput, CreateQuickBlockInput, CreateTargetInput, ImportTargetInput,
        PlanChangesInput, SaveDraftInput, UpdateTargetInput,
    },
};

/// Dublê determinístico do canal `FirewallCall` do `netmonitor-agent`.
#[derive(Default)]
struct FakeLinuxAgent {
    calls: Mutex<Vec<String>>,
    last_apply_base_hash: Mutex<Option<String>>,
    dry_run_ok: Mutex<bool>,
    applied_hash: Mutex<String>,
    restored_hash: Mutex<Option<String>>,
}

impl FakeLinuxAgent {
    fn new(initial_hash: &str) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            last_apply_base_hash: Mutex::new(None),
            dry_run_ok: Mutex::new(true),
            applied_hash: Mutex::new(initial_hash.to_owned()),
            restored_hash: Mutex::new(Some(initial_hash.to_owned())),
        })
    }

    fn set_applied_hash(&self, hash: &str) {
        *self.applied_hash.lock().expect("lock") = hash.to_owned();
    }

    fn set_restored_hash(&self, hash: Option<&str>) {
        *self.restored_hash.lock().expect("lock") = hash.map(str::to_owned);
    }

    fn last_apply_base_hash(&self) -> Option<String> {
        self.last_apply_base_hash.lock().expect("lock").clone()
    }

    fn set_dry_run_ok(&self, ok: bool) {
        *self.dry_run_ok.lock().expect("lock") = ok;
    }

    fn recorded_calls(&self) -> Vec<String> {
        self.calls.lock().expect("lock").clone()
    }
}

#[async_trait]
impl FirewallAgentCaller for FakeLinuxAgent {
    async fn call(&self, call: FirewallCall, _timeout_ms: u64) -> AppResult<Value> {
        let tag = match &call {
            FirewallCall::ProbeEnvironment => "probe",
            FirewallCall::Inspect => "inspect",
            FirewallCall::ReadCounters => "read_counters",
            FirewallCall::DryRun { .. } => "dry_run",
            FirewallCall::Apply { .. } => "apply",
            FirewallCall::Confirm { .. } => "confirm",
            FirewallCall::Rollback { .. } => "rollback",
            FirewallCall::QuickBlock {
                action: QuickBlockAction::Add,
                ..
            } => "quick_block:add",
            FirewallCall::QuickBlock {
                action: QuickBlockAction::Remove,
                ..
            } => "quick_block:remove",
        };
        self.calls.lock().expect("lock").push(tag.to_owned());

        match call {
            FirewallCall::ProbeEnvironment => Ok(serde_json::to_value(TargetEnvironmentMeta {
                target_id: 1,
                target_name: "srv-debian".into(),
                os_version: Some("Debian 12".into()),
                firewall_backend_version: Some("nftables 1.0.6".into()),
                interfaces: vec!["eth0".into(), "wg0".into()],
                management_endpoints: vec!["10.0.0.0/24".into()],
                docker_detected: false,
                wireguard_interfaces: vec!["wg0".into()],
                active_managers: vec![],
                in_container: false,
                isolated_netns: false,
                has_cap_net_admin: true,
                ipv6_enabled: true,
                fasttrack_detected: false,
                routeros_major: None,
                routeros_minor: None,
            })
            .expect("serialize meta")),
            FirewallCall::Inspect => Ok(json!({
                "rulesetJson": json!({
                    "nftables": [
                        { "metainfo": { "version": "1.0.6", "json_schema_version": 1 } },
                        { "table": { "family": "inet", "name": "netmonitor_fw", "handle": 1 } },
                        {
                            "chain": {
                                "family": "inet",
                                "table": "netmonitor_fw",
                                "name": "nm_input",
                                "handle": 2,
                                "type": "filter",
                                "hook": "input",
                                "prio": 0,
                                "policy": "drop"
                            }
                        }
                    ]
                })
                .to_string(),
                "environment": {
                    "targetId": 1,
                    "targetName": "srv-debian",
                    "interfaces": ["eth0", "wg0"],
                    "hasCapNetAdmin": true,
                    "ipv6Enabled": true
                }
            })),
            FirewallCall::DryRun { .. } => {
                let ok = *self.dry_run_ok.lock().expect("lock");
                if ok {
                    Ok(json!({ "ok": true }))
                } else {
                    Ok(json!({ "ok": false, "stderr": "syntax error in nftables script" }))
                }
            }
            FirewallCall::Apply {
                transaction_id,
                base_hash,
                confirm_timeout_secs,
                ..
            } => {
                *self.last_apply_base_hash.lock().expect("lock") = Some(base_hash);
                let state_hash = self.applied_hash.lock().expect("lock").clone();
                Ok(json!({
                    "transactionId": transaction_id,
                    "stateHash": state_hash,
                    "autoRollbackArmed": confirm_timeout_secs.is_some(),
                }))
            }
            FirewallCall::Confirm { transaction_id } => Ok(json!({
                "transactionId": transaction_id,
                "confirmedAt": Utc::now().to_rfc3339(),
                "persistedToDisk": true,
            })),
            FirewallCall::Rollback { transaction_id } => {
                let restored = self.restored_hash.lock().expect("lock").clone();
                Ok(json!({
                    "transactionId": transaction_id,
                    "restoredStateHash": restored,
                }))
            }
            FirewallCall::QuickBlock { .. } | FirewallCall::ReadCounters => {
                Ok(json!({ "ok": true }))
            }
        }
    }
}

async fn test_ctx() -> AppContext {
    let db = Database::connect(
        ConnectOptions::new("sqlite::memory:".to_owned())
            .max_connections(1)
            .min_connections(1)
            .to_owned(),
    )
    .await
    .expect("sqlite memory");
    db.execute_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        "PRAGMA foreign_keys = ON;",
    ))
    .await
    .expect("pragma");
    TestMigrator::up(&db, None).await.expect("migrations up");

    let mut ctx = loco_rs::tests_cfg::app::get_app_context().await;
    ctx.db = db;
    let bus = EventBus::create();
    ctx.shared_store.insert(bus);
    ctx
}

async fn seed_probe(ctx: &AppContext, name: &str) -> probes::Model {
    probes::ActiveModel {
        name: Set(name.into()),
        token_hash: Set(format!("hash-{name}")),
        status: Set("online".into()),
        configuration: Set(Some(json!({ "role": "agent" }))),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("seed probe")
}

async fn seed_user(ctx: &AppContext, email: &str, role: &str) -> users::Model {
    let pid = Uuid::new_v4();
    users::ActiveModel {
        pid: Set(pid),
        email: Set(email.into()),
        password: Set("hashed".into()),
        api_key: Set(format!("key-{pid}")),
        name: Set(format!("User {role}")),
        role: Set(role.into()),
        active: Set(true),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("seed user")
}

fn attach_fake_agent(ctx: &AppContext, target_id: i64, probe_id: i64, agent: Arc<FakeLinuxAgent>) {
    TestHandleOverride::install(
        ctx,
        TestHandleOverride::new(move |t| {
            (t.id == target_id).then(|| TargetHandle {
                target_id,
                target_kind: TargetKind::LinuxAgent,
                driver_kind: DriverKind::DebianNftables,
                probe_id: Some(probe_id),
                device_id: None,
                ssh: None,
                agent: Some(agent.clone()),
            })
        }),
    );
}

struct LiveTestServer {
    base_url: String,
    client: reqwest::Client,
    _task: tokio::task::JoinHandle<()>,
}

impl LiveTestServer {
    async fn start(ctx: &AppContext) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("local addr");
        let router = controllers::test_router(ctx.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            base_url: format!("http://{addr}"),
            client: reqwest::Client::new(),
            _task: task,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }
}

#[tokio::test]
async fn fluxo_f2_completo_commit_confirm_trava_otimista_e_reconciliacao() {
    let ctx = test_ctx().await;
    let admin = seed_user(&ctx, "admin-f2@test.local", "admin").await;
    let probe = seed_probe(&ctx, "debian-edge-1").await;
    let now = Utc.with_ymd_and_hms(2026, 12, 30, 12, 0, 0).unwrap();

    // 1. Cria alvo Linux
    let created = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "Edge Debian 01".into(),
            target_kind: TargetKind::LinuxAgent,
            driver_kind: DriverKind::DebianNftables,
            probe_id: Some(probe.id),
            device_id: None,
            site_id: None,
            coexistence_mode: Some(CoexistenceMode::CoexistIsolatedTable),
            management_guard: Some(ManagementGuard {
                enabled: true,
                preserve_ssh_ports: vec![22],
                preserve_management_cidrs: vec!["10.0.0.0/24".into()],
                preserve_agent_egress: true,
                preserve_established: true,
            }),
        },
        now,
    )
    .await
    .expect("create target");
    assert_eq!(created.name, "Edge Debian 01");

    // Probe duplicado -> 409 Conflict
    let dup = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "Duplicado".into(),
            target_kind: TargetKind::LinuxAgent,
            driver_kind: DriverKind::DebianNftables,
            probe_id: Some(probe.id),
            device_id: None,
            site_id: None,
            coexistence_mode: None,
            management_guard: None,
        },
        now,
    )
    .await;
    assert!(matches!(dup, Err(AppError::Conflict(_))));

    let fake = FakeLinuxAgent::new("hash-v1");
    attach_fake_agent(&ctx, created.id, probe.id, fake.clone());

    // 2. Probe + Inspect + Import
    let probe_rep = targets::probe_target(&ctx, created.id, now)
        .await
        .expect("probe");
    assert!(probe_rep.ready);
    assert!(probe_rep.interfaces.contains(&"eth0".to_string()));

    let inspected =
        targets::inspect_target(&ctx, created.id, DeviceSshMode::Interactive, true, now)
            .await
            .expect("inspect");
    let observed_hash = inspected.observed.state_hash.clone();
    assert!(!observed_hash.is_empty());

    let imported = targets::import_target(
        &ctx,
        created.id,
        ImportTargetInput::default(),
        Some(admin.id),
        now,
    )
    .await
    .expect("import");
    assert_eq!(imported.version, 1);

    // 3. Salva rascunho v2
    let draft = revisions::save_draft(
        &ctx.db,
        created.id,
        SaveDraftInput {
            canonical: Some(imported.canonical.clone()),
            from_revision_id: None,
            change_note: Some("Ajuste inicial".into()),
        },
        Some(admin.id),
        now,
    )
    .await
    .expect("save draft");
    assert_eq!(draft.version, 2);

    // 4. Plan: operator => simulation_only=true, can_apply=false; admin => can_apply=true
    let op_plan = plan::plan_changes(
        &ctx,
        created.id,
        PlanChangesInput {
            canonical: None,
            revision_id: Some(draft.revision_id),
            simulation_only: false,
            skip_remote_dry_run: false,
        },
        false,
        now,
    )
    .await
    .expect("operator plan");
    assert!(op_plan.simulation_only);
    assert!(!op_plan.can_apply);
    assert!(op_plan.dry_run.ok);

    let adm_plan = plan::plan_changes(
        &ctx,
        created.id,
        PlanChangesInput {
            canonical: None,
            revision_id: Some(draft.revision_id),
            simulation_only: false,
            skip_remote_dry_run: true,
        },
        true,
        now,
    )
    .await
    .expect("admin plan");
    assert!(!adm_plan.simulation_only);
    assert!(adm_plan.can_apply);
    assert_eq!(adm_plan.plan.base_state_hash, observed_hash);

    // 5. Trava otimista: baseStateHash diferente -> 409 Conflict
    let stale_err = apply::apply_changes(
        &ctx,
        created.id,
        ApplyChangesInput {
            canonical: None,
            revision_id: Some(draft.revision_id),
            base_state_hash: "hash-desatualizado".into(),
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(120),
            change_note: None,
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now,
    )
    .await;
    assert!(matches!(stale_err, Err(AppError::Conflict(_))));

    // 5b. Dry-run falhando no alvo -> 422 Validation
    fake.set_dry_run_ok(false);
    let dry_err = apply::apply_changes(
        &ctx,
        created.id,
        ApplyChangesInput {
            canonical: None,
            revision_id: Some(draft.revision_id),
            base_state_hash: observed_hash.clone(),
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(120),
            change_note: None,
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now,
    )
    .await;
    assert!(matches!(dry_err, Err(AppError::Validation(_))));
    fake.set_dry_run_ok(true);

    // 6. Anti-lockout: desligar ManagementGuard sem nome exato -> 422 Validation
    let mut unsafe_canonical = imported.canonical.clone();
    unsafe_canonical.management_guard.enabled = false;
    let disable_err = apply::apply_changes(
        &ctx,
        created.id,
        ApplyChangesInput {
            canonical: Some(unsafe_canonical),
            revision_id: None,
            base_state_hash: observed_hash.clone(),
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(120),
            change_note: None,
            confirm_disable_guard_target_name: Some("nome-errado".into()),
        },
        Some(admin.id),
        now,
    )
    .await;
    assert!(matches!(disable_err, Err(AppError::Validation(_))));

    // 7. Apply usando `adm_plan.plan.base_state_hash` com commit-confirm: remainingSecs=120, serverNow=now, SSE emitido
    let bus = EventBus::from_context(&ctx).expect("bus");
    let mut rx = bus.subscribe();
    fake.set_applied_hash("hash-aplicado-v3");

    let applied = apply::apply_changes(
        &ctx,
        created.id,
        ApplyChangesInput {
            canonical: None,
            revision_id: Some(draft.revision_id),
            base_state_hash: adm_plan.plan.base_state_hash.clone(),
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(120),
            change_note: Some("Aplicação v3".into()),
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now,
    )
    .await
    .expect("apply commit-confirm");

    assert_eq!(
        fake.last_apply_base_hash().as_deref(),
        Some(observed_hash.as_str())
    );
    assert_eq!(
        applied.target.observed_state_hash.as_deref(),
        Some(observed_hash.as_str()),
        "observed_state_hash não deve ser sobrescrito antes do confirm"
    );

    let applied_rev_id = applied.receipt.revision_id.expect("revision_id");
    assert!(applied.receipt.auto_rollback_armed);
    assert_eq!(applied.receipt.remaining_secs, Some(120));
    assert_eq!(applied.receipt.server_now, now);
    assert!(applied.target.pending_tx.is_some());

    // Verifica eventos SSE publicados
    let mut saw_pending_progress = false;
    let mut saw_target_updated = false;
    while let Ok(ev) = rx.try_recv() {
        if ev.event_type == sse::EVENT_APPLY_PROGRESS
            && ev.payload.get("stage").and_then(Value::as_str) == Some("pending_confirm")
        {
            assert_eq!(
                ev.payload.get("remainingSecs").and_then(Value::as_u64),
                Some(120)
            );
            saw_pending_progress = true;
        }
        if ev.event_type == sse::EVENT_TARGET_UPDATED {
            saw_target_updated = true;
        }
    }
    assert!(
        saw_pending_progress,
        "deve emitir firewall:apply_progress pending_confirm"
    );
    assert!(saw_target_updated, "deve emitir firewall:target_updated");

    // Segunda aplicação concorrente enquanto há pendência -> 409 Conflict
    let concurrent = apply::apply_changes(
        &ctx,
        created.id,
        ApplyChangesInput {
            canonical: None,
            revision_id: Some(draft.revision_id),
            base_state_hash: "hash-aplicado-v3".into(),
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(120),
            change_note: None,
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now,
    )
    .await;
    assert!(matches!(concurrent, Err(AppError::Conflict(_))));

    // 8. Confirm com transactionId errado -> 409; com certo -> aplicada!
    let bad_confirm = apply::confirm_transaction(&ctx, created.id, Uuid::new_v4(), now).await;
    assert!(matches!(bad_confirm, Err(AppError::Conflict(_))));

    let confirmed = apply::confirm_transaction(
        &ctx,
        created.id,
        applied.receipt.transaction_id,
        now + Duration::seconds(15),
    )
    .await
    .expect("confirm");
    assert!(confirmed.receipt.persisted_to_disk);
    assert!(confirmed.target.pending_tx.is_none());
    assert_eq!(confirmed.target.active_revision_id, Some(applied_rev_id));
    assert_eq!(
        confirmed.target.observed_state_hash.as_deref(),
        Some("hash-aplicado-v3")
    );

    // 9. Segundo apply (desabilitando ManagementGuard) + rollback sem restored_state_hash:
    //    deve preservar `observed_state_hash` e `management_guard_json` confirmados!
    fake.set_applied_hash("hash-aplicado-v4-revertido");
    fake.set_restored_hash(None);
    let mut disabled_guard_canonical = imported.canonical.clone();
    disabled_guard_canonical.management_guard.enabled = false;
    let applied2 = apply::apply_changes(
        &ctx,
        created.id,
        ApplyChangesInput {
            canonical: Some(disabled_guard_canonical.clone()),
            revision_id: None,
            base_state_hash: observed_hash.clone(),
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(60),
            change_note: Some("Teste rollback".into()),
            confirm_disable_guard_target_name: Some("Edge Debian 01".into()),
        },
        Some(admin.id),
        now + Duration::seconds(20),
    )
    .await
    .expect("apply 2");
    let applied2_rev_id = applied2.receipt.revision_id.expect("rev2 id");
    assert!(
        applied2.target.management_guard_enabled,
        "guard não deve mudar no banco antes da confirmação"
    );

    let rolled = apply::rollback_transaction(
        &ctx,
        created.id,
        applied2.receipt.transaction_id,
        now + Duration::seconds(25),
    )
    .await
    .expect("rollback");
    assert!(rolled.target.pending_tx.is_none());
    assert!(
        rolled.target.management_guard_enabled,
        "rollback deve preservar ManagementGuard anterior"
    );
    assert_eq!(
        rolled.target.observed_state_hash.as_deref(),
        Some("hash-aplicado-v3")
    );
    let rev2 = firewall_revisions::Entity::find_by_id(applied2_rev_id)
        .one(&ctx.db)
        .await
        .expect("db")
        .expect("rev");
    assert_eq!(rev2.status, "rolled_back");

    // 10. Reconciliação de transação expirada (> deadline + 10s) preserva guard e hash anteriores
    fake.set_applied_hash("hash-aplicado-v5-expirado");
    let applied3 = apply::apply_changes(
        &ctx,
        created.id,
        ApplyChangesInput {
            canonical: Some(disabled_guard_canonical),
            revision_id: None,
            base_state_hash: observed_hash.clone(),
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(30),
            change_note: Some("Teste expiração".into()),
            confirm_disable_guard_target_name: Some("Edge Debian 01".into()),
        },
        Some(admin.id),
        now + Duration::seconds(30),
    )
    .await
    .expect("apply 3");
    let applied3_rev_id = applied3.receipt.revision_id.expect("rev3 id");

    let reconciled = apply::reconcile_expired_transactions(&ctx, now + Duration::seconds(75))
        .await
        .expect("reconcile");
    assert_eq!(reconciled, 1);

    let rev3 = firewall_revisions::Entity::find_by_id(applied3_rev_id)
        .one(&ctx.db)
        .await
        .expect("db")
        .expect("rev3");
    assert_eq!(rev3.status, "rolled_back");
    let target_after = firewall_targets::Entity::find_by_id(created.id)
        .one(&ctx.db)
        .await
        .expect("db")
        .expect("target");
    assert!(target_after.pending_tx_id.is_none());
    // BOQ-03(c): reconciliação pós-timeout re-inspeciona o alvo e atualiza `observed_state_hash`
    // com o estado real restaurado no host (mantendo o `ManagementGuard` anterior intacto).
    assert_eq!(
        target_after.observed_state_hash.as_deref(),
        Some(observed_hash.as_str())
    );
    let persisted_guard: ManagementGuard =
        serde_json::from_value(target_after.management_guard_json).expect("guard json");
    assert!(
        persisted_guard.enabled,
        "timeout/reconciliação deve preservar ManagementGuard anterior"
    );
}

#[tokio::test]
async fn quick_blocks_anti_lockout_duplo_revogacao_e_expiracao() {
    let ctx = test_ctx().await;
    let admin = seed_user(&ctx, "admin-qb@test.local", "admin").await;
    let probe = seed_probe(&ctx, "debian-qb").await;
    let now = Utc.with_ymd_and_hms(2026, 12, 30, 14, 0, 0).unwrap();

    // Cadastra dispositivo associado ao alvo para testar proteção automática do IP do alvo
    let dev = devices::ActiveModel {
        name: Set("SRV-QB Host".into()),
        ip_address: Set(Some("10.8.0.5".into())),
        r#type: Set("server".into()),
        status: Set("online".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("device");

    let target = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "SRV-QB".into(),
            target_kind: TargetKind::LinuxAgent,
            driver_kind: DriverKind::DebianNftables,
            probe_id: Some(probe.id),
            device_id: Some(dev.id),
            site_id: None,
            coexistence_mode: None,
            management_guard: Some(ManagementGuard {
                enabled: true,
                preserve_ssh_ports: vec![22],
                preserve_management_cidrs: vec!["192.168.50.0/24".into()],
                preserve_agent_egress: true,
                preserve_established: true,
            }),
        },
        now,
    )
    .await
    .expect("target");

    let fake = FakeLinuxAgent::new("hash-qb");
    attach_fake_agent(&ctx, target.id, probe.id, fake.clone());

    let requester = Some("203.0.113.10".parse().unwrap());

    // Bloquear IP da própria sessão -> 422
    let err_self = quick_blocks::create_quick_block(
        &ctx,
        target.id,
        CreateQuickBlockInput {
            cidr: "203.0.113.10".into(),
            direction: QuickBlockDirection::Ingress,
            ttl_secs: Some(3600),
            reason: None,
            source_alert_id: None,
        },
        requester,
        Some(admin.id),
        now,
    )
    .await;
    assert!(matches!(err_self, Err(AppError::Validation(_))));

    // Bloquear faixa ManagementGuard -> 422
    let err_mgmt = quick_blocks::create_quick_block(
        &ctx,
        target.id,
        CreateQuickBlockInput {
            cidr: "192.168.50.20".into(),
            direction: QuickBlockDirection::Ingress,
            ttl_secs: Some(3600),
            reason: None,
            source_alert_id: None,
        },
        requester,
        Some(admin.id),
        now,
    )
    .await;
    assert!(matches!(err_mgmt, Err(AppError::Validation(_))));

    // Bloquear IP do próprio alvo/equipamento -> 422
    let err_target_ip = quick_blocks::create_quick_block(
        &ctx,
        target.id,
        CreateQuickBlockInput {
            cidr: "10.8.0.5".into(),
            direction: QuickBlockDirection::Ingress,
            ttl_secs: Some(3600),
            reason: None,
            source_alert_id: None,
        },
        requester,
        Some(admin.id),
        now,
    )
    .await;
    assert!(matches!(err_target_ip, Err(AppError::Validation(_))));

    // Bloquear loopback ou máscara ampla /8 -> 422
    for bad in ["127.0.0.1", "198.0.0.0/8"] {
        let err = quick_blocks::create_quick_block(
            &ctx,
            target.id,
            CreateQuickBlockInput {
                cidr: bad.into(),
                direction: QuickBlockDirection::Ingress,
                ttl_secs: Some(3600),
                reason: None,
                source_alert_id: None,
            },
            requester,
            Some(admin.id),
            now,
        )
        .await;
        assert!(
            matches!(err, Err(AppError::Validation(_))),
            "{bad} deve dar 422"
        );
    }

    // Bloquear atacante externo -> OK
    let block = quick_blocks::create_quick_block(
        &ctx,
        target.id,
        CreateQuickBlockInput {
            cidr: "198.51.100.42".into(),
            direction: QuickBlockDirection::Ingress,
            ttl_secs: Some(600),
            reason: Some("Port scan".into()),
            source_alert_id: None,
        },
        requester,
        Some(admin.id),
        now,
    )
    .await
    .expect("create quick block");
    assert_eq!(block.status, QuickBlockStatus::Active);
    assert_eq!(block.cidr, "198.51.100.42/32");
    assert!(fake
        .recorded_calls()
        .contains(&"quick_block:add".to_string()));

    // Duplicado ativo -> 409 Conflict
    let dup = quick_blocks::create_quick_block(
        &ctx,
        target.id,
        CreateQuickBlockInput {
            cidr: "198.51.100.42".into(),
            direction: QuickBlockDirection::Ingress,
            ttl_secs: Some(600),
            reason: None,
            source_alert_id: None,
        },
        requester,
        Some(admin.id),
        now,
    )
    .await;
    assert!(matches!(dup, Err(AppError::Conflict(_))));

    // Revogação -> quick_unblock + status revoked (2ª chamada idempotente sem sobrescrever revoked_at)
    let revoked = quick_blocks::revoke_quick_block(&ctx, target.id, block.id, Some(admin.id), now)
        .await
        .expect("revoke");
    assert_eq!(revoked.status, QuickBlockStatus::Revoked);
    assert_eq!(
        fake.recorded_calls()
            .iter()
            .filter(|c| c.as_str() == "quick_block:remove")
            .count(),
        1
    );
    let revoked_again = quick_blocks::revoke_quick_block(
        &ctx,
        target.id,
        block.id,
        Some(admin.id),
        now + Duration::seconds(30),
    )
    .await
    .expect("idempotent revoke");
    assert_eq!(revoked_again.revoked_at, revoked.revoked_at);
    assert_eq!(
        fake.recorded_calls()
            .iter()
            .filter(|c| c.as_str() == "quick_block:remove")
            .count(),
        1
    );

    // Novo bloqueio + expiração automática
    let block2 = quick_blocks::create_quick_block(
        &ctx,
        target.id,
        CreateQuickBlockInput {
            cidr: "198.51.100.99".into(),
            direction: QuickBlockDirection::Ingress,
            ttl_secs: Some(60),
            reason: None,
            source_alert_id: None,
        },
        requester,
        Some(admin.id),
        now,
    )
    .await
    .expect("block2");

    let expired = quick_blocks::expire_due_quick_blocks(&ctx, now + Duration::seconds(120))
        .await
        .expect("expire");
    assert_eq!(expired, 1);

    let row2 = firewall_quick_blocks::Entity::find_by_id(block2.id)
        .one(&ctx.db)
        .await
        .expect("db")
        .expect("row");
    assert_eq!(row2.status, "expired");
}

#[tokio::test]
async fn http_rbac_admin_only_operador_so_plan_e_auditoria_gravada() {
    let ctx = test_ctx().await;
    let probe = seed_probe(&ctx, "debian-http").await;
    let admin = seed_user(&ctx, "admin@test.local", "admin").await;
    let operator = seed_user(&ctx, "op@test.local", "operator").await;
    let viewer = seed_user(&ctx, "viewer@test.local", "viewer").await;

    let server = LiveTestServer::start(&ctx).await;
    let admin_hdr = HeaderValue::from_str(&admin.pid.to_string()).unwrap();
    let op_hdr = HeaderValue::from_str(&operator.pid.to_string()).unwrap();
    let viewer_hdr = HeaderValue::from_str(&viewer.pid.to_string()).unwrap();

    // 1. Sem cabeçalho de sessão -> 401 em mutação
    let unauth = server
        .client
        .post(server.url("/api/firewall/targets"))
        .json(&json!({
            "name": "Sem Sessao",
            "targetKind": "linux_agent",
            "driverKind": "debian_nftables",
            "probeId": probe.id
        }))
        .send()
        .await
        .expect("unauth");
    assert_eq!(unauth.status().as_u16(), 401);

    // 2. Presets (GET) acessível para viewer
    let presets_res = server
        .client
        .get(server.url("/api/firewall/presets"))
        .header(AUTHENTICATED_USER_HEADER, viewer_hdr.clone())
        .send()
        .await
        .expect("presets");
    assert_eq!(presets_res.status().as_u16(), 200);
    let presets_json: Vec<Value> = presets_res.json().await.expect("presets json");
    assert_eq!(presets_json.len(), 6);

    // 3. Viewer e Operator NÃO podem criar alvo (403)
    for hdr in [viewer_hdr.clone(), op_hdr.clone()] {
        let res = server
            .client
            .post(server.url("/api/firewall/targets"))
            .header(AUTHENTICATED_USER_HEADER, hdr)
            .json(&json!({
                "name": "Negado",
                "targetKind": "linux_agent",
                "driverKind": "debian_nftables",
                "probeId": probe.id
            }))
            .send()
            .await
            .expect("forbidden create");
        assert_eq!(res.status().as_u16(), 403);
    }

    // 4. Admin cria alvo (201) + grava auditoria
    let create_res = server
        .client
        .post(server.url("/api/firewall/targets"))
        .header(AUTHENTICATED_USER_HEADER, admin_hdr.clone())
        .json(&json!({
            "name": "HTTP Edge",
            "targetKind": "linux_agent",
            "driverKind": "debian_nftables",
            "probeId": probe.id
        }))
        .send()
        .await
        .expect("create target");
    assert_eq!(create_res.status().as_u16(), 201);
    let created: Value = create_res.json().await.expect("created json");
    let target_id = created["id"].as_i64().expect("target id");

    let fake = FakeLinuxAgent::new("hash-http");
    attach_fake_agent(&ctx, target_id, probe.id, fake.clone());

    // Admin salva rascunho
    let draft_res = server
        .client
        .post(server.url(&format!("/api/firewall/targets/{target_id}/draft")))
        .header(AUTHENTICATED_USER_HEADER, admin_hdr.clone())
        .json(&json!({
            "canonical": CanonicalRuleset::default(),
            "changeNote": "Base"
        }))
        .send()
        .await
        .expect("draft");
    assert_eq!(draft_res.status().as_u16(), 201);

    // 5. Viewer NÃO pode nem rodar /plan (403)
    let viewer_plan = server
        .client
        .post(server.url(&format!("/api/firewall/targets/{target_id}/plan")))
        .header(AUTHENTICATED_USER_HEADER, viewer_hdr.clone())
        .json(&json!({}))
        .send()
        .await
        .expect("viewer plan");
    assert_eq!(viewer_plan.status().as_u16(), 403);

    // 6. Operator PODE rodar /plan em modo simulação (200, simulationOnly=true, canApply=false)
    let op_plan = server
        .client
        .post(server.url(&format!("/api/firewall/targets/{target_id}/plan")))
        .header(AUTHENTICATED_USER_HEADER, op_hdr.clone())
        .json(&json!({}))
        .send()
        .await
        .expect("op plan");
    assert_eq!(op_plan.status().as_u16(), 200);
    let op_plan_json: Value = op_plan.json().await.expect("op plan json");
    assert_eq!(op_plan_json["simulationOnly"], Value::Bool(true));
    assert_eq!(op_plan_json["canApply"], Value::Bool(false));

    // 7. Operator NÃO pode rodar /apply nem /quick-blocks nem /geoip (403)
    let op_apply = server
        .client
        .post(server.url(&format!("/api/firewall/targets/{target_id}/apply")))
        .header(AUTHENTICATED_USER_HEADER, op_hdr.clone())
        .json(&json!({ "baseStateHash": "hash-http" }))
        .send()
        .await
        .expect("op apply");
    assert_eq!(op_apply.status().as_u16(), 403);

    let op_qb = server
        .client
        .post(server.url(&format!("/api/firewall/targets/{target_id}/quick-blocks")))
        .header(AUTHENTICATED_USER_HEADER, op_hdr.clone())
        .json(&json!({ "cidr": "198.51.100.7", "ttlSecs": 300 }))
        .send()
        .await
        .expect("op qb");
    assert_eq!(op_qb.status().as_u16(), 403);

    let op_geoip = server
        .client
        .put(server.url("/api/firewall/geoip"))
        .header(AUTHENTICATED_USER_HEADER, op_hdr.clone())
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .expect("op geoip");
    assert_eq!(op_geoip.status().as_u16(), 403);

    // 8. Admin bloqueando o próprio IP (CLIENT_IP_HEADER + CLIENT_EDGE_HEADER) recebe HTTP 422
    let self_qb = server
        .client
        .post(server.url(&format!("/api/firewall/targets/{target_id}/quick-blocks")))
        .header(AUTHENTICATED_USER_HEADER, admin_hdr.clone())
        .header(CLIENT_EDGE_HEADER, HeaderValue::from_static("internal"))
        .header(CLIENT_IP_HEADER, HeaderValue::from_static("203.0.113.55"))
        .json(&json!({ "cidr": "203.0.113.55", "ttlSecs": 300 }))
        .send()
        .await
        .expect("self qb");
    assert_eq!(self_qb.status().as_u16(), 422);

    // 9. Admin bloqueando atacante externo recebe 201 + registra audit_logs
    let ok_qb = server
        .client
        .post(server.url(&format!("/api/firewall/targets/{target_id}/quick-blocks")))
        .header(AUTHENTICATED_USER_HEADER, admin_hdr.clone())
        .header(CLIENT_EDGE_HEADER, HeaderValue::from_static("internal"))
        .header(CLIENT_IP_HEADER, HeaderValue::from_static("203.0.113.55"))
        .json(&json!({
            "cidr": "198.51.100.77",
            "ttlSecs": 600,
            "reason": "Ataque HTTP"
        }))
        .send()
        .await
        .expect("ok qb");
    assert_eq!(ok_qb.status().as_u16(), 201);

    // 10. Atualiza alvo testando guarda ManagementGuard via PUT
    let bad_update = targets::update_target(
        &ctx,
        target_id,
        UpdateTargetInput {
            name: None,
            enabled: None,
            coexistence_mode: None,
            management_guard: Some(ManagementGuard {
                enabled: false,
                ..Default::default()
            }),
            confirm_disable_guard_target_name: None,
        },
        Utc::now(),
    )
    .await;
    assert!(matches!(bad_update, Err(AppError::Validation(_))));

    // Confirma trilha de auditoria gravada no banco
    let logs = audit_logs::Entity::find()
        .filter(audit_logs::Column::ResourceType.is_in([
            "firewall_target",
            "firewall_revision",
            "firewall_quick_block",
        ]))
        .all(&ctx.db)
        .await
        .expect("audit logs");
    assert!(
        logs.len() >= 3,
        "esperava >= 3 registros de auditoria (target, draft, quick_block), obteve {}",
        logs.len()
    );
}

#[tokio::test]
async fn ai_tool_quick_block_respeita_anti_lockout_e_auditoria() {
    let ctx = test_ctx().await;
    let admin = seed_user(&ctx, "admin-ai-qb@test.local", "admin").await;
    let probe = seed_probe(&ctx, "debian-ai").await;
    let now = Utc::now();

    let target = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "AI-Edge".into(),
            target_kind: TargetKind::LinuxAgent,
            driver_kind: DriverKind::DebianNftables,
            probe_id: Some(probe.id),
            device_id: None,
            site_id: None,
            coexistence_mode: None,
            management_guard: Some(ManagementGuard::default()),
        },
        now,
    )
    .await
    .expect("target");
    attach_fake_agent(&ctx, target.id, probe.id, FakeLinuxAgent::new("hash-ai"));

    let tool = ApplyFirewallQuickBlockTool;
    let admin_actor = AuditActor {
        user_id: Some(admin.id),
        ip: None,
        user_agent: None,
    };

    // Loopback bloqueado pela trava anti-lockout (volta como erro legível para a IA)
    let rejected = run_handler(
        &tool,
        &ctx,
        &ToolArgs::from_value(json!({
            "target_id": target.id,
            "cidr": "127.0.0.1",
            "ttl_secs": 300
        }))
        .with_actor(admin_actor.clone()),
    )
    .await
    .expect("tool call");
    assert!(rejected.data.get("error").is_some());

    // IP da própria sessão no AuditActor também é recusado pela trava anti-lockout
    let actor_with_ip = AuditActor {
        user_id: Some(admin.id),
        ip: Some("203.0.113.55".into()),
        user_agent: None,
    };
    let rejected_self = run_handler(
        &tool,
        &ctx,
        &ToolArgs::from_value(json!({
            "target_id": target.id,
            "cidr": "203.0.113.55",
            "ttl_secs": 300
        }))
        .with_actor(actor_with_ip),
    )
    .await
    .expect("tool self call");
    assert!(
        rejected_self.data.get("error").is_some(),
        "IA não pode bloquear o IP da sessão atual do operador"
    );

    // IP externo válido aplica bloqueio e grava auditoria
    let ok = run_handler(
        &tool,
        &ctx,
        &ToolArgs::from_value(json!({
            "target_id": target.id,
            "cidr": "198.51.100.88",
            "ttl_secs": 999999,
            "reason": "Brute force SSH"
        }))
        .with_actor(admin_actor),
    )
    .await
    .expect("tool ok");
    assert_eq!(ok.data["ok"], Value::Bool(true));

    let blocks = quick_blocks::list_quick_blocks(&ctx.db, target.id)
        .await
        .expect("blocks");
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].cidr, "198.51.100.88/32");
}

#[derive(Default)]
struct RecordingCentral {
    closed_scopes: Mutex<Vec<String>>,
}

#[async_trait]
impl CentralServices for RecordingCentral {
    async fn evaluate_alert(
        &self,
        _ctx: &AppContext,
        _context: &AlertEvaluationContext,
    ) -> AppResult<()> {
        Ok(())
    }

    async fn close_alert_scope(
        &self,
        _ctx: &AppContext,
        scope_key: &str,
        _reason: &str,
    ) -> AppResult<usize> {
        self.closed_scopes
            .lock()
            .expect("lock")
            .push(scope_key.to_owned());
        Ok(1)
    }

    async fn ensure_firewall_alert_defaults(
        &self,
        _db: &sea_orm::DatabaseConnection,
    ) -> AppResult<()> {
        Ok(())
    }

    async fn notify(&self, _ctx: &AppContext, _message: &NotificationMessage) {}
}

#[tokio::test]
async fn f05_f06_fecha_alerta_drift_com_scope_state_e_sincroniza_traffic_memory() {
    let ctx = test_ctx().await;
    let central = Arc::new(RecordingCentral::default());
    Central::install(&ctx, central.clone());
    let traffic = FirewallTrafficService::new();
    FirewallTrafficService::install(&ctx, traffic.clone());

    let admin = seed_user(&ctx, "admin-sync@test.local", "admin").await;
    let probe = seed_probe(&ctx, "debian-sync").await;
    let dev = devices::ActiveModel {
        name: Set("Edge Sync Host".into()),
        ip_address: Set(Some("10.20.30.40".into())),
        r#type: Set("server".into()),
        status: Set("online".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("device");
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 1, 0, 0).unwrap();

    // 1. create_target popula FirewallTrafficMemory imediatamente
    let created = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "Edge Sync".into(),
            target_kind: TargetKind::LinuxAgent,
            driver_kind: DriverKind::DebianNftables,
            probe_id: Some(probe.id),
            device_id: Some(dev.id),
            site_id: None,
            coexistence_mode: None,
            management_guard: Some(ManagementGuard::default()),
        },
        now,
    )
    .await
    .expect("create target");

    let dev_ip: std::net::IpAddr = "10.20.30.40".parse().unwrap();
    assert_eq!(traffic.memory.target_for_probe(probe.id), Some(created.id));
    assert_eq!(traffic.memory.target_for_device(dev.id), Some(created.id));
    assert_eq!(
        traffic.memory.target_for_exporter_ip(dev_ip),
        Some(created.id)
    );

    // 2. update_target(enabled=false) remove da FirewallTrafficMemory; reativar restaura
    targets::update_target(
        &ctx,
        created.id,
        UpdateTargetInput {
            name: None,
            enabled: Some(false),
            coexistence_mode: None,
            management_guard: None,
            confirm_disable_guard_target_name: None,
        },
        now,
    )
    .await
    .expect("disable target");
    assert_eq!(traffic.memory.target_for_probe(probe.id), None);
    assert_eq!(traffic.memory.target_for_exporter_ip(dev_ip), None);

    targets::update_target(
        &ctx,
        created.id,
        UpdateTargetInput {
            name: Some("Edge Sync Renamed".into()),
            enabled: Some(true),
            coexistence_mode: None,
            management_guard: None,
            confirm_disable_guard_target_name: None,
        },
        now,
    )
    .await
    .expect("re-enable target");
    assert_eq!(traffic.memory.target_for_probe(probe.id), Some(created.id));
    assert_eq!(
        traffic.memory.target_for_exporter_ip(dev_ip),
        Some(created.id)
    );

    // 3. apply + confirm fecha alerta de drift no escopo exato `firewall:config_drift:{id}:state`
    let fake = FakeLinuxAgent::new("hash-sync-1");
    attach_fake_agent(&ctx, created.id, probe.id, fake);
    let draft = revisions::save_draft(
        &ctx.db,
        created.id,
        SaveDraftInput {
            canonical: Some(CanonicalRuleset::default()),
            from_revision_id: None,
            change_note: Some("Inicial".into()),
        },
        Some(admin.id),
        now,
    )
    .await
    .expect("draft");

    let applied = apply::apply_changes(
        &ctx,
        created.id,
        ApplyChangesInput {
            canonical: None,
            revision_id: Some(draft.revision_id),
            base_state_hash: String::new(),
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(60),
            change_note: None,
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now,
    )
    .await
    .expect("apply");

    apply::confirm_transaction(
        &ctx,
        created.id,
        applied.receipt.transaction_id,
        now + Duration::seconds(5),
    )
    .await
    .expect("confirm");

    let expected_scope = format!("firewall:config_drift:{}:state", created.id);
    assert_eq!(
        central.closed_scopes.lock().expect("lock").as_slice(),
        std::slice::from_ref(&expected_scope)
    );

    // 4. delete_target limpa FirewallTrafficMemory e fecha o mesmo escopo `:state`
    targets::delete_target(&ctx, created.id, now + Duration::seconds(10))
        .await
        .expect("delete target");
    assert_eq!(traffic.memory.target_for_probe(probe.id), None);
    assert_eq!(traffic.memory.target_for_device(dev.id), None);
    assert_eq!(traffic.memory.target_for_exporter_ip(dev_ip), None);
    assert_eq!(
        central.closed_scopes.lock().expect("lock").as_slice(),
        &[expected_scope.clone(), expected_scope]
    );
}

#[tokio::test]
async fn boq01_boq04_boq05_regressao_drift_hash_source_alert_e_probe_sem_nft() {
    let ctx = test_ctx().await;
    let admin = seed_user(&ctx, "admin-boq@test.local", "admin").await;
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 2, 0, 0).unwrap();

    // Dispositivo central do sistema (system_key = "netmonitor") + dispositivo do probe
    let _central_dev = devices::ActiveModel {
        name: Set("Central NetMonitor".into()),
        ip_address: Set(Some("10.99.0.1".into())),
        system_key: Set(Some("netmonitor".into())),
        r#type: Set("server".into()),
        status: Set("online".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("central dev");

    let probe_dev = devices::ActiveModel {
        name: Set("Agente Host".into()),
        ip_address: Set(Some("10.99.0.50".into())),
        r#type: Set("server".into()),
        status: Set("online".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("probe dev");

    let probe = probes::ActiveModel {
        name: Set("debian-boq".into()),
        token_hash: Set("hash-debian-boq".into()),
        status: Set("online".into()),
        device_id: Set(Some(probe_dev.id)),
        configuration: Set(Some(json!({ "role": "agent" }))),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("probe");

    // Cria alvo sem passar device_id explícito (herda do probe + protege central)
    let target = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "BOQ Edge".into(),
            target_kind: TargetKind::LinuxAgent,
            driver_kind: DriverKind::DebianNftables,
            probe_id: Some(probe.id),
            device_id: None,
            site_id: None,
            coexistence_mode: None,
            management_guard: Some(ManagementGuard::default()),
        },
        now,
    )
    .await
    .expect("target");

    let fake = FakeLinuxAgent::new("hash-boq-init");
    attach_fake_agent(&ctx, target.id, probe.id, fake.clone());

    // BOQ-01: inspect → apply → confirm com o mesmo state_hash do driver → novo inspect NÃO acusa drift!
    let first_inspect =
        targets::inspect_target(&ctx, target.id, DeviceSshMode::Interactive, true, now)
            .await
            .expect("first inspect");
    let live_hash = first_inspect.observed.state_hash.clone();
    fake.set_applied_hash(&live_hash);

    let draft = revisions::save_draft(
        &ctx.db,
        target.id,
        SaveDraftInput {
            canonical: Some(CanonicalRuleset::default()),
            from_revision_id: None,
            change_note: Some("BOQ-01".into()),
        },
        Some(admin.id),
        now,
    )
    .await
    .expect("draft");

    let applied = apply::apply_changes(
        &ctx,
        target.id,
        ApplyChangesInput {
            canonical: None,
            revision_id: Some(draft.revision_id),
            base_state_hash: live_hash.clone(),
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(60),
            change_note: None,
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now,
    )
    .await
    .expect("apply");

    apply::confirm_transaction(&ctx, target.id, applied.receipt.transaction_id, now)
        .await
        .expect("confirm");

    let post_inspect = targets::inspect_target(
        &ctx,
        target.id,
        DeviceSshMode::Interactive,
        true,
        now + Duration::seconds(5),
    )
    .await
    .expect("post inspect");
    let post_row = firewall_targets::Entity::find_by_id(target.id)
        .one(&ctx.db)
        .await
        .expect("db")
        .expect("target row");
    assert_eq!(
        post_row.drift_status, "synced",
        "inspect pós-apply com o mesmo state_hash do driver não pode gerar falso drift"
    );
    assert!(!post_inspect.observed.drift_diff.has_drift);

    // BOQ-05: parse_linux_probe_report sem `firewallBackendVersion` reporta `ready == false` e `nft_missing`
    struct NoNftAgent;
    #[async_trait]
    impl FirewallAgentCaller for NoNftAgent {
        async fn call(&self, _call: FirewallCall, _timeout_ms: u64) -> AppResult<Value> {
            Ok(serde_json::to_value(TargetEnvironmentMeta {
                target_id: 99,
                target_name: "no-nft".into(),
                firewall_backend_version: None,
                has_cap_net_admin: true,
                isolated_netns: false,
                ..Default::default()
            })
            .unwrap())
        }
    }
    TestHandleOverride::install(
        &ctx,
        TestHandleOverride::new(move |t| {
            (t.id == target.id).then(|| TargetHandle {
                target_id: t.id,
                target_kind: TargetKind::LinuxAgent,
                driver_kind: DriverKind::DebianNftables,
                probe_id: t.probe_id,
                device_id: None,
                ssh: None,
                agent: Some(Arc::new(NoNftAgent)),
            })
        }),
    );
    let no_nft_probe = targets::probe_target(&ctx, target.id, now)
        .await
        .expect("probe no nft");
    assert!(!no_nft_probe.ready);
    assert!(no_nft_probe
        .diagnostics
        .contains(&"nft_missing".to_string()));
    // Restaura dublê principal para as validações seguintes
    attach_fake_agent(&ctx, target.id, probe.id, fake);

    // BOQ-04(c): protege IP do dispositivo do sistema (central) e do probe
    for protected_ip in ["10.99.0.1", "10.99.0.50"] {
        let err = quick_blocks::create_quick_block(
            &ctx,
            target.id,
            CreateQuickBlockInput {
                cidr: protected_ip.into(),
                direction: QuickBlockDirection::Ingress,
                ttl_secs: Some(300),
                reason: None,
                source_alert_id: None,
            },
            None,
            Some(admin.id),
            now,
        )
        .await;
        assert!(
            matches!(err, Err(AppError::Validation(_))),
            "{protected_ip} deve ser protegido pela trava anti-lockout"
        );
    }

    // BOQ-04(d): source_alert_id inexistente retorna 404 NotFound (não 500 FK)
    let bad_alert = quick_blocks::create_quick_block(
        &ctx,
        target.id,
        CreateQuickBlockInput {
            cidr: "198.51.100.200".into(),
            direction: QuickBlockDirection::Ingress,
            ttl_secs: Some(300),
            reason: None,
            source_alert_id: Some(999_999),
        },
        None,
        Some(admin.id),
        now,
    )
    .await;
    assert!(matches!(bad_alert, Err(AppError::NotFound(_))));
}

#[tokio::test]
async fn boq02_plan_propaga_geoip_por_pais_e_observed_cache() {
    use crate::model::{
        AddressEntry, AddressMatch, AddressMatchKind, FirewallRule, IpFamily, LogOptions,
        RuleAction, RuleDirection, RuleOrigin, ServiceMatch,
    };

    let ctx = test_ctx().await;
    let fw_memory = crate::memory::FirewallMemory::new();
    crate::memory::FirewallMemory::install(&ctx, fw_memory.clone());
    let traffic = FirewallTrafficService::new();
    traffic
        .geoip
        .load_csv_bytes(Some(b"200.160.0.0,200.160.0.255,BR\n"), None)
        .expect("load geoip csv");
    traffic.geoip.set_enabled_in_memory(true);
    FirewallTrafficService::install(&ctx, traffic);

    let probe = seed_probe(&ctx, "debian-geo").await;
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 2, 30, 0).unwrap();

    let target = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "Geo Edge".into(),
            target_kind: TargetKind::LinuxAgent,
            driver_kind: DriverKind::DebianNftables,
            probe_id: Some(probe.id),
            device_id: None,
            site_id: None,
            coexistence_mode: None,
            management_guard: Some(ManagementGuard::default()),
        },
        now,
    )
    .await
    .expect("target");
    attach_fake_agent(&ctx, target.id, probe.id, FakeLinuxAgent::new("hash-geo"));

    let mut canonical = CanonicalRuleset::default();
    canonical.rules.push(FirewallRule {
        id: Uuid::from_u128(0xABCD_0001_0000_4000_8000_0000_0000_0001),
        name: "Permitir Brasil".into(),
        description: None,
        enabled: true,
        priority: 100,
        direction: RuleDirection::Input,
        family: IpFamily::Ipv4,
        src_zone: None,
        dest_zone: None,
        src: AddressMatch {
            match_kind: AddressMatchKind::Inline {
                entries: vec![AddressEntry::Country { code: "BR".into() }],
            },
            negate: false,
        },
        dest: AddressMatch::default(),
        service: ServiceMatch::default(),
        action: RuleAction::Accept,
        rate_limit: None,
        log: LogOptions::default(),
        schedule: None,
        expires_at: None,
        origin: RuleOrigin::Manual,
        counter_enabled: true,
    });

    let planned = plan::plan_changes(
        &ctx,
        target.id,
        PlanChangesInput {
            canonical: Some(canonical),
            revision_id: None,
            simulation_only: false,
            skip_remote_dry_run: false,
        },
        true,
        now,
    )
    .await
    .expect("plan with geoip country");

    assert!(
        !planned.plan.has_blockers(),
        "regra por país com GeoIP carregado não deve gerar blocker: {:?}",
        planned.plan.blockers
    );
    assert!(
        planned.plan.rendered_artifacts[0]
            .content
            .contains("200.160.0.0/24"),
        "artefato nft deve conter o prefixo resolvido do país BR"
    );
    assert!(
        plan::get_cached_observed_snapshot(&ctx, target.id).is_some(),
        "plan remoto deve hidratar o cache de ObservedState/TargetEnvironmentMeta"
    );

    // ADR 028: `FirewallMemory::reset()` deve invalidar `ObservedSnapshotCache`
    netmonitor_core::memory::IdKeyedMemory::reset(&fw_memory);
    assert!(
        plan::get_cached_observed_snapshot(&ctx, target.id).is_none(),
        "FirewallMemory::reset() deve limpar ObservedSnapshotCache (ADR 028)"
    );
}
