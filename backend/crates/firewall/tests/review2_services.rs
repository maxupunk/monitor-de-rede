//! Testes independentes da revisão 2 (`@rev-servicos`) cobrindo bugs reais em
//! `services/**`, `controllers/**`, `views/**` e `ai/**`.
//!
//! Cada teste afirma o comportamento CORRETO esperado: falha enquanto o bug
//! existir e passa após a correção de `@fix-central`.

use std::sync::{Arc, Mutex};

use agent_protocol::firewall::FirewallCall;
use async_trait::async_trait;
use chrono::{Duration, TimeZone, Utc};
use loco_rs::app::AppContext;
use netmonitor_core::{
    ai::{args::ToolArgs, tools::run_handler},
    audit::AuditActor,
    devices::access::DeviceSshMode,
    events::EventBus,
    migrations::MigratorTrait,
    models::_entities::{devices, probes, users},
    shared::errors::{AppError, AppResult},
};
use netmonitor_firewall::{
    ai::ApplyFirewallQuickBlockTool,
    detection::suppressions_service::{self, CreateSuppressionInput},
    driver::{FirewallAgentCaller, SshExecOutput, SshExecutor, TargetHandle},
    entities::{firewall_quick_blocks, firewall_revisions, firewall_targets},
    model::{CanonicalRuleset, DriverKind, ManagementGuard, QuickBlockDirection, TargetKind},
    services::{apply, plan, quick_blocks, revisions, sse, targets, transport::TestHandleOverride},
    views::{
        ApplyChangesInput, CreateQuickBlockInput, CreateTargetInput, PlanChangesInput,
        SaveDraftInput,
    },
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectOptions, ConnectionTrait, Database, DatabaseBackend,
    EntityTrait, QueryFilter, Set, Statement,
};
use serde_json::{json, Value};
use tokio::sync::Notify;
use uuid::Uuid;

netmonitor_core::area_test_migrator!(Review2Migrator, netmonitor_firewall::migrations::migrations);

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
    .expect("pragma foreign_keys");
    Review2Migrator::up(&db, None).await.expect("migrations up");

    let mut ctx = loco_rs::tests_cfg::app::get_app_context().await;
    ctx.db = db;
    ctx.shared_store.insert(EventBus::create());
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

async fn seed_device(ctx: &AppContext, name: &str, ip: &str) -> devices::Model {
    devices::ActiveModel {
        name: Set(name.into()),
        ip_address: Set(Some(ip.into())),
        r#type: Set("router".into()),
        status: Set("online".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("seed device")
}

async fn seed_user(ctx: &AppContext, email: &str, role: &str, active: bool) -> users::Model {
    let pid = Uuid::new_v4();
    users::ActiveModel {
        pid: Set(pid),
        email: Set(email.into()),
        password: Set("hashed".into()),
        api_key: Set(format!("key-{pid}")),
        name: Set(format!("User {role}")),
        role: Set(role.into()),
        active: Set(active),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("seed user")
}

fn nft_ruleset_json(extra_dport: Option<u16>) -> String {
    let mut entries = vec![
        json!({ "metainfo": { "version": "1.0.9", "json_schema_version": 1 } }),
        json!({ "table": { "family": "inet", "name": "netmonitor_fw", "handle": 1 } }),
        json!({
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
        }),
    ];
    if let Some(port) = extra_dport {
        entries.push(json!({
            "rule": {
                "family": "inet",
                "table": "netmonitor_fw",
                "chain": "nm_input",
                "handle": 10,
                "expr": [
                    { "match": { "op": "==", "left": { "payload": { "protocol": "tcp", "field": "dport" } }, "right": port } },
                    { "accept": null }
                ]
            }
        }));
    }
    json!({ "nftables": entries }).to_string()
}

struct ControllableLinuxAgent {
    calls: Mutex<Vec<String>>,
    inspect_port: Mutex<Option<u16>>,
    applied_hash: Mutex<String>,
    restored_hash: Mutex<Option<String>>,
    last_apply_base_hash: Mutex<Option<String>>,
    apply_entered: Option<Arc<Notify>>,
    apply_release: Option<Arc<Notify>>,
}

impl ControllableLinuxAgent {
    fn new(applied_hash: &str) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            inspect_port: Mutex::new(None),
            applied_hash: Mutex::new(applied_hash.to_owned()),
            restored_hash: Mutex::new(None),
            last_apply_base_hash: Mutex::new(None),
            apply_entered: None,
            apply_release: None,
        })
    }

    fn with_apply_gate(
        applied_hash: &str,
        apply_entered: Arc<Notify>,
        apply_release: Arc<Notify>,
    ) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            inspect_port: Mutex::new(None),
            applied_hash: Mutex::new(applied_hash.to_owned()),
            restored_hash: Mutex::new(None),
            last_apply_base_hash: Mutex::new(None),
            apply_entered: Some(apply_entered),
            apply_release: Some(apply_release),
        })
    }

    fn set_inspect_port(&self, port: Option<u16>) {
        *self.inspect_port.lock().expect("lock") = port;
    }

    fn set_applied_hash(&self, hash: &str) {
        *self.applied_hash.lock().expect("lock") = hash.to_owned();
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("lock").clone()
    }

    fn last_apply_base_hash(&self) -> Option<String> {
        self.last_apply_base_hash.lock().expect("lock").clone()
    }
}

#[async_trait]
impl FirewallAgentCaller for ControllableLinuxAgent {
    async fn call(&self, call: FirewallCall, _timeout_ms: u64) -> AppResult<Value> {
        let tag = match &call {
            FirewallCall::ProbeEnvironment => "probe",
            FirewallCall::Inspect => "inspect",
            FirewallCall::ReadCounters => "read_counters",
            FirewallCall::DryRun { .. } => "dry_run",
            FirewallCall::Apply { .. } => "apply",
            FirewallCall::Confirm { .. } => "confirm",
            FirewallCall::Rollback { .. } => "rollback",
            FirewallCall::QuickBlock { .. } => "quick_block",
        };
        self.calls.lock().expect("lock").push(tag.to_owned());

        match call {
            FirewallCall::Inspect => {
                let port = *self.inspect_port.lock().expect("lock");
                Ok(json!({
                    "rulesetJson": nft_ruleset_json(port),
                    "environment": {
                        "targetId": 1,
                        "targetName": "srv-rev2",
                        "interfaces": ["eth0"],
                        "hasCapNetAdmin": true,
                        "ipv6Enabled": true
                    }
                }))
            }
            FirewallCall::DryRun { .. } => Ok(json!({ "ok": true })),
            FirewallCall::Apply {
                transaction_id,
                base_hash,
                confirm_timeout_secs,
                ..
            } => {
                *self.last_apply_base_hash.lock().expect("lock") = Some(base_hash);
                if let (Some(entered), Some(release)) = (&self.apply_entered, &self.apply_release) {
                    entered.notify_one();
                    release.notified().await;
                }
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
            _ => Ok(json!({ "ok": true })),
        }
    }
}

fn attach_agent(
    ctx: &AppContext,
    target_id: i64,
    probe_id: i64,
    agent: Arc<ControllableLinuxAgent>,
) {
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

struct OpenwrtStubSsh;

#[async_trait]
impl SshExecutor for OpenwrtStubSsh {
    async fn exec(&self, command: &str, _timeout_ms: u64) -> AppResult<SshExecOutput> {
        let uci_fw = "firewall.cfg01=defaults\nfirewall.cfg01.input='REJECT'\nfirewall.cfg01.output='ACCEPT'\nfirewall.cfg01.forward='REJECT'\n";
        let stdout = if command.contains("===RELEASE===") {
            format!(
                "===RELEASE===\nDISTRIB_RELEASE='24.10.8'\n===FW4===\n/sbin/fw4\n/usr/sbin/nft\n/bin/ubus\n===UCI_CHANGES===\n===UCI_FIREWALL===\n{uci_fw}===UCI_NETWORK===\n===NET_DUMP===\n{{\"interface\":[]}}\n===NFT_FW4===\n{{\"nftables\":[]}}\n===PENDING_TX===\n"
            )
        } else if command.contains("===FILE_HASH===") {
            format!("===UCI_CHANGES===\n===FILE_HASH===\ndeadbeef\n===UCI_FIREWALL===\n{uci_fw}")
        } else {
            "Ruleset passes nftables check.\n".to_owned()
        };
        Ok(SshExecOutput {
            stdout,
            stderr: String::new(),
            exit_code: Some(0),
        })
    }
}

#[tokio::test]
async fn rev2_srv_01_ai_quick_block_enforces_admin_only() {
    let ctx = test_ctx().await;
    let probe = seed_probe(&ctx, "debian-ai-rbac").await;
    let admin = seed_user(&ctx, "admin@rev2.local", "admin", true).await;
    let inactive_admin = seed_user(&ctx, "inactive@rev2.local", "admin", false).await;
    let operator = seed_user(&ctx, "op@rev2.local", "operator", true).await;
    let viewer = seed_user(&ctx, "viewer@rev2.local", "viewer", true).await;
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 10, 0, 0).unwrap();

    let target = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "AI RBAC Edge".into(),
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
    .expect("create target");

    let agent = ControllableLinuxAgent::new("hash-rbac");
    attach_agent(&ctx, target.id, probe.id, agent.clone());

    let tool = ApplyFirewallQuickBlockTool;
    let args_val = json!({
        "target_id": target.id,
        "cidr": "198.51.100.77",
        "ttl_secs": 300,
        "reason": "Tentativa sem privilegio"
    });

    for (label, actor) in [
        (
            "operator",
            AuditActor {
                user_id: Some(operator.id),
                ip: None,
                user_agent: None,
            },
        ),
        (
            "viewer",
            AuditActor {
                user_id: Some(viewer.id),
                ip: None,
                user_agent: None,
            },
        ),
        (
            "inactive_admin",
            AuditActor {
                user_id: Some(inactive_admin.id),
                ip: None,
                user_agent: None,
            },
        ),
        ("anonymous", AuditActor::default()),
    ] {
        let res = run_handler(
            &tool,
            &ctx,
            &ToolArgs::from_value(args_val.clone()).with_actor(actor),
        )
        .await;
        let denied = match res {
            Err(AppError::Forbidden(_)) => true,
            Ok(out) => out.data.get("error").is_some() && out.data.get("ok").is_none(),
            Err(_) => false,
        };
        assert!(
            denied,
            "apply_firewall_quick_block nao pode permitir execucao por {label}"
        );
    }

    assert!(
        quick_blocks::list_quick_blocks(&ctx.db, target.id)
            .await
            .expect("list")
            .is_empty(),
        "nenhum quick-block deve ser criado por chamador nao-admin"
    );
    assert!(
        agent.calls().is_empty(),
        "agente nao pode ser chamado por chamador nao-admin"
    );

    // Admin ativo deve conseguir executar normalmente
    let ok = run_handler(
        &tool,
        &ctx,
        &ToolArgs::from_value(args_val).with_actor(AuditActor {
            user_id: Some(admin.id),
            ip: None,
            user_agent: None,
        }),
    )
    .await
    .expect("admin ok");
    assert_eq!(ok.data["ok"], Value::Bool(true));
}

#[tokio::test]
async fn rev2_srv_02_plan_then_apply_fresh_target_and_initial_sentinel() {
    let ctx = test_ctx().await;
    let admin = seed_user(&ctx, "admin2@rev2.local", "admin", true).await;
    let probe1 = seed_probe(&ctx, "debian-fresh-1").await;
    let probe2 = seed_probe(&ctx, "debian-fresh-2").await;
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 10, 10, 0).unwrap();

    // Caso A: alvo recem-criado (observed_state_hash == None) -> save_draft -> plan -> apply
    let t1 = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "Fresh Plan Target".into(),
            target_kind: TargetKind::LinuxAgent,
            driver_kind: DriverKind::DebianNftables,
            probe_id: Some(probe1.id),
            device_id: None,
            site_id: None,
            coexistence_mode: None,
            management_guard: Some(ManagementGuard::default()),
        },
        now,
    )
    .await
    .expect("t1");
    let agent1 = ControllableLinuxAgent::new("hash-applied-1");
    attach_agent(&ctx, t1.id, probe1.id, agent1.clone());

    let draft1 = revisions::save_draft(
        &ctx.db,
        t1.id,
        SaveDraftInput {
            canonical: Some(CanonicalRuleset::default()),
            from_revision_id: None,
            change_note: Some("Inicial".into()),
        },
        Some(admin.id),
        now,
    )
    .await
    .expect("draft1");

    let planned = plan::plan_changes(
        &ctx,
        t1.id,
        PlanChangesInput {
            canonical: None,
            revision_id: Some(draft1.revision_id),
            simulation_only: false,
            skip_remote_dry_run: false,
        },
        true,
        now,
    )
    .await
    .expect("plan");
    assert!(planned.can_apply, "plano em alvo novo deve liberar apply");
    assert!(
        !planned.plan.base_state_hash.is_empty(),
        "plano remoto traz o stateHash vivo"
    );

    let applied = apply::apply_changes(
        &ctx,
        t1.id,
        ApplyChangesInput {
            canonical: None,
            revision_id: Some(draft1.revision_id),
            base_state_hash: planned.plan.base_state_hash.clone(),
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(60),
            change_note: None,
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now,
    )
    .await;
    assert!(
        applied.is_ok(),
        "apply usando baseStateHash devolvido por /plan nao pode falhar com 409: {applied:?}"
    );

    // Caso B: alvo novo aplicando com sentinela "initial" nao pode enviar literal "initial" ao agente
    let t2 = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "Initial Sentinel Target".into(),
            target_kind: TargetKind::LinuxAgent,
            driver_kind: DriverKind::DebianNftables,
            probe_id: Some(probe2.id),
            device_id: None,
            site_id: None,
            coexistence_mode: None,
            management_guard: Some(ManagementGuard::default()),
        },
        now,
    )
    .await
    .expect("t2");
    let agent2 = ControllableLinuxAgent::new("hash-applied-2");
    attach_agent(&ctx, t2.id, probe2.id, agent2.clone());

    let applied2 = apply::apply_changes(
        &ctx,
        t2.id,
        ApplyChangesInput {
            canonical: Some(CanonicalRuleset::default()),
            revision_id: None,
            base_state_hash: "initial".into(),
            mode: Some("immediate".into()),
            confirm_timeout_secs: None,
            change_note: None,
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now,
    )
    .await
    .expect("apply initial");
    assert_eq!(applied2.target.id, t2.id);
    assert_ne!(
        agent2.last_apply_base_hash().as_deref(),
        Some("initial"),
        "sentinela literal \"initial\" nao pode ser enviado como base_hash ao agente/driver"
    );

    // Caso C: alvo inspecionado cujo ruleset vivo mudou externamente antes do apply
    // deve recusar com 409 Conflict ANTES de rodar dry_run ou inserir revisao
    let probe3 = seed_probe(&ctx, "debian-drift-3").await;
    let t3 = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "Live Drift Target".into(),
            target_kind: TargetKind::LinuxAgent,
            driver_kind: DriverKind::DebianNftables,
            probe_id: Some(probe3.id),
            device_id: None,
            site_id: None,
            coexistence_mode: None,
            management_guard: Some(ManagementGuard::default()),
        },
        now,
    )
    .await
    .expect("t3");
    let agent3 = ControllableLinuxAgent::new("hash-3");
    attach_agent(&ctx, t3.id, probe3.id, agent3.clone());
    let inspected3 = targets::inspect_target(&ctx, t3.id, DeviceSshMode::Interactive, true, now)
        .await
        .expect("inspect t3");
    let old_hash = inspected3.observed.state_hash;

    // Simula alteracao externa no host (nova regra TCP 9999 fora do NetMonitor)
    agent3.set_inspect_port(Some(9999));
    let revs_before = firewall_revisions::Entity::find()
        .filter(firewall_revisions::Column::TargetId.eq(t3.id))
        .all(&ctx.db)
        .await
        .expect("revs")
        .len();

    let drift_err = apply::apply_changes(
        &ctx,
        t3.id,
        ApplyChangesInput {
            canonical: Some(CanonicalRuleset::default()),
            revision_id: None,
            base_state_hash: old_hash,
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(60),
            change_note: None,
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now + Duration::seconds(5),
    )
    .await;
    assert!(
        matches!(drift_err, Err(AppError::Conflict(_))),
        "drift vivo detectado na inspecao do apply deve devolver 409 Conflict antes de aplicar: {drift_err:?}"
    );
    let revs_after = firewall_revisions::Entity::find()
        .filter(firewall_revisions::Column::TargetId.eq(t3.id))
        .all(&ctx.db)
        .await
        .expect("revs")
        .len();
    assert_eq!(
        revs_before, revs_after,
        "apply recusado por drift vivo nao pode criar revisao orfa"
    );
}

#[tokio::test]
async fn rev2_srv_03_commit_confirm_respects_driver_clamped_timeout() {
    let ctx = test_ctx().await;
    let admin = seed_user(&ctx, "admin3@rev2.local", "admin", true).await;
    let dev = seed_device(&ctx, "owrt-router", "10.220.10.2").await;
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 10, 20, 0).unwrap();

    let target = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "OpenWrt Clamp".into(),
            target_kind: TargetKind::OpenwrtDevice,
            driver_kind: DriverKind::OpenwrtFw4,
            probe_id: None,
            device_id: Some(dev.id),
            site_id: None,
            coexistence_mode: None,
            management_guard: Some(ManagementGuard::default()),
        },
        now,
    )
    .await
    .expect("create openwrt");

    TestHandleOverride::install(
        &ctx,
        TestHandleOverride::new(move |t| {
            (t.id == target.id).then(|| TargetHandle {
                target_id: target.id,
                target_kind: TargetKind::OpenwrtDevice,
                driver_kind: DriverKind::OpenwrtFw4,
                probe_id: None,
                device_id: Some(dev.id),
                ssh: Some(Arc::new(OpenwrtStubSsh)),
                agent: None,
            })
        }),
    );

    let inspected = targets::inspect_target(&ctx, target.id, DeviceSshMode::Interactive, true, now)
        .await
        .expect("inspect openwrt");

    // Admin pede 600s, mas OpenwrtFw4Driver limita o watchdog remoto a 300s.
    let applied = apply::apply_changes(
        &ctx,
        target.id,
        ApplyChangesInput {
            canonical: Some(CanonicalRuleset::default()),
            revision_id: None,
            base_state_hash: inspected.observed.state_hash,
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(600),
            change_note: None,
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now,
    )
    .await
    .expect("apply openwrt");

    assert!(
        applied.receipt.remaining_secs.unwrap_or(u32::MAX) <= 300,
        "remainingSecs na central ({:?}) nao pode exceder o timeout real armado pelo driver OpenWrt (300s)",
        applied.receipt.remaining_secs
    );
    assert_eq!(
        applied.receipt.confirm_deadline,
        Some(now + Duration::seconds(300)),
        "confirmDeadline deve acompanhar o watchdog real do driver"
    );
}

#[tokio::test]
async fn rev2_srv_04_inspect_during_pending_confirm_preserves_rollback_state() {
    let ctx = test_ctx().await;
    let admin = seed_user(&ctx, "admin4@rev2.local", "admin", true).await;
    let probe = seed_probe(&ctx, "debian-pending-inspect").await;
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 10, 30, 0).unwrap();

    let target = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "Pending Inspect Edge".into(),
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
    .expect("create target");

    let agent = ControllableLinuxAgent::new("placeholder");
    attach_agent(&ctx, target.id, probe.id, agent.clone());

    // 1. Inspeciona estado inicial v1 e aplica+confirma v1 com o mesmo hash
    let insp1 = targets::inspect_target(&ctx, target.id, DeviceSshMode::Interactive, true, now)
        .await
        .expect("inspect 1");
    let hash_v1 = insp1.observed.state_hash;
    agent.set_applied_hash(&hash_v1);

    let app1 = apply::apply_changes(
        &ctx,
        target.id,
        ApplyChangesInput {
            canonical: Some(CanonicalRuleset::default()),
            revision_id: None,
            base_state_hash: hash_v1.clone(),
            mode: Some("immediate".into()),
            confirm_timeout_secs: None,
            change_note: Some("v1".into()),
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now,
    )
    .await
    .expect("apply v1");
    assert_eq!(
        app1.target.observed_state_hash.as_deref(),
        Some(hash_v1.as_str())
    );

    // 2. Inicia v2 em commit-confirm; host agora expoe ruleset temporario diferente (porta 8080)
    agent.set_applied_hash("hash-temp-v2");
    let app2 = apply::apply_changes(
        &ctx,
        target.id,
        ApplyChangesInput {
            canonical: Some(CanonicalRuleset::default()),
            revision_id: None,
            base_state_hash: hash_v1.clone(),
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(60),
            change_note: Some("v2 pendente".into()),
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now + Duration::seconds(5),
    )
    .await
    .expect("apply v2");

    // Host mostra a regra temporaria nao confirmada enquanto pending_tx esta ativo
    agent.set_inspect_port(Some(8080));
    let _ = targets::inspect_target(
        &ctx,
        target.id,
        DeviceSshMode::Interactive,
        true,
        now + Duration::seconds(10),
    )
    .await;

    // 3. Admin reverte v2 (rollback retorna restored_state_hash = None, igual OpenWrt)
    agent.set_inspect_port(None);
    let rolled = apply::rollback_transaction(
        &ctx,
        target.id,
        app2.receipt.transaction_id,
        now + Duration::seconds(15),
    )
    .await
    .expect("rollback v2");

    let row_after = firewall_targets::Entity::find_by_id(target.id)
        .one(&ctx.db)
        .await
        .expect("db")
        .expect("row");
    assert_eq!(
        row_after.observed_state_hash.as_deref(),
        Some(hash_v1.as_str()),
        "inspect durante pending_confirm nao pode sobrescrever observed_state_hash anterior"
    );
    assert_ne!(
        row_after.drift_status, "drift",
        "inspect durante pending_confirm nao pode deixar drift_status='drift' apos rollback"
    );
    assert_eq!(
        rolled.target.observed_state_hash.as_deref(),
        Some(hash_v1.as_str())
    );
}

#[tokio::test]
async fn rev2_srv_05_quick_block_handle_error_does_not_strand_applying_row() {
    let ctx = test_ctx().await;
    let admin = seed_user(&ctx, "admin5@rev2.local", "admin", true).await;
    let probe = seed_probe(&ctx, "debian-no-hub").await;
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 10, 40, 0).unwrap();

    let target = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "NoHub Edge".into(),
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
    .expect("create target");

    // Sem AgentHub instalado e sem TestHandleOverride -> build_target_handle falha
    let first = quick_blocks::create_quick_block(
        &ctx,
        target.id,
        CreateQuickBlockInput {
            cidr: "198.51.100.55".into(),
            direction: QuickBlockDirection::Ingress,
            ttl_secs: Some(300),
            reason: Some("Scan".into()),
            source_alert_id: None,
        },
        None,
        Some(admin.id),
        now,
    )
    .await;
    assert!(first.is_err(), "sem canal disponivel deve falhar");

    let stuck_applying = firewall_quick_blocks::Entity::find()
        .filter(firewall_quick_blocks::Column::TargetId.eq(target.id))
        .filter(firewall_quick_blocks::Column::Status.eq("applying"))
        .all(&ctx.db)
        .await
        .expect("query");
    assert!(
        stuck_applying.is_empty(),
        "falha em build_target_handle nao pode deixar linha presa em status='applying'"
    );

    // Quando o canal volta, tentar bloquear o mesmo IP deve funcionar (nao 409 permanente!)
    let agent = ControllableLinuxAgent::new("hash-qb");
    attach_agent(&ctx, target.id, probe.id, agent);
    let retry = quick_blocks::create_quick_block(
        &ctx,
        target.id,
        CreateQuickBlockInput {
            cidr: "198.51.100.55".into(),
            direction: QuickBlockDirection::Ingress,
            ttl_secs: Some(300),
            reason: Some("Scan retry".into()),
            source_alert_id: None,
        },
        None,
        Some(admin.id),
        now + Duration::seconds(5),
    )
    .await;
    assert!(
        retry.is_ok(),
        "retentar quick-block apos falha de transporte nao pode dar 409 permanente: {retry:?}"
    );
}

#[tokio::test]
async fn rev2_srv_06_sse_snapshot_updated_after_state_mutations() {
    let ctx = test_ctx().await;
    let admin = seed_user(&ctx, "admin6@rev2.local", "admin", true).await;
    let probe = seed_probe(&ctx, "debian-sse-snap").await;
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 10, 50, 0).unwrap();

    let target = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "SSE Snapshot Edge".into(),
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
    .expect("create target");

    let agent = ControllableLinuxAgent::new("hash-sse-v1");
    attach_agent(&ctx, target.id, probe.id, agent);

    // Aplica + confirma revisao e cria quick-block
    let applied = apply::apply_changes(
        &ctx,
        target.id,
        ApplyChangesInput {
            canonical: Some(CanonicalRuleset::default()),
            revision_id: None,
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
        target.id,
        applied.receipt.transaction_id,
        now + Duration::seconds(5),
    )
    .await
    .expect("confirm");

    quick_blocks::create_quick_block(
        &ctx,
        target.id,
        CreateQuickBlockInput {
            cidr: "198.51.100.88".into(),
            direction: QuickBlockDirection::Ingress,
            ttl_secs: Some(300),
            reason: None,
            source_alert_id: None,
        },
        None,
        Some(admin.id),
        now + Duration::seconds(10),
    )
    .await
    .expect("quick block");

    let bus = EventBus::from_context(&ctx).expect("bus");
    let snap = bus
        .current_snapshots()
        .into_iter()
        .find(|ev| ev.event_type == sse::EVENT_SNAPSHOT)
        .expect("firewall:snapshot deve existir no EventBus");

    let targets_arr = snap.payload["targets"]
        .as_array()
        .expect("targets array no snapshot");
    let item = targets_arr
        .iter()
        .find(|t| t["id"].as_i64() == Some(target.id))
        .expect("alvo presente no snapshot");

    assert_eq!(
        item["activeRevisionVersion"].as_i64(),
        Some(1),
        "firewall:snapshot em cache deve refletir activeRevisionVersion apos confirm"
    );
    assert_eq!(
        item["activeBlocksCount"].as_i64(),
        Some(1),
        "firewall:snapshot em cache deve refletir activeBlocksCount apos create_quick_block"
    );
}

#[tokio::test]
async fn rev2_srv_07_delete_target_blocked_while_apply_in_flight() {
    let ctx = test_ctx().await;
    let admin = seed_user(&ctx, "admin7@rev2.local", "admin", true).await;
    let probe = seed_probe(&ctx, "debian-lock-race").await;
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 11, 0, 0).unwrap();

    let target = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "Lock Race Edge".into(),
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
    .expect("create target");

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let agent =
        ControllableLinuxAgent::with_apply_gate("hash-race", entered.clone(), release.clone());
    attach_agent(&ctx, target.id, probe.id, agent);

    let ctx_apply = ctx.clone();
    let tid = target.id;
    let uid = admin.id;
    let apply_task = tokio::spawn(async move {
        apply::apply_changes(
            &ctx_apply,
            tid,
            ApplyChangesInput {
                canonical: Some(CanonicalRuleset::default()),
                revision_id: None,
                base_state_hash: String::new(),
                mode: Some("commit_confirm".into()),
                confirm_timeout_secs: Some(60),
                change_note: None,
                confirm_disable_guard_target_name: None,
            },
            Some(uid),
            now,
        )
        .await
    });

    // Aguarda apply_changes entrar em driver.apply (com TargetApplyLocks segurado, antes de gravar pending_tx_id)
    entered.notified().await;

    let ctx_del = ctx.clone();
    let del_task = tokio::spawn(async move { targets::delete_target(&ctx_del, tid, now).await });

    // Da uma pequena margem para delete_target tentar executar concorrentemente
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    release.notify_one();

    let apply_res = apply_task.await.expect("join apply");
    let del_res = del_task.await.expect("join delete");

    assert!(
        matches!(del_res, Err(AppError::Conflict(_))),
        "delete_target nao pode remover alvo durante apply_changes em andamento (deve retornar 409 Conflict): del={del_res:?}, apply={apply_res:?}"
    );
    assert!(
        apply_res.is_ok(),
        "apply_changes em andamento deve concluir com integridade: {apply_res:?}"
    );
}

#[tokio::test]
async fn rev2_srv_08_nonexistent_site_or_suppression_target_returns_404() {
    let ctx = test_ctx().await;
    let admin = seed_user(&ctx, "admin8@rev2.local", "admin", true).await;
    let probe = seed_probe(&ctx, "debian-fk-check").await;
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 11, 10, 0).unwrap();

    let bad_site = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "Bad Site Edge".into(),
            target_kind: TargetKind::LinuxAgent,
            driver_kind: DriverKind::DebianNftables,
            probe_id: Some(probe.id),
            device_id: None,
            site_id: Some(999_999),
            coexistence_mode: None,
            management_guard: Some(ManagementGuard::default()),
        },
        now,
    )
    .await;
    assert!(
        matches!(bad_site, Err(AppError::NotFound(_))),
        "siteId inexistente em create_target deve retornar 404 NotFound (nao 500 FK): {bad_site:?}"
    );

    let bad_sup = suppressions_service::create(
        &ctx.db,
        CreateSuppressionInput {
            target_id: Some(999_999),
            threat_kind: Some("port_scan".into()),
            match_type: "ip".into(),
            match_value: "198.51.100.10".into(),
            reason: Some("Teste FK".into()),
            expires_at: None,
        },
        Some(admin.id),
        now,
    )
    .await;
    assert!(
        matches!(bad_sup, Err(AppError::NotFound(_))),
        "targetId inexistente em suppressions_service::create deve retornar 404 NotFound (nao 500 FK): {bad_sup:?}"
    );
}

#[tokio::test]
async fn rev2_srv_09_confirm_and_immediate_use_canonical_synced_drift_status() {
    let ctx = test_ctx().await;
    let admin = seed_user(&ctx, "admin9@rev2.local", "admin", true).await;
    let probe = seed_probe(&ctx, "debian-drift-status").await;
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 11, 20, 0).unwrap();

    let target = targets::create_target(
        &ctx,
        CreateTargetInput {
            name: "Drift Status Edge".into(),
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
    .expect("create target");

    let agent = ControllableLinuxAgent::new("placeholder");
    attach_agent(&ctx, target.id, probe.id, agent.clone());

    let insp = targets::inspect_target(&ctx, target.id, DeviceSshMode::Interactive, true, now)
        .await
        .expect("inspect");
    let live_hash = insp.observed.state_hash;
    agent.set_applied_hash(&live_hash);

    // 1. Apply immediate
    apply::apply_changes(
        &ctx,
        target.id,
        ApplyChangesInput {
            canonical: Some(CanonicalRuleset::default()),
            revision_id: None,
            base_state_hash: live_hash.clone(),
            mode: Some("immediate".into()),
            confirm_timeout_secs: None,
            change_note: None,
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now,
    )
    .await
    .expect("apply immediate");

    let row_imm = firewall_targets::Entity::find_by_id(target.id)
        .one(&ctx.db)
        .await
        .expect("db")
        .expect("row");
    assert_eq!(
        row_imm.drift_status, "synced",
        "apply immediate deve gravar drift_status='synced' (nao 'in_sync')"
    );

    // 2. Apply commit-confirm + confirm
    let app_cc = apply::apply_changes(
        &ctx,
        target.id,
        ApplyChangesInput {
            canonical: Some(CanonicalRuleset::default()),
            revision_id: None,
            base_state_hash: live_hash,
            mode: Some("commit_confirm".into()),
            confirm_timeout_secs: Some(60),
            change_note: None,
            confirm_disable_guard_target_name: None,
        },
        Some(admin.id),
        now + Duration::seconds(5),
    )
    .await
    .expect("apply cc");

    apply::confirm_transaction(
        &ctx,
        target.id,
        app_cc.receipt.transaction_id,
        now + Duration::seconds(10),
    )
    .await
    .expect("confirm");

    let row_conf = firewall_targets::Entity::find_by_id(target.id)
        .one(&ctx.db)
        .await
        .expect("db")
        .expect("row");
    assert_eq!(
        row_conf.drift_status, "synced",
        "confirm_transaction deve gravar drift_status='synced' (nao 'in_sync')"
    );
}
