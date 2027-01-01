//! Watchdog local de `commit-confirm`, backup e persistência segura no
//! `netmonitor-agent` (`<state_dir>/firewall/`).
//!
//! Garantias:
//! - Antes de aplicar, grava snapshot da tabela atual em `backup-<tx>.nft` e
//!   registra `pending.json` no diretório de estado do agente;
//! - Se `confirm` não chegar antes do prazo, o watchdog **local no agente**
//!   reverte atomicamente mesmo que o canal WSS com a central tenha caído;
//! - Se o agente reiniciar/crashar durante a janela, `recover_on_startup()`
//!   encontra `pending.json` e restaura o estado anterior automaticamente;
//! - `/etc/nftables.d/netmonitor.nft` só é escrito **no `confirm`**.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    agent::{nft_runner::NftRunner, scope::validate_nft_script_scope},
    drivers::nftables::parser::{compute_managed_state_hash, parse_nft_json},
};

const PENDING_FILE: &str = "pending.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingTxRecord {
    tx_id: Uuid,
    deadline_unix: i64,
    backup_path: PathBuf,
    staged_script_path: PathBuf,
    had_previous_table: bool,
}

struct ActiveWatchdog {
    tx_id: Uuid,
    cancel: CancellationToken,
}

/// Gerenciador de transações `apply`/`confirm`/`rollback` no host do agente.
pub struct CommitConfirmManager {
    runner: Arc<dyn NftRunner>,
    firewall_dir: PathBuf,
    persist_path: Option<PathBuf>,
    /// Serializa `apply`, `confirm`, `rollback`, `recover_on_startup` e o auto-rollback
    /// do watchdog para evitar corridas TOCTOU em `pending.json` e no kernel.
    tx_lock: Arc<Mutex<()>>,
    active: Arc<Mutex<Option<ActiveWatchdog>>>,
    /// Permite reduzir o prazo em testes unitários sem `sleep` de 60 s.
    timeout_override: Option<Duration>,
}

impl CommitConfirmManager {
    #[must_use]
    pub fn new(
        runner: Arc<dyn NftRunner>,
        state_dir: &Path,
        persist_path: Option<PathBuf>,
    ) -> Self {
        Self {
            runner,
            firewall_dir: state_dir.join("firewall"),
            persist_path,
            tx_lock: Arc::new(Mutex::new(())),
            active: Arc::new(Mutex::new(None)),
            timeout_override: None,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn with_timeout_override(mut self, duration: Duration) -> Self {
        self.timeout_override = Some(duration);
        self
    }

    fn pending_path(&self) -> PathBuf {
        self.firewall_dir.join(PENDING_FILE)
    }

    /// Chamado no boot do agente (`HostFirewall::starting`): se existir um
    /// `pending.json` deixado por um crash/restart durante `commit-confirm`,
    /// restaura o backup imediatamente e limpa os arquivos temporários.
    pub async fn recover_on_startup(&self) {
        let _tx_guard = self.tx_lock.lock().await;
        let path = self.pending_path();
        let Ok(raw) = tokio::fs::read_to_string(&path).await else {
            return;
        };
        let Ok(record) = serde_json::from_str::<PendingTxRecord>(&raw) else {
            tracing::warn!(?path, "pending.json ilegível no boot; removendo");
            let _ = tokio::fs::remove_file(&path).await;
            return;
        };
        tracing::warn!(
            tx_id = %record.tx_id,
            "transação commit-confirm pendente encontrada no boot; revertendo firewall para estado anterior"
        );
        if let Err(error) = Self::restore_record(self.runner.as_ref(), &record).await {
            tracing::error!(tx_id = %record.tx_id, %error, "falha ao restaurar backup de firewall no boot");
        }
        Self::cleanup_record(&path, &record).await;
    }

    /// Valida escopo + sintaxe (`nft -c -f -`) sem aplicar.
    ///
    /// # Errors
    ///
    /// Violação de escopo ou erro de sintaxe reportado pelo `nft`.
    pub async fn dry_run(&self, script: &str) -> Result<(), String> {
        validate_nft_script_scope(script, false).map_err(|e| e.to_string())?;
        self.runner.check_script(script).await
    }

    /// Executa aplicação atômica com trava `base_hash`, backup local e watchdog
    /// opcional de `commit-confirm`.
    ///
    /// # Errors
    ///
    /// Violação de escopo, `base_hash` divergente, erro de validação/aplicação ou
    /// transação pendente concorrente.
    pub async fn apply(
        &self,
        tx_id: Uuid,
        script: &str,
        base_hash: &str,
        confirm_timeout_secs: Option<u32>,
    ) -> Result<String, String> {
        // 1. Validação estrutural local de escopo (§7).
        validate_nft_script_scope(script, false).map_err(|e| e.to_string())?;

        // Serializa toda a seção crítica (`apply` vs `apply`, `confirm`, `rollback` e watchdog).
        let _tx_guard = self.tx_lock.lock().await;

        // 2. Recusa se já houver outra transação `commit-confirm` pendente (memória ou disco).
        {
            let guard = self.active.lock().await;
            if let Some(existing) = guard.as_ref() {
                return Err(format!(
                    "já existe transação commit-confirm pendente ({})",
                    existing.tx_id
                ));
            }
        }
        let pending_path = self.pending_path();
        if tokio::fs::try_exists(&pending_path).await.unwrap_or(false) {
            return Err("já existe pending.json de transação commit-confirm pendente".into());
        }

        // 3. Confere `base_hash` contra o estado vivo atual da tabela gerenciada.
        if !base_hash.is_empty() {
            let current_json = self.runner.list_ruleset_json().await?;
            let doc = parse_nft_json(&current_json).map_err(|e| e.to_string())?;
            let current_hash = compute_managed_state_hash(&doc);
            if current_hash != base_hash {
                return Err(format!(
                    "drift_detected: baseStateHash divergente (esperado {base_hash}, atual {current_hash})"
                ));
            }
        }

        // 4. Dry-run prévio obrigatório no kernel.
        self.runner.check_script(script).await?;

        // 5. Salva backup + script staged em `<state_dir>/firewall/`.
        tokio::fs::create_dir_all(&self.firewall_dir)
            .await
            .map_err(|e| format!("falha ao criar diretório de estado do firewall: {e}"))?;

        let prev_table = self.runner.list_managed_table_text().await?;
        let had_previous_table = prev_table.is_some();
        let backup_script = match prev_table {
            Some(body) => {
                format!("table inet netmonitor_fw {{}}\nflush table inet netmonitor_fw\n\n{body}\n")
            }
            // Se a tabela não existia antes do apply, o rollback deve removê-la completamente
            // (cria vazia se ausente e deleta na mesma transação — compatível com Debian 11/12/13).
            None => "table inet netmonitor_fw {}\ndelete table inet netmonitor_fw\n".to_string(),
        };
        let backup_path = self.firewall_dir.join(format!("backup-{tx_id}.nft"));
        let staged_script_path = self.firewall_dir.join(format!("staged-{tx_id}.nft"));
        tokio::fs::write(&backup_path, backup_script.as_bytes())
            .await
            .map_err(|e| format!("falha ao salvar backup de firewall: {e}"))?;
        tokio::fs::write(&staged_script_path, script.as_bytes())
            .await
            .map_err(|e| format!("falha ao salvar script staged: {e}"))?;

        let deadline_unix = Utc::now().timestamp() + i64::from(confirm_timeout_secs.unwrap_or(0));
        let record = PendingTxRecord {
            tx_id,
            deadline_unix,
            backup_path,
            staged_script_path,
            had_previous_table,
        };
        let encoded = serde_json::to_string_pretty(&record).map_err(|e| e.to_string())?;
        tokio::fs::write(&pending_path, encoded.as_bytes())
            .await
            .map_err(|e| format!("falha ao gravar pending.json: {e}"))?;

        // 6. Aplica atomicamente no kernel.
        if let Err(err) = self.runner.apply_script(script).await {
            Self::cleanup_record(&pending_path, &record).await;
            return Err(err);
        }

        // 7. Calcula novo state_hash pós-aplicação. Se a leitura pós-apply falhar
        // com regras novas já no kernel, executa rollback imediato (ou arma o
        // watchdog caso até o rollback falhe) para nunca deixar o host sem proteção.
        let new_hash = match self
            .runner
            .list_ruleset_json()
            .await
            .and_then(|after_json| {
                parse_nft_json(&after_json)
                    .map(|doc| compute_managed_state_hash(&doc))
                    .map_err(|e| e.to_string())
            }) {
            Ok(hash) => hash,
            Err(inspect_err) => {
                tracing::error!(
                    tx_id = %tx_id,
                    %inspect_err,
                    "falha ao inspecionar tabela pós-apply; revertendo imediatamente para o backup"
                );
                match Self::restore_record(self.runner.as_ref(), &record).await {
                    Ok(()) => {
                        Self::cleanup_record(&pending_path, &record).await;
                    }
                    Err(restore_err) => {
                        tracing::error!(
                            tx_id = %tx_id,
                            %restore_err,
                            "rollback imediato pós-apply falhou; mantendo pending.json e armando watchdog"
                        );
                        if let Some(secs) = confirm_timeout_secs {
                            self.spawn_watchdog(tx_id, secs, pending_path.clone(), record.clone())
                                .await;
                        }
                    }
                }
                return Err(format!(
                    "falha ao ler estado pós-apply (rollback acionado): {inspect_err}"
                ));
            }
        };

        // 8. Arma watchdog local ou persiste imediatamente se Immediate.
        if let Some(secs) = confirm_timeout_secs {
            self.spawn_watchdog(tx_id, secs, pending_path, record).await;
        } else {
            if let Err(persist_err) = self.persist_script(script).await {
                tracing::error!(
                    tx_id = %tx_id,
                    %persist_err,
                    "falha ao persistir script em modo Immediate; revertendo kernel para o backup"
                );
                let _ = Self::restore_record(self.runner.as_ref(), &record).await;
                Self::cleanup_record(&pending_path, &record).await;
                return Err(persist_err);
            }
            Self::cleanup_record(&pending_path, &record).await;
        }

        Ok(new_hash)
    }

    async fn spawn_watchdog(
        &self,
        tx_id: Uuid,
        secs: u32,
        pending_path: PathBuf,
        record: PendingTxRecord,
    ) {
        let cancel = CancellationToken::new();
        {
            let mut guard = self.active.lock().await;
            *guard = Some(ActiveWatchdog {
                tx_id,
                cancel: cancel.clone(),
            });
        }
        let wait = self
            .timeout_override
            .unwrap_or_else(|| Duration::from_secs(u64::from(secs.max(1))));
        let runner = self.runner.clone();
        let tx_lock = self.tx_lock.clone();
        let active = self.active.clone();

        tokio::spawn(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {}
                () = tokio::time::sleep(wait) => {
                    // Adquire o lock de transação e reconfere cancelamento para
                    // impedir corrida com `confirm()`/`rollback()` concorrentes.
                    let _tx_guard = tx_lock.lock().await;
                    if cancel.is_cancelled() {
                        return;
                    }
                    let is_still_active = {
                        let guard = active.lock().await;
                        guard.as_ref().is_some_and(|w| w.tx_id == record.tx_id)
                    };
                    if !is_still_active {
                        return;
                    }
                    tracing::warn!(
                        tx_id = %record.tx_id,
                        "prazo commit-confirm expirado no agente; executando auto-rollback local"
                    );
                    if let Err(err) = Self::restore_record(runner.as_ref(), &record).await {
                        tracing::error!(tx_id = %record.tx_id, %err, "auto-rollback falhou");
                    }
                    Self::cleanup_record(&pending_path, &record).await;
                    let mut guard = active.lock().await;
                    if guard.as_ref().is_some_and(|w| w.tx_id == record.tx_id) {
                        *guard = None;
                    }
                }
            }
        });
    }

    /// Confirma a transação, desarma o watchdog e persiste o script em disco.
    ///
    /// # Errors
    ///
    /// Transação inexistente ou falha de escrita no caminho persistente.
    pub async fn confirm(&self, tx_id: Uuid) -> Result<bool, String> {
        let _tx_guard = self.tx_lock.lock().await;
        let pending_path = self.pending_path();
        let raw = tokio::fs::read_to_string(&pending_path)
            .await
            .map_err(|_| format!("nenhuma transação pendente para confirmar ({tx_id})"))?;
        let record: PendingTxRecord = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        if record.tx_id != tx_id {
            return Err(format!(
                "txId divergente: pendente {} vs solicitado {tx_id}",
                record.tx_id
            ));
        }

        // Lê o script staged e tenta persistir em disco ANTES de cancelar o watchdog.
        // Em agentes systemd não-root com CAP_NET_ADMIN (ADR 036), a escrita em
        // `/etc/nftables.d/netmonitor.nft` pode falhar por permissão; nesse caso a
        // confirmação no kernel segue válida com `persisted = false`, sem travar
        // `pending.json` nem deixar watchdog morto.
        let staged = tokio::fs::read_to_string(&record.staged_script_path)
            .await
            .map_err(|e| format!("falha ao ler script staged: {e}"))?;
        let persisted = match self.persist_script(&staged).await {
            Ok(persisted) => persisted,
            Err(err) => {
                tracing::warn!(
                    tx_id = %tx_id,
                    %err,
                    "transação confirmada no kernel, mas a persistência em disco falhou (persistedToDisk=false)"
                );
                false
            }
        };

        {
            let mut guard = self.active.lock().await;
            if let Some(w) = guard.take() {
                w.cancel.cancel();
            }
        }
        Self::cleanup_record(&pending_path, &record).await;
        Ok(persisted)
    }

    /// Reverte imediatamente a transação pendente para o backup salvo.
    ///
    /// # Errors
    ///
    /// Transação inexistente ou erro ao reaplicar o backup.
    pub async fn rollback(&self, tx_id: Uuid) -> Result<Option<String>, String> {
        let _tx_guard = self.tx_lock.lock().await;
        let pending_path = self.pending_path();
        let raw = tokio::fs::read_to_string(&pending_path)
            .await
            .map_err(|_| format!("nenhuma transação pendente para rollback ({tx_id})"))?;
        let record: PendingTxRecord = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        if record.tx_id != tx_id {
            return Err(format!(
                "txId divergente: pendente {} vs solicitado {tx_id}",
                record.tx_id
            ));
        }

        // Restaura no kernel ANTES de cancelar o watchdog para não deixar a transação
        // desprotegida em caso de falha transitória de restauração.
        Self::restore_record(self.runner.as_ref(), &record).await?;

        {
            let mut guard = self.active.lock().await;
            if let Some(w) = guard.take() {
                w.cancel.cancel();
            }
        }
        Self::cleanup_record(&pending_path, &record).await;

        let restored_hash = self
            .runner
            .list_ruleset_json()
            .await
            .ok()
            .and_then(|j| parse_nft_json(&j).ok())
            .map(|d| compute_managed_state_hash(&d));
        Ok(restored_hash)
    }

    async fn persist_script(&self, script: &str) -> Result<bool, String> {
        let Some(path) = self.persist_path.as_ref() else {
            return Ok(false);
        };
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("falha ao criar diretório persistente: {e}"))?;
        }
        let tmp = path.with_extension("nft.tmp");
        tokio::fs::write(&tmp, script.as_bytes())
            .await
            .map_err(|e| format!("falha ao gravar arquivo persistente: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o640)).await;
        }
        tokio::fs::rename(&tmp, path)
            .await
            .map_err(|e| format!("falha ao trocar arquivo persistente: {e}"))?;
        Ok(true)
    }

    async fn restore_record(
        runner: &dyn NftRunner,
        record: &PendingTxRecord,
    ) -> Result<(), String> {
        if !record.had_previous_table {
            return runner
                .apply_script("table inet netmonitor_fw {}\ndelete table inet netmonitor_fw\n")
                .await;
        }
        let backup = tokio::fs::read_to_string(&record.backup_path)
            .await
            .map_err(|e| format!("falha ao ler backup {:?}: {e}", record.backup_path))?;
        runner.apply_script(&backup).await
    }

    async fn cleanup_record(pending_path: &Path, record: &PendingTxRecord) {
        let _ = tokio::fs::remove_file(pending_path).await;
        let _ = tokio::fs::remove_file(&record.backup_path).await;
        let _ = tokio::fs::remove_file(&record.staged_script_path).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use super::*;
    use crate::{
        driver::TargetEnvironmentMeta,
        model::{IpFamily, QuickBlockDirection},
    };

    const GOOD_NFT: &str = "table inet netmonitor_fw {}\nflush table inet netmonitor_fw\ntable inet netmonitor_fw {\n    chain management_guard_in {}\n    chain management_guard_out {}\n}\n";

    #[derive(Default)]
    struct MockNft {
        applied: StdMutex<Vec<String>>,
        current_text: StdMutex<Option<String>>,
    }

    #[async_trait::async_trait]
    impl NftRunner for MockNft {
        async fn probe_environment(&self) -> TargetEnvironmentMeta {
            TargetEnvironmentMeta::default()
        }
        async fn list_ruleset_json(&self) -> Result<String, String> {
            Ok("{\"nftables\":[]}".into())
        }
        async fn list_managed_table_json(&self) -> Result<String, String> {
            Ok("{\"nftables\":[]}".into())
        }
        async fn list_managed_table_text(&self) -> Result<Option<String>, String> {
            Ok(self.current_text.lock().expect("lock").clone())
        }
        async fn check_script(&self, _script: &str) -> Result<(), String> {
            Ok(())
        }
        async fn apply_script(&self, script: &str) -> Result<(), String> {
            self.applied.lock().expect("lock").push(script.to_string());
            *self.current_text.lock().expect("lock") = Some(script.to_string());
            Ok(())
        }
        async fn mutate_quick_block(
            &self,
            _family: IpFamily,
            _direction: QuickBlockDirection,
            _element: &str,
            _timeout_secs: Option<u32>,
            _remove: bool,
        ) -> Result<(), String> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn commit_confirm_auto_rollback_dispara_quando_nao_confirmado() {
        let dir = tempfile::tempdir().expect("tmp");
        let persist = dir.path().join("etc/nftables.d/netmonitor.nft");
        let mock = Arc::new(MockNft {
            applied: StdMutex::new(Vec::new()),
            current_text: StdMutex::new(Some("table inet netmonitor_fw {\n    # antigo\n}".into())),
        });
        let mgr = CommitConfirmManager::new(mock.clone(), dir.path(), Some(persist.clone()))
            .with_timeout_override(Duration::from_millis(40));

        let tx_id = Uuid::new_v4();
        mgr.apply(tx_id, GOOD_NFT, "", Some(60))
            .await
            .expect("apply");
        assert!(!persist.exists(), "não deve persistir antes do confirm");

        tokio::time::sleep(Duration::from_millis(120)).await;
        let applied = mock.applied.lock().expect("lock").clone();
        assert_eq!(applied.len(), 2, "deve ter aplicado e depois revertido");
        assert!(applied[1].contains("# antigo"));
        assert!(!persist.exists());
    }

    #[tokio::test]
    async fn confirm_cancela_watchdog_e_persiste_em_disco() {
        let dir = tempfile::tempdir().expect("tmp");
        let persist = dir.path().join("etc/nftables.d/netmonitor.nft");
        let mock = Arc::new(MockNft::default());
        let mgr = CommitConfirmManager::new(mock.clone(), dir.path(), Some(persist.clone()))
            .with_timeout_override(Duration::from_millis(80));

        let tx_id = Uuid::new_v4();
        mgr.apply(tx_id, GOOD_NFT, "", Some(60))
            .await
            .expect("apply");
        assert!(mgr.confirm(tx_id).await.expect("confirm"));

        tokio::time::sleep(Duration::from_millis(130)).await;
        assert_eq!(mock.applied.lock().expect("lock").len(), 1);
        assert!(persist.exists());
    }

    #[tokio::test]
    async fn recover_on_startup_reverte_pending_orfao_apos_crash() {
        let dir = tempfile::tempdir().expect("tmp");
        let mock = Arc::new(MockNft::default());
        let fw_dir = dir.path().join("firewall");
        std::fs::create_dir_all(&fw_dir).expect("mkdir");
        let tx_id = Uuid::new_v4();
        let bak = fw_dir.join(format!("backup-{tx_id}.nft"));
        let staged = fw_dir.join(format!("staged-{tx_id}.nft"));
        std::fs::write(&bak, "# restaurado-no-boot\n").expect("bak");
        std::fs::write(&staged, GOOD_NFT).expect("staged");
        let rec = PendingTxRecord {
            tx_id,
            deadline_unix: 0,
            backup_path: bak.clone(),
            staged_script_path: staged,
            had_previous_table: true,
        };
        std::fs::write(
            fw_dir.join(PENDING_FILE),
            serde_json::to_string(&rec).expect("json"),
        )
        .expect("pending");

        let mgr = CommitConfirmManager::new(mock.clone(), dir.path(), None);
        mgr.recover_on_startup().await;

        let applied = mock.applied.lock().expect("lock").clone();
        assert_eq!(applied, vec!["# restaurado-no-boot\n"]);
        assert!(!fw_dir.join(PENDING_FILE).exists());
        assert!(!bak.exists());
    }

    #[tokio::test]
    async fn recusa_base_hash_divergente_e_script_com_flush_ruleset() {
        let dir = tempfile::tempdir().expect("tmp");
        let mock = Arc::new(MockNft::default());
        let mgr = CommitConfirmManager::new(mock, dir.path(), None);

        let err_scope = mgr
            .apply(Uuid::new_v4(), "flush ruleset\n", "", None)
            .await
            .expect_err("flush ruleset");
        assert!(err_scope.contains("flush ruleset"));

        let err_drift = mgr
            .apply(Uuid::new_v4(), GOOD_NFT, "hash_errado", None)
            .await
            .expect_err("drift");
        assert!(err_drift.contains("drift_detected"));
    }

    #[derive(Default)]
    struct FlakyPostInspectNft {
        applied: StdMutex<Vec<String>>,
        current_text: StdMutex<Option<String>>,
        fail_next_list_json: StdMutex<bool>,
        apply_delay_ms: u64,
    }

    #[async_trait::async_trait]
    impl NftRunner for FlakyPostInspectNft {
        async fn probe_environment(&self) -> TargetEnvironmentMeta {
            TargetEnvironmentMeta::default()
        }
        async fn list_ruleset_json(&self) -> Result<String, String> {
            let mut fail = self.fail_next_list_json.lock().expect("lock");
            if *fail {
                *fail = false;
                return Err("falha simulada pós-apply".into());
            }
            Ok("{\"nftables\":[]}".into())
        }
        async fn list_managed_table_json(&self) -> Result<String, String> {
            Ok("{\"nftables\":[]}".into())
        }
        async fn list_managed_table_text(&self) -> Result<Option<String>, String> {
            Ok(self.current_text.lock().expect("lock").clone())
        }
        async fn check_script(&self, _script: &str) -> Result<(), String> {
            if self.apply_delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.apply_delay_ms)).await;
            }
            Ok(())
        }
        async fn apply_script(&self, script: &str) -> Result<(), String> {
            self.applied.lock().expect("lock").push(script.to_string());
            *self.current_text.lock().expect("lock") = Some(script.to_string());
            Ok(())
        }
        async fn mutate_quick_block(
            &self,
            _family: IpFamily,
            _direction: QuickBlockDirection,
            _element: &str,
            _timeout_secs: Option<u32>,
            _remove: bool,
        ) -> Result<(), String> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn falha_pos_apply_reverte_imediatamente_e_applies_concorrentes_serializam() {
        // 1. Se `list_ruleset_json` falhar após `apply_script`, o backup é restaurado.
        let dir = tempfile::tempdir().expect("tmp");
        let flaky = Arc::new(FlakyPostInspectNft {
            applied: StdMutex::new(Vec::new()),
            current_text: StdMutex::new(Some(
                "table inet netmonitor_fw {\n    # anterior\n}".into(),
            )),
            fail_next_list_json: StdMutex::new(true),
            apply_delay_ms: 0,
        });
        let mgr = CommitConfirmManager::new(flaky.clone(), dir.path(), None);
        let err = mgr
            .apply(Uuid::new_v4(), GOOD_NFT, "", Some(60))
            .await
            .expect_err("falha pós-apply");
        assert!(err.contains("rollback acionado"));
        let applied = flaky.applied.lock().expect("lock").clone();
        assert_eq!(applied.len(), 2, "deve aplicar e reverter imediatamente");
        assert!(applied[1].contains("# anterior"));
        assert!(!dir.path().join("firewall").join(PENDING_FILE).exists());

        // 2. Dois `apply` concorrentes: exatamente um vence, o segundo falha sem sobrescrever `pending.json`.
        let dir2 = tempfile::tempdir().expect("tmp2");
        let slow = Arc::new(FlakyPostInspectNft {
            applied: StdMutex::new(Vec::new()),
            current_text: StdMutex::new(None),
            fail_next_list_json: StdMutex::new(false),
            apply_delay_ms: 35,
        });
        let mgr2 = Arc::new(
            CommitConfirmManager::new(slow, dir2.path(), None)
                .with_timeout_override(Duration::from_secs(10)),
        );
        let tx1 = Uuid::new_v4();
        let tx2 = Uuid::new_v4();
        let (r1, r2) = tokio::join!(
            mgr2.apply(tx1, GOOD_NFT, "", Some(60)),
            mgr2.apply(tx2, GOOD_NFT, "", Some(60))
        );
        assert!(
            r1.is_ok() ^ r2.is_ok(),
            "exatamente um apply concorrente deve vencer: r1={r1:?}, r2={r2:?}"
        );
        let winner = if r1.is_ok() { tx1 } else { tx2 };
        mgr2.rollback(winner).await.expect("rollback winner");
    }
}
