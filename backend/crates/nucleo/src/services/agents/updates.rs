//! Orquestração sequencial de atualização sob demanda de agentes (ADR 033).
//!
//! * Estado vive no `shared_store` ([`AgentUpdateManager`], sem `static` —
//!   ADR 028), no mesmo processo que hospeda o [`AgentHub`].
//! * Apenas um lote roda por vez (`409 Conflict` se já houver outro).
//! * Ordem: agentes remotos por nome, agente local por último.
//! * Execução estritamente sequencial: o próximo só começa quando o anterior
//!   reconecta numa sessão nova já na versão da central; qualquer falha ou
//!   timeout interrompe o lote e marca os restantes como `skipped`.
//! * Tempo real pelo barramento SSE no tópico [`UPDATE_EVENT`] (`agents:update`),
//!   chave [`UPDATE_SNAPSHOT_KEY`] (`agent-update`), esquecido ao final depois
//!   de publicar o estado encerrado.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use loco_rs::app::AppContext;
use sea_orm::EntityTrait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use netmonitor_core::{
    agents::hub::AgentHub,
    audit::{AuditAction, AuditActor, AuditEntryInput, ResourceType},
    build::app_version,
    events::EventBus,
    models::probes,
    shared::errors::{AppError, AppResult},
};

use crate::services::{
    agents::{
        install, local,
        service::{is_newer_than, is_outdated, AgentService},
    },
    audit::AuditService,
};

/// Tópico SSE com o progresso do lote de atualização de agentes.
pub const UPDATE_EVENT: &str = "agents:update";
/// Chave do snapshot no barramento SSE enquanto o lote está ativo.
pub const UPDATE_SNAPSHOT_KEY: &str = "agent-update";
/// Prazo máximo para um agente baixar, reiniciar e reconectar na versão nova.
pub const RECONNECT_TIMEOUT: Duration = Duration::from_secs(180);

/// Estado de um agente dentro de um lote de atualização.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    Pending,
    Updating,
    Done,
    Failed,
    Skipped,
}

/// Item de um lote de atualização de agentes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateItem {
    pub agent_id: i64,
    pub name: String,
    pub from_version: Option<String>,
    pub to_version: String,
    pub status: UpdateStatus,
    pub message: Option<String>,
}

/// Snapshot do lote de atualização (resposta da API e payload do SSE `agents:update`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateBatch {
    pub id: String,
    pub items: Vec<UpdateItem>,
    pub running: bool,
    pub cancel_requested: bool,
}

/// Candidato à atualização (entrada pura para [`select_targets`]).
#[derive(Debug, Clone)]
pub struct Candidate {
    pub agent_id: i64,
    pub name: String,
    pub local: bool,
    pub online: bool,
    pub version: Option<String>,
}

/// Seleciona e ordena os agentes para um lote de atualização.
///
/// Ordem: remotos por nome (case-insensitive), agente local por último.
///
/// # Errors
///
/// * `404` se um `agent_id` explicitamente pedido não existir.
/// * `422` se um agente pedido estiver offline ou já for mais novo que a
///   central, ou se nenhum servidor precisar de atualização no lote geral.
pub fn select_targets(
    candidates: &[Candidate],
    requested_ids: Option<&[i64]>,
    target_version: &str,
) -> AppResult<Vec<UpdateItem>> {
    let mut chosen: Vec<&Candidate> = Vec::new();
    match requested_ids {
        Some(ids) => {
            if ids.is_empty() {
                return Err(AppError::validation(
                    "Nenhum servidor informado para atualização.",
                ));
            }
            for &id in ids {
                let candidate = candidates
                    .iter()
                    .find(|item| item.agent_id == id)
                    .ok_or_else(|| AppError::not_found("Servidor (agente) não encontrado"))?;
                if !candidate.online {
                    return Err(AppError::validation(format!(
                        "O servidor '{}' está offline: conecte-o antes de atualizar.",
                        candidate.name
                    )));
                }
                if is_newer_than(candidate.version.as_deref(), target_version) {
                    return Err(AppError::validation(format!(
                        "O agente de '{}' já é mais novo que esta central: atualize a central.",
                        candidate.name
                    )));
                }
                if !chosen.iter().any(|existing| existing.agent_id == id) {
                    chosen.push(candidate);
                }
            }
        }
        None => {
            for candidate in candidates {
                if candidate.online && is_outdated(candidate.version.as_deref(), target_version) {
                    chosen.push(candidate);
                }
            }
            if chosen.is_empty() {
                return Err(AppError::validation(
                    "Nenhum servidor conectado precisa de atualização.",
                ));
            }
        }
    }

    chosen.sort_by(|a, b| {
        a.local
            .cmp(&b.local)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.agent_id.cmp(&b.agent_id))
    });

    Ok(chosen
        .into_iter()
        .map(|candidate| UpdateItem {
            agent_id: candidate.agent_id,
            name: candidate.name.clone(),
            from_version: candidate.version.clone(),
            to_version: target_version.to_string(),
            status: UpdateStatus::Pending,
            message: None,
        })
        .collect())
}

/// Estado compartilhado no `shared_store` da central (sem `static` — ADR 028).
#[derive(Clone, Default)]
pub struct AgentUpdateManager {
    state: Arc<Mutex<Option<UpdateBatch>>>,
}

impl AgentUpdateManager {
    /// Obtém ou instala o gerenciador no `shared_store` do contexto.
    #[must_use]
    pub fn from_context(ctx: &AppContext) -> Self {
        if let Some(existing) = ctx.shared_store.get::<Self>() {
            return existing;
        }
        let manager = Self::default();
        ctx.shared_store.insert(manager.clone());
        manager
    }

    /// Snapshot do lote atual, se houver.
    #[must_use]
    pub fn current(&self) -> Option<UpdateBatch> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Há um lote em execução neste momento?
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|current| current.running)
    }

    fn try_begin(&self, batch: UpdateBatch) -> AppResult<UpdateBatch> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_ref().is_some_and(|current| current.running) {
            return Err(AppError::conflict(
                "Já existe uma atualização de agentes em andamento.",
            ));
        }
        *guard = Some(batch.clone());
        Ok(batch)
    }

    fn mutate<F>(&self, f: F) -> Option<UpdateBatch>
    where
        F: FnOnce(&mut UpdateBatch),
    {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let batch = guard.as_mut()?;
        f(batch);
        Some(batch.clone())
    }
}

/// Contrato de execução por agente (injetável para testes unitários sem socket).
#[async_trait]
pub trait AgentUpdater: Send + Sync {
    /// Envia o pedido de atualização e aguarda a nova sessão voltar na versão esperada.
    async fn update_one(&self, agent_id: i64, expected_version: &str) -> Result<(), String>;
}

fn ensure_binary_available(os: &str, arch: &str) -> Result<(), String> {
    let target = install::target_for_host(os, arch);
    if install::binary_path(&target).is_some_and(|path| path.is_file()) {
        Ok(())
    } else {
        Err(format!(
            "Esta central não tem o binário do agente para {target} (AGENT_DIST_DIR): \
             atualize o agente no próprio servidor."
        ))
    }
}

struct HubAgentUpdater {
    ctx: AppContext,
    timeout: Duration,
}

#[async_trait]
impl AgentUpdater for HubAgentUpdater {
    async fn update_one(&self, agent_id: i64, expected_version: &str) -> Result<(), String> {
        let hub = AgentHub::from_context(&self.ctx).map_err(|error| error.to_string())?;
        let Some(previous) = hub.get(agent_id) else {
            return Err("O servidor desconectou antes de receber o pedido de atualização.".into());
        };
        // Sem binário para ele, o pedido só derrubaria a conexão.
        ensure_binary_available(&previous.hello.os, &previous.hello.arch)?;
        previous.request_update();
        let Some(replacement) = hub
            .wait_for_replacement(agent_id, &previous, self.timeout)
            .await
        else {
            return Err(
                "O agente não voltou em 3 min. Numa conexão lenta ele pode ainda estar baixando; \
                 se continuar fora, veja o log do agente no servidor."
                    .into(),
            );
        };
        let reported_version = probes::Entity::find_by_id(agent_id)
            .one(&self.ctx.db)
            .await
            .ok()
            .flatten()
            .and_then(|probe| probe.version)
            .unwrap_or_else(|| replacement.hello.agent_version.clone());
        if reported_version == expected_version {
            Ok(())
        } else {
            Err(format!(
                "O agente voltou na versão {reported_version}. O log dele diz o motivo: \
                 AGENT_AUTO_UPDATE=false, disco cheio ou download interrompido. Se o log diz \
                 \"Permission denied\" ou não fala da atualização, a instalação é antiga: \
                 reinstale uma vez pelo Código de instalação."
            ))
        }
    }
}

fn publish_snapshot(ctx: &AppContext, batch: &UpdateBatch, forget_after: bool) {
    let Ok(bus) = EventBus::from_context(ctx) else {
        return;
    };
    bus.publish_snapshot(UPDATE_EVENT, UPDATE_SNAPSHOT_KEY, json!(batch));
    if forget_after {
        bus.forget_snapshots(UPDATE_SNAPSHOT_KEY);
    }
}

async fn log_item_audit(
    ctx: &AppContext,
    actor: &AuditActor,
    item: &UpdateItem,
    result: Result<(), &str>,
) {
    let description = match result {
        Ok(()) => format!("Agente '{}' atualizado para {}", item.name, item.to_version),
        Err(reason) => format!(
            "Falha ao atualizar agente '{}' para {}: {reason}",
            item.name, item.to_version
        ),
    };
    if let Err(error) = AuditService::new(&ctx.db)
        .log(
            actor.clone(),
            AuditEntryInput {
                action: AuditAction::Update,
                resource_type: ResourceType::Probe,
                resource_id: Some(item.agent_id),
                resource_label: Some(item.name.clone()),
                description: Some(description),
                changes: None,
            },
        )
        .await
    {
        tracing::warn!(%error, agent_id = item.agent_id, "falha ao gravar auditoria de atualização do agente");
    }
}

/// Executa o lote item a item: para na primeira falha ou cancelamento,
/// marcando os demais como `skipped`.
pub async fn run_batch_with<F>(
    manager: &AgentUpdateManager,
    updater: &dyn AgentUpdater,
    mut on_change: F,
) -> Option<UpdateBatch>
where
    F: FnMut(&UpdateBatch, bool) + Send,
{
    let total = manager.current()?.items.len();
    for idx in 0..total {
        let current = manager.current()?;
        if current.cancel_requested {
            if let Some(updated) = manager.mutate(|batch| {
                for item in &mut batch.items[idx..] {
                    item.status = UpdateStatus::Skipped;
                    item.message = Some("Cancelado pelo operador.".into());
                }
            }) {
                on_change(&updated, false);
            }
            break;
        }

        let Some(item) = current.items.get(idx).cloned() else {
            break;
        };
        if let Some(updated) = manager.mutate(|batch| {
            batch.items[idx].status = UpdateStatus::Updating;
            batch.items[idx].message = None;
        }) {
            on_change(&updated, false);
        }

        match updater.update_one(item.agent_id, &item.to_version).await {
            Ok(()) => {
                if let Some(updated) = manager.mutate(|batch| {
                    batch.items[idx].status = UpdateStatus::Done;
                    batch.items[idx].message = None;
                }) {
                    on_change(&updated, false);
                }
            }
            Err(reason) => {
                if let Some(updated) = manager.mutate(|batch| {
                    batch.items[idx].status = UpdateStatus::Failed;
                    batch.items[idx].message = Some(reason);
                    for remaining in &mut batch.items[(idx + 1)..] {
                        remaining.status = UpdateStatus::Skipped;
                        remaining.message =
                            Some("Interrompido após falha na atualização anterior.".into());
                    }
                }) {
                    on_change(&updated, false);
                }
                break;
            }
        }
    }

    let final_batch = manager.mutate(|batch| {
        batch.running = false;
    });
    if let Some(ref batch) = final_batch {
        on_change(batch, true);
    }
    final_batch
}

/// Inicia um lote de atualização (um agente específico ou todos os
/// desatualizados conectados). Devolve imediatamente o snapshot inicial e
/// executa o lote em segundo plano no processo dono do [`AgentHub`].
///
/// # Errors
///
/// * `409` se já houver lote rodando;
/// * `404` / `422` da seleção de alvos;
/// * erro interno se o `AgentHub` não estiver inicializado neste processo.
pub async fn start(
    ctx: &AppContext,
    agent_ids: Option<Vec<i64>>,
    actor: AuditActor,
) -> AppResult<UpdateBatch> {
    let manager = AgentUpdateManager::from_context(ctx);
    if manager.is_running() {
        return Err(AppError::conflict(
            "Já existe uma atualização de agentes em andamento.",
        ));
    }

    let hub = AgentHub::from_context(ctx)?;
    let agents = AgentService::new(&ctx.db).list().await?;
    let target_version = app_version();
    let candidates: Vec<Candidate> = agents
        .into_iter()
        .map(|probe| {
            let local = local::is_local(&probe);
            let session = hub.get(probe.id);
            let version = session
                .as_ref()
                .map(|live| live.hello.agent_version.clone())
                .or(probe.version);
            Candidate {
                agent_id: probe.id,
                name: probe.name,
                local,
                online: session.is_some(),
                version,
            }
        })
        .collect();
    let items = select_targets(&candidates, agent_ids.as_deref(), &target_version)?;
    let batch = UpdateBatch {
        id: Uuid::new_v4().to_string(),
        items,
        running: true,
        cancel_requested: false,
    };

    let started = manager.try_begin(batch)?;
    publish_snapshot(ctx, &started, false);

    let bg_ctx = ctx.clone();
    let bg_manager = manager.clone();
    tokio::spawn(async move {
        let updater = HubAgentUpdater {
            ctx: bg_ctx.clone(),
            timeout: RECONNECT_TIMEOUT,
        };
        let final_batch = run_batch_with(&bg_manager, &updater, |snapshot, finished| {
            publish_snapshot(&bg_ctx, snapshot, finished);
        })
        .await;
        if let Some(batch) = final_batch {
            for item in &batch.items {
                match item.status {
                    UpdateStatus::Done => log_item_audit(&bg_ctx, &actor, item, Ok(())).await,
                    UpdateStatus::Failed => {
                        log_item_audit(
                            &bg_ctx,
                            &actor,
                            item,
                            Err(item.message.as_deref().unwrap_or("falha desconhecida")),
                        )
                        .await;
                    }
                    UpdateStatus::Pending | UpdateStatus::Updating | UpdateStatus::Skipped => {}
                }
            }
        }
    });

    Ok(started)
}

/// Solicita o cancelamento dos agentes restantes após o item atual terminar.
#[must_use]
pub fn cancel(ctx: &AppContext) -> Option<UpdateBatch> {
    let manager = AgentUpdateManager::from_context(ctx);
    // Publicado ainda com a trava: depois do estado final do lote, este
    // snapshot "em andamento" ficaria guardado para sempre.
    manager.mutate(|batch| {
        if batch.running {
            batch.cancel_requested = true;
            publish_snapshot(ctx, batch, false);
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use super::*;

    fn candidate(id: i64, name: &str, local: bool, online: bool, version: &str) -> Candidate {
        Candidate {
            agent_id: id,
            name: name.into(),
            local,
            online,
            version: Some(version.into()),
        }
    }

    #[test]
    fn select_targets_ordena_remotos_por_nome_e_deixa_local_por_ultimo() {
        let list = vec![
            candidate(1, "Este servidor", true, true, "0.1.0"),
            candidate(2, "srv-z", false, true, "0.1.0"),
            candidate(3, "srv-a", false, true, "0.1.0"),
            candidate(4, "srv-ok", false, true, "v1.0.17 (abc1234)"),
            candidate(5, "srv-off", false, false, "0.1.0"),
        ];
        let items = select_targets(&list, None, "v1.0.17 (abc1234)").expect("alvos");
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["srv-a", "srv-z", "Este servidor"]);
    }

    #[test]
    fn select_targets_recusa_agente_offline_no_individual() {
        let list = vec![candidate(5, "srv-off", false, false, "0.1.0")];
        let err = select_targets(&list, Some(&[5]), "v1.0.17 (abc1234)").unwrap_err();
        assert!(err.to_string().contains("offline"), "{err}");
    }

    #[test]
    fn agente_mais_novo_que_a_central_nao_entra_no_lote() {
        let list = vec![
            candidate(2, "srv-novo", false, true, "v1.0.18 (1111111)"),
            candidate(3, "srv-a", false, true, "v1.0.16 (0000000)"),
        ];
        let items = select_targets(&list, None, "v1.0.17 (abc1234)").expect("alvos");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].agent_id, 3);
        let err = select_targets(&list, Some(&[2]), "v1.0.17 (abc1234)").unwrap_err();
        assert!(err.to_string().contains("atualize a central"), "{err}");
    }

    struct FakeUpdater {
        fail_on: Option<i64>,
        cancel_after: Option<(i64, AgentUpdateManager)>,
        called: StdMutex<Vec<i64>>,
    }

    #[async_trait]
    impl AgentUpdater for FakeUpdater {
        async fn update_one(&self, agent_id: i64, _expected_version: &str) -> Result<(), String> {
            self.called.lock().unwrap().push(agent_id);
            if let Some((trigger_id, ref manager)) = self.cancel_after {
                if trigger_id == agent_id {
                    manager.mutate(|b| b.cancel_requested = true);
                }
            }
            if self.fail_on == Some(agent_id) {
                Err("O agente voltou na versão antiga".into())
            } else {
                Ok(())
            }
        }
    }

    fn batch_with(ids: &[i64]) -> UpdateBatch {
        UpdateBatch {
            id: "b1".into(),
            items: ids
                .iter()
                .map(|&id| UpdateItem {
                    agent_id: id,
                    name: format!("srv-{id}"),
                    from_version: Some("0.1.0".into()),
                    to_version: "v1.0.17 (abc1234)".into(),
                    status: UpdateStatus::Pending,
                    message: None,
                })
                .collect(),
            running: true,
            cancel_requested: false,
        }
    }

    #[tokio::test]
    async fn lote_sequencial_para_na_primeira_falha_e_marca_restantes_skipped() {
        let manager = AgentUpdateManager::default();
        manager.try_begin(batch_with(&[1, 2, 3])).expect("begin");
        let updater = FakeUpdater {
            fail_on: Some(2),
            cancel_after: None,
            called: StdMutex::new(Vec::new()),
        };
        let done = run_batch_with(&manager, &updater, |_, _| {})
            .await
            .expect("final");
        assert!(!done.running);
        assert_eq!(*updater.called.lock().unwrap(), vec![1, 2]);
        assert_eq!(done.items[0].status, UpdateStatus::Done);
        assert_eq!(done.items[1].status, UpdateStatus::Failed);
        assert_eq!(done.items[2].status, UpdateStatus::Skipped);
    }

    #[tokio::test]
    async fn cancelar_para_depois_do_item_atual_e_pula_restantes() {
        let manager = AgentUpdateManager::default();
        manager.try_begin(batch_with(&[1, 2, 3])).expect("begin");
        let updater = FakeUpdater {
            fail_on: None,
            cancel_after: Some((1, manager.clone())),
            called: StdMutex::new(Vec::new()),
        };
        let done = run_batch_with(&manager, &updater, |_, _| {})
            .await
            .expect("final");
        assert!(!done.running);
        assert_eq!(*updater.called.lock().unwrap(), vec![1]);
        assert_eq!(done.items[0].status, UpdateStatus::Done);
        assert_eq!(done.items[1].status, UpdateStatus::Skipped);
        assert_eq!(done.items[2].status, UpdateStatus::Skipped);
    }

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    #[serial_test::serial]
    fn ensure_binary_available_valida_alvo_windows_e_linux() {
        let dir = tempfile::tempdir().expect("tmp");
        std::fs::write(dir.path().join("netmonitor-agent-x86_64"), b"linux").expect("linux");
        let _guard = EnvVarGuard::set("AGENT_DIST_DIR", dir.path());

        assert!(ensure_binary_available("Debian GNU/Linux 13 (trixie)", "x86_64").is_ok());
        let err = ensure_binary_available("windows", "x86_64").expect_err("sem exe Windows");
        assert!(err.contains("windows-x86_64"), "{err}");

        std::fs::write(
            dir.path().join("netmonitor-agent-windows-x86_64.exe"),
            b"MZ",
        )
        .expect("win");
        assert!(ensure_binary_available("windows", "x86_64").is_ok());
        assert!(ensure_binary_available("Windows Server 2025", "x86_64").is_ok());
    }
}
