//! Camada de E/S remota do driver OpenWrt (`fw4`/`uci`) via [`SshExecutor`].
//!
//! Em produção, o [`SshExecutor`] em [`TargetHandle`] delega a
//! `DeviceAccess::exec_ssh(device_id, ...)` (chave dedicada Dropbear + TOFU,
//! ADR 016); em testes unitários recebe um `FakeSshExecutor`.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use chrono::{Duration, Utc};
use netmonitor_core::shared::{
    errors::{AppError, AppResult},
    shell_escape::escape_uci,
};
use uuid::Uuid;

use crate::{
    driver::{
        ApplyMode, ApplyPlan, ApplyReceipt, ArtifactFormat, ConfirmReceipt, DiagnosticSeverity,
        DriverDiagnostic, DriverDiagnosticCode, DryRunResult, QuickBlockEntry, QuickBlockReceipt,
        QuickBlockRef, RawObservedSnapshot, RenderedArtifact, RollbackReceipt, SshExecOutput,
        SshExecutor, TargetEnvironmentMeta, TargetHandle,
    },
    model::{DriverKind, IpFamily, QuickBlockDirection},
};

use super::{
    parser::{
        extract_openwrt_interfaces, parse_openwrt_release, parse_uci_show, AUX_FW4_BINARIES,
        AUX_NET_DUMP, AUX_NFT_FW4, AUX_PENDING_TX, AUX_RELEASE, AUX_UCI_CHANGES, AUX_UCI_NETWORK,
    },
    uci::{
        compute_managed_state_hash, LOADFILE_DIR, NFT_FW4_TABLE, QB_IN_V4, QB_IN_V6, QB_OUT_V4,
        QB_OUT_V6, SETS_LOADFILE_DIR,
    },
};

const SSH_INSPECT_TIMEOUT_MS: u64 = 15_000;
const SSH_MUTATION_TIMEOUT_MS: u64 = 25_000;
const PERSISTENT_QUICK_BLOCK_MIN_TTL_SECS: u32 = 86_400; // 24 h
const UCI_HEREDOC_MARKER: &str = "__NM_UCI_EOF__";
const LOADFILE_HEREDOC_MARKER: &str = "__NM_LF_EOF__";

/// Teto seguro por comando SSH `exec` no Dropbear (OpenWrt impõe `MAX_CMD_LEN` ~9000 B).
/// Comandos acima deste teto são gravados em `/tmp/nm-fw-script-<id>.sh` em chunks `< 4 KiB`
/// via `printf '%s'` POSIX (sem depender de `base64` no BusyBox) e executados com `sh`.
pub const MAX_SSH_CMD_BYTES: usize = 3_800;

/// Coleta leve somente-leitura para validar trava otimista (`base_state_hash`)
/// e ausência de alterações UCI pendentes imediatamente antes do `apply`.
const OPENWRT_PREFLIGHT_HASH_COMMAND: &str = concat!(
    "printf '===UCI_CHANGES===\\n'; uci changes firewall 2>/dev/null; ",
    "printf '===FILE_HASH===\\n'; sha256sum /etc/config/firewall 2>/dev/null | awk '{print $1}'; ",
    "printf '===UCI_FIREWALL===\\n'; uci -X show firewall 2>/dev/null"
);

/// Comando POSIX estritamente somente-leitura para coleta completa em uma chamada SSH.
pub const OPENWRT_INSPECT_COMMAND: &str = concat!(
    "printf '===RELEASE===\\n'; cat /etc/openwrt_release 2>/dev/null; ",
    "printf '===FW4===\\n'; command -v fw4 2>/dev/null; command -v nft 2>/dev/null; command -v ubus 2>/dev/null; ",
    "printf '===UCI_CHANGES===\\n'; uci changes firewall 2>/dev/null; ",
    "printf '===UCI_FIREWALL===\\n'; uci -X show firewall 2>/dev/null; ",
    "printf '===UCI_NETWORK===\\n'; uci -X show network 2>/dev/null; ",
    "printf '===NET_DUMP===\\n'; ubus call network.interface dump 2>/dev/null; ",
    "printf '===NFT_FW4===\\n'; nft -j list table inet fw4 2>/dev/null; ",
    "printf '===PENDING_TX===\\n'; cat /tmp/nm-fw-tx/pending.json 2>/dev/null"
);

fn require_ssh(target: &TargetHandle) -> AppResult<&dyn SshExecutor> {
    target.ssh.as_deref().ok_or_else(|| {
        AppError::business_rule("Transporte SSH ausente no TargetHandle para o alvo OpenWrt.")
    })
}

/// Coleta o estado vivo do roteador OpenWrt em uma única chamada SSH delimitada.
pub async fn inspect_remote(target: &TargetHandle) -> AppResult<RawObservedSnapshot> {
    let ssh = require_ssh(target)?;
    let out = ssh
        .exec(OPENWRT_INSPECT_COMMAND, SSH_INSPECT_TIMEOUT_MS)
        .await?;
    let sections = split_delimited_sections(&out.stdout);

    let release_raw = sections.get("RELEASE").cloned().unwrap_or_default();
    let fw4_bins = sections.get("FW4").cloned().unwrap_or_default();
    let uci_changes = sections.get("UCI_CHANGES").cloned().unwrap_or_default();
    let uci_firewall = sections.get("UCI_FIREWALL").cloned().unwrap_or_default();
    let uci_network = sections.get("UCI_NETWORK").cloned().unwrap_or_default();
    let net_dump = sections.get("NET_DUMP").cloned().unwrap_or_default();
    let nft_fw4 = sections.get("NFT_FW4").cloned().unwrap_or_default();
    let pending_tx = sections.get("PENDING_TX").cloned().unwrap_or_default();

    let has_fw4 = fw4_bins
        .lines()
        .any(|l| l.trim().ends_with("/fw4") || l.trim() == "fw4");
    let os_version = parse_openwrt_release(&release_raw);
    let interfaces = extract_openwrt_interfaces(&net_dump, &uci_network);
    let wireguard_interfaces: Vec<String> = interfaces
        .iter()
        .filter(|i| i.starts_with("wg"))
        .cloned()
        .collect();

    let mut auxiliary = BTreeMap::new();
    auxiliary.insert(AUX_RELEASE.to_owned(), release_raw);
    auxiliary.insert(AUX_FW4_BINARIES.to_owned(), fw4_bins);
    auxiliary.insert(AUX_UCI_CHANGES.to_owned(), uci_changes);
    auxiliary.insert(AUX_UCI_NETWORK.to_owned(), uci_network);
    auxiliary.insert(AUX_NET_DUMP.to_owned(), net_dump);
    auxiliary.insert(AUX_NFT_FW4.to_owned(), nft_fw4);
    if !pending_tx.trim().is_empty() {
        auxiliary.insert(AUX_PENDING_TX.to_owned(), pending_tx);
    }

    Ok(RawObservedSnapshot {
        captured_at: Utc::now(),
        driver: DriverKind::OpenwrtFw4,
        payload: uci_firewall,
        auxiliary,
        environment: TargetEnvironmentMeta {
            target_id: target.target_id,
            os_version,
            firewall_backend_version: Some(if has_fw4 { "fw4" } else { "fw3" }.to_owned()),
            interfaces,
            wireguard_interfaces,
            ipv6_enabled: true,
            ..TargetEnvironmentMeta::default()
        },
    })
}

/// Executa `dry_run` real no roteador sem gravar na flash nem recarregar o kernel:
/// staging em `/tmp/.uci` via `uci batch` → `fw4 check` → `fw4 print` → `trap uci revert`.
pub async fn dry_run_remote(target: &TargetHandle, plan: &ApplyPlan) -> AppResult<DryRunResult> {
    if plan.has_blockers() {
        return Ok(DryRunResult {
            ok: false,
            native_validated: false,
            diagnostics: plan.blockers.clone(),
            extra_artifacts: Vec::new(),
            raw_output: Some("Plano contém bloqueios; dry-run remoto não executado.".to_owned()),
        });
    }

    let uci_batch = extract_uci_batch(plan)?;
    let loadfiles = extract_loadfile_artifacts(plan)?;
    let ssh = require_ssh(target)?;
    let cmd = build_dry_run_command_with_loadfiles(&uci_batch, &loadfiles)?;
    let out = exec_script_chunked(ssh, &cmd, SSH_MUTATION_TIMEOUT_MS).await?;

    if out.stderr.contains("NM_ERR:uncommitted_uci_changes")
        || out.stdout.contains("NM_ERR:uncommitted_uci_changes")
    {
        return Ok(DryRunResult {
            ok: false,
            native_validated: false,
            diagnostics: vec![DriverDiagnostic {
                code: DriverDiagnosticCode::OpenwrtUncommittedUciChanges,
                severity: DiagnosticSeverity::Blocker,
                item_id: None,
                field: None,
                message: "Há alterações UCI não commitadas em 'firewall' no roteador. Confirme ou reverta antes do dry-run.".to_owned(),
                fallback_behavior: None,
            }],
            extra_artifacts: Vec::new(),
            raw_output: Some(format!("{}\n{}", out.stdout, out.stderr).trim().to_owned()),
        });
    }

    let exit_code = out.exit_code.unwrap_or(0);
    let exit_ok = exit_code == 0;
    let sections = split_delimited_sections(&out.stdout);
    let mut extra_artifacts = Vec::new();
    if let Some(nft_compiled) = sections.get("FW4_PRINT").filter(|s| !s.trim().is_empty()) {
        extra_artifacts.push(RenderedArtifact {
            format: ArtifactFormat::NftablesCompiled,
            filename: "openwrt-fw4-compiled.nft".to_owned(),
            content: nft_compiled.clone(),
            unified_diff: None,
        });
    }

    let raw_combined = if out.stderr.trim().is_empty() {
        sections
            .get("FW4_CHECK")
            .cloned()
            .unwrap_or_else(|| out.stdout.clone())
    } else {
        format!("{}\n{}", out.stdout, out.stderr).trim().to_owned()
    };

    let fw4_missing = !exit_ok && is_fw4_missing(exit_code, &out.stdout, &out.stderr);
    // Retorna apenas diagnósticos novos produzidos pelo dry-run remoto (sem
    // recopiar `plan.warnings`, evitando duplicação em `services/plan.rs`).
    let diagnostics = if fw4_missing {
        vec![DriverDiagnostic {
            code: DriverDiagnosticCode::OpenwrtLegacyFw3,
            severity: DiagnosticSeverity::Blocker,
            item_id: None,
            field: None,
            message: "Binário `fw4` não encontrado no roteador; OpenWrt legado (fw3 / ≤ 21.02) não é suportado.".to_owned(),
            fallback_behavior: None,
        }]
    } else {
        Vec::new()
    };

    Ok(DryRunResult {
        ok: exit_ok,
        native_validated: !fw4_missing,
        diagnostics,
        extra_artifacts,
        raw_output: Some(raw_combined),
    })
}

/// Aplica o plano no roteador OpenWrt com `fw4 check` prévio, backup local e
/// watchdog POSIX autônomo desacoplado de SIGHUP no modo `CommitConfirm`.
pub async fn apply_remote(
    target: &TargetHandle,
    plan: &ApplyPlan,
    mode: ApplyMode,
) -> AppResult<ApplyReceipt> {
    if plan.has_blockers() {
        return Err(AppError::business_rule(
            "O plano possui bloqueios ativos e não pode ser aplicado.",
        ));
    }

    let uci_batch = extract_uci_batch(plan)?;
    let loadfiles = extract_loadfile_artifacts(plan)?;
    let ssh = require_ssh(target)?;
    let tx_id = Uuid::new_v4();

    // Trava otimista no roteador: valida `plan.base_state_hash` contra o estado
    // UCI comitado vivo antes de qualquer mutação para impedir sobrescrita
    // silenciosa de alterações feitas via LuCI/SSH entre `plan` e `apply`.
    let expected_file_sha256 = verify_live_base_state_hash(ssh, &plan.base_state_hash).await?;

    let (timeout_secs, auto_rollback_armed) = match mode {
        ApplyMode::CommitConfirm { timeout_secs } => (Some(timeout_secs.clamp(15, 300)), true),
        ApplyMode::Immediate => (None, false),
    };

    let cmd = build_apply_command_with_file_guard(
        tx_id,
        &uci_batch,
        &loadfiles,
        timeout_secs,
        expected_file_sha256.as_deref(),
    )?;
    let out = exec_script_chunked(ssh, &cmd, SSH_MUTATION_TIMEOUT_MS).await?;

    if out.stderr.contains("NM_ERR:uncommitted_uci_changes")
        || out.stdout.contains("NM_ERR:uncommitted_uci_changes")
    {
        return Err(AppError::conflict(
            "Alterações UCI não commitadas detectadas no roteador OpenWrt.",
        ));
    }
    if out.stderr.contains("NM_ERR:state_hash_mismatch")
        || out.stdout.contains("NM_ERR:state_hash_mismatch")
    {
        return Err(AppError::conflict(
            "O arquivo /etc/config/firewall foi alterado no roteador durante o apply. Reinspecione e tente novamente.",
        ));
    }
    if out.exit_code.unwrap_or(0) != 0 {
        return Err(AppError::business_rule(format!(
            "Falha ao aplicar configuração no OpenWrt (código {:?}): {}",
            out.exit_code,
            format!("{}\n{}", out.stdout, out.stderr).trim()
        )));
    }

    let now = Utc::now();
    let confirm_deadline = timeout_secs.map(|s| now + Duration::seconds(i64::from(s)));

    Ok(ApplyReceipt {
        transaction_id: tx_id,
        revision_id: plan.revision_id,
        applied_at: now,
        state_hash: plan.desired_hash.clone(),
        confirm_deadline,
        remaining_secs: timeout_secs,
        server_now: now,
        auto_rollback_armed,
    })
}

/// Confirma a transação `tx_id`, removendo o marcador `pending` e encerrando
/// o PID do watchdog POSIX local.
pub async fn confirm_remote(target: &TargetHandle, tx_id: Uuid) -> AppResult<ConfirmReceipt> {
    let ssh = require_ssh(target)?;
    let cmd = build_confirm_command(tx_id);
    let out = exec_script_chunked(ssh, &cmd, SSH_INSPECT_TIMEOUT_MS).await?;
    if out.exit_code.unwrap_or(0) != 0 {
        return Err(AppError::business_rule(format!(
            "Falha ao confirmar transação {tx_id} no OpenWrt: {}",
            out.stderr.trim()
        )));
    }
    Ok(ConfirmReceipt {
        transaction_id: tx_id,
        confirmed_at: Utc::now(),
        persisted_to_disk: true,
    })
}

/// Reverte imediatamente a transação `tx_id` restaurando o backup salvo antes do `apply`.
pub async fn rollback_remote(target: &TargetHandle, tx_id: Uuid) -> AppResult<RollbackReceipt> {
    let ssh = require_ssh(target)?;
    let cmd = build_rollback_command(tx_id);
    let out = exec_script_chunked(ssh, &cmd, SSH_MUTATION_TIMEOUT_MS).await?;
    if out.exit_code.unwrap_or(0) != 0 {
        return Err(AppError::business_rule(format!(
            "Falha ao reverter transação {tx_id} no OpenWrt: {}",
            out.stderr.trim()
        )));
    }
    Ok(RollbackReceipt {
        transaction_id: tx_id,
        rolled_back_at: Utc::now(),
        restored_state_hash: None,
    })
}

/// Bloqueio O(1) via `nft add element inet fw4 nm_qb_{in,out}_{v4,v6}` sem `fw4 reload`.
/// Para TTL permanente ou >= 24 h, persiste atomicamente no `loadfile` correspondente.
pub async fn quick_block_remote(
    target: &TargetHandle,
    entry: &QuickBlockEntry,
) -> AppResult<QuickBlockReceipt> {
    let normalized_cidr = validate_cidr_or_ip(&entry.cidr, entry.family)?;
    let (set_name, loadfile) = resolve_quick_block_set(entry.family, entry.direction)?;
    let persist = entry
        .timeout_secs
        .map(|t| t >= PERSISTENT_QUICK_BLOCK_MIN_TTL_SECS)
        .unwrap_or(true);

    let ssh = require_ssh(target)?;
    let cmd = build_quick_block_command(
        set_name,
        loadfile,
        &normalized_cidr,
        entry.timeout_secs,
        persist,
        false,
    );
    let out = ssh.exec(&cmd, SSH_INSPECT_TIMEOUT_MS).await?;
    if out.exit_code.unwrap_or(0) != 0 {
        return Err(AppError::business_rule(format!(
            "Falha ao aplicar bloqueio rápido no OpenWrt ({set_name}): {}",
            out.stderr.trim()
        )));
    }
    Ok(QuickBlockReceipt {
        block_id: entry.block_id,
        applied_at: Utc::now(),
        native_timeout: entry.timeout_secs.is_some(),
    })
}

/// Remove um bloqueio rápido O(1) tanto do set `nft` vivo quanto do `loadfile`.
pub async fn quick_unblock_remote(
    target: &TargetHandle,
    reference: &QuickBlockRef,
) -> AppResult<()> {
    let normalized_cidr = validate_cidr_or_ip(&reference.cidr, reference.family)?;
    let (set_name, loadfile) = resolve_quick_block_set(reference.family, reference.direction)?;

    let ssh = require_ssh(target)?;
    let cmd = build_quick_block_command(set_name, loadfile, &normalized_cidr, None, true, true);
    let out = ssh.exec(&cmd, SSH_INSPECT_TIMEOUT_MS).await?;
    if out.exit_code.unwrap_or(0) != 0 {
        return Err(AppError::business_rule(format!(
            "Falha ao remover bloqueio rápido no OpenWrt ({set_name}): {}",
            out.stderr.trim()
        )));
    }
    Ok(())
}

/// Mapeia `(family, direction)` para um dos 4 sets fixos (enum fechado — zero nome livre).
pub fn resolve_quick_block_set(
    family: IpFamily,
    direction: QuickBlockDirection,
) -> AppResult<(&'static str, &'static str)> {
    match (family, direction) {
        (IpFamily::Ipv4, QuickBlockDirection::Ingress) => {
            Ok((QB_IN_V4, "/etc/netmonitor/fw-qb-in-v4.txt"))
        }
        (IpFamily::Ipv6, QuickBlockDirection::Ingress) => {
            Ok((QB_IN_V6, "/etc/netmonitor/fw-qb-in-v6.txt"))
        }
        (IpFamily::Ipv4, QuickBlockDirection::Egress) => {
            Ok((QB_OUT_V4, "/etc/netmonitor/fw-qb-out-v4.txt"))
        }
        (IpFamily::Ipv6, QuickBlockDirection::Egress) => {
            Ok((QB_OUT_V6, "/etc/netmonitor/fw-qb-out-v6.txt"))
        }
        (IpFamily::Any, _) => Err(AppError::business_rule(
            "Bloqueio rápido exige família explícita (ipv4 ou ipv6).",
        )),
    }
}

/// Valida rigorosamente IP ou CIDR contra injeção antes de interpolar no `nft` / shell.
pub fn validate_cidr_or_ip(raw: &str, expected_family: IpFamily) -> AppResult<String> {
    let trimmed = raw.trim();
    if let Ok(net) = trimmed.parse::<ipnet::IpNet>() {
        match (expected_family, net) {
            (IpFamily::Ipv4, ipnet::IpNet::V6(_)) | (IpFamily::Ipv6, ipnet::IpNet::V4(_)) => {
                return Err(AppError::business_rule(format!(
                    "CIDR '{trimmed}' não corresponde à família informada ({expected_family:?})."
                )));
            }
            _ => return Ok(net.to_string()),
        }
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        match (expected_family, ip) {
            (IpFamily::Ipv4, IpAddr::V6(_)) | (IpFamily::Ipv6, IpAddr::V4(_)) => {
                return Err(AppError::business_rule(format!(
                    "IP '{trimmed}' não corresponde à família informada ({expected_family:?})."
                )));
            }
            _ => return Ok(ip.to_string()),
        }
    }
    Err(AppError::business_rule(format!(
        "Endereço IP ou CIDR inválido para bloqueio rápido: '{trimmed}'."
    )))
}

fn is_fw4_missing(exit_code: i32, stdout: &str, stderr: &str) -> bool {
    if exit_code == 127 {
        return true;
    }
    let lower_err = stderr.to_ascii_lowercase();
    let lower_out = stdout.to_ascii_lowercase();
    (lower_err.contains("fw4") && lower_err.contains("not found"))
        || (lower_out.contains("fw4") && lower_out.contains("not found"))
}

fn validate_uci_batch_for_heredoc(uci_batch: &str) -> AppResult<String> {
    if uci_batch.contains(UCI_HEREDOC_MARKER) {
        return Err(AppError::business_rule(
            "Lote UCI inválido: contém delimitador reservado de heredoc.",
        ));
    }
    if uci_batch.is_empty() || uci_batch.ends_with('\n') {
        Ok(uci_batch.to_owned())
    } else {
        Ok(format!("{uci_batch}\n"))
    }
}

fn validate_loadfile_artifact(path: &str, content: &str) -> AppResult<(String, String)> {
    let required_prefix = format!("{SETS_LOADFILE_DIR}/");
    let rel = path.strip_prefix(&required_prefix).ok_or_else(|| {
        AppError::business_rule(format!(
            "Caminho de loadfile fora do diretório permitido ({SETS_LOADFILE_DIR}/): '{path}'."
        ))
    })?;
    if rel.is_empty()
        || path.contains("..")
        || path.contains('\'')
        || path.contains('\n')
        || path.contains('\r')
        || path.contains('\0')
        || path.chars().any(char::is_whitespace)
    {
        return Err(AppError::business_rule(format!(
            "Caminho de loadfile inválido ou inseguro: '{path}'."
        )));
    }
    if content.contains(LOADFILE_HEREDOC_MARKER) {
        return Err(AppError::business_rule(format!(
            "Conteúdo de loadfile '{path}' contém delimitador reservado de heredoc."
        )));
    }
    let normalized_content = if content.is_empty() || content.ends_with('\n') {
        content.to_owned()
    } else {
        format!("{content}\n")
    };
    Ok((path.to_owned(), normalized_content))
}

/// Divide um script shell grande em comandos curtos POSIX (`<= max_cmd_bytes`)
/// que gravam o conteúdo em `remote_path` via `printf '%s' '...' >> '<path>'`,
/// sem depender de `base64` no BusyBox e sem estourar `MAX_CMD_LEN` (~9000 B) do Dropbear.
pub fn build_chunked_upload_commands(
    remote_path: &str,
    script: &str,
    max_cmd_bytes: usize,
) -> AppResult<Vec<String>> {
    if script.contains('\0') {
        return Err(AppError::business_rule(
            "Script remoto inválido: contém byte NUL.",
        ));
    }
    if !remote_path.starts_with("/tmp/nm-fw-script-")
        || !remote_path.ends_with(".sh")
        || remote_path.contains("..")
        || remote_path.contains('\'')
        || remote_path.chars().any(char::is_whitespace)
    {
        return Err(AppError::business_rule(format!(
            "Caminho temporário de script remoto inválido: '{remote_path}'."
        )));
    }

    let first_prefix = format!("umask 077; : > '{remote_path}'; printf '%s' '");
    let next_prefix = "printf '%s' '".to_owned();
    let suffix = format!("' >> '{remote_path}'");

    if max_cmd_bytes <= first_prefix.len() + suffix.len() + 16 {
        return Err(AppError::business_rule(
            "Limite de chunk SSH muito pequeno para o cabeçalho POSIX.",
        ));
    }

    let mut commands = Vec::new();
    let mut chars = script.chars().peekable();
    let mut is_first = true;

    while chars.peek().is_some() || is_first {
        let prefix = if is_first {
            &first_prefix
        } else {
            &next_prefix
        };
        let budget = max_cmd_bytes - prefix.len() - suffix.len();
        let mut escaped = String::with_capacity(budget.min(script.len() + 16));

        while let Some(&ch) = chars.peek() {
            let need = if ch == '\'' { 4 } else { ch.len_utf8() };
            if escaped.len() + need > budget {
                break;
            }
            chars.next();
            if ch == '\'' {
                escaped.push_str("'\\''");
            } else {
                escaped.push(ch);
            }
        }

        commands.push(format!("{prefix}{escaped}{suffix}"));
        is_first = false;
    }

    Ok(commands)
}

/// Executa um script no roteador respeitando o teto `MAX_SSH_CMD_BYTES` (< 4 KiB):
/// scripts curtos vão inline numa única chamada SSH; scripts maiores são enviados
/// em chunks via `printf '%s'` para `/tmp/nm-fw-script-<uuid>.sh`, executados com
/// `sh` e removidos no retorno (propagando o código de saída original).
async fn exec_script_chunked(
    ssh: &dyn SshExecutor,
    script: &str,
    timeout_ms: u64,
) -> AppResult<SshExecOutput> {
    if script.len() <= MAX_SSH_CMD_BYTES {
        return ssh.exec(script, timeout_ms).await;
    }

    let remote_path = format!("/tmp/nm-fw-script-{}.sh", Uuid::new_v4().simple());
    let upload_cmds = build_chunked_upload_commands(&remote_path, script, MAX_SSH_CMD_BYTES)?;

    for (idx, chunk_cmd) in upload_cmds.iter().enumerate() {
        let out = ssh.exec(chunk_cmd, SSH_INSPECT_TIMEOUT_MS).await;
        match out {
            Ok(res) if res.exit_code.unwrap_or(0) == 0 => {}
            Ok(res) => {
                let _ = ssh.exec(&format!("rm -f '{remote_path}'"), 5_000).await;
                return Err(AppError::business_rule(format!(
                    "Falha ao transferir chunk {}/{} do script no OpenWrt (código {:?}): {}",
                    idx + 1,
                    upload_cmds.len(),
                    res.exit_code,
                    res.stderr.trim()
                )));
            }
            Err(err) => {
                let _ = ssh.exec(&format!("rm -f '{remote_path}'"), 5_000).await;
                return Err(err);
            }
        }
    }

    let run_cmd = format!("rc=0; sh '{remote_path}' || rc=$?; rm -f '{remote_path}'; exit $rc");
    ssh.exec(&run_cmd, timeout_ms).await
}

pub fn build_dry_run_command(uci_batch: &str) -> AppResult<String> {
    build_dry_run_command_with_loadfiles(uci_batch, &[])
}

fn build_dry_run_command_with_loadfiles(
    uci_batch: &str,
    loadfiles: &[(String, String)],
) -> AppResult<String> {
    let safe_batch = validate_uci_batch_for_heredoc(uci_batch)?;
    let validated_loadfiles: Vec<(String, String)> = loadfiles
        .iter()
        .map(|(p, c)| validate_loadfile_artifact(p, c))
        .collect::<AppResult<Vec<_>>>()?;

    let mut script = String::new();
    script.push_str("set -e\n");
    script.push_str(
        "[ -z \"$(uci changes firewall)\" ] || { echo 'NM_ERR:uncommitted_uci_changes' >&2; exit 2; }\n",
    );
    script.push_str("_nm_created_dir=0\n");
    script.push_str("_nm_created_sets_dir=0\n");
    script.push_str("_nm_created_files=\"\"\n");
    script.push_str(&format!(
        "_nm_cleanup_dry_run() {{\n\
           for _f in $_nm_created_files; do rm -f \"$_f\" 2>/dev/null || true; done\n\
           [ \"$_nm_created_sets_dir\" = \"1\" ] && rmdir {SETS_LOADFILE_DIR} 2>/dev/null || true\n\
           [ \"$_nm_created_dir\" = \"1\" ] && rmdir {LOADFILE_DIR} 2>/dev/null || true\n\
         }}\n\
         trap 'uci revert firewall >/dev/null 2>&1 || true; _nm_cleanup_dry_run' EXIT\n"
    ));
    // Garante existência temporária dos 4 loadfiles de quick-block antes do 1º apply
    // (removidos no trap EXIT apenas se não existiam antes do dry-run).
    script.push_str(&format!(
        "if [ ! -d {LOADFILE_DIR} ]; then mkdir -p {LOADFILE_DIR}; _nm_created_dir=1; fi\n\
         for _f in {LOADFILE_DIR}/fw-qb-in-v4.txt {LOADFILE_DIR}/fw-qb-in-v6.txt \
           {LOADFILE_DIR}/fw-qb-out-v4.txt {LOADFILE_DIR}/fw-qb-out-v6.txt; do\n\
           if [ ! -f \"$_f\" ]; then : > \"$_f\"; _nm_created_files=\"$_nm_created_files $_f\"; fi\n\
         done\n"
    ));
    if !validated_loadfiles.is_empty() {
        script.push_str(&format!(
            "if [ ! -d {SETS_LOADFILE_DIR} ]; then mkdir -p {SETS_LOADFILE_DIR}; _nm_created_sets_dir=1; fi\n"
        ));
        for (path, content) in validated_loadfiles {
            let safe_path = escape_uci(&path);
            script.push_str(&format!(
                "if [ ! -f '{safe_path}' ]; then\n\
                   cat > '{safe_path}' <<'{LOADFILE_HEREDOC_MARKER}'\n\
                 {content}{LOADFILE_HEREDOC_MARKER}\n\
                   _nm_created_files=\"$_nm_created_files {safe_path}\"\n\
                 fi\n"
            ));
        }
    }
    script.push_str(&format!(
        "uci batch <<'{UCI_HEREDOC_MARKER}'\n\
         {safe_batch}\
         {UCI_HEREDOC_MARKER}\n\
         printf '===FW4_CHECK===\\n'\n\
         fw4 check\n\
         printf '===FW4_PRINT===\\n'\n\
         fw4 print\n"
    ));
    Ok(script)
}

async fn verify_live_base_state_hash(
    ssh: &dyn SshExecutor,
    expected_base_hash: &str,
) -> AppResult<Option<String>> {
    let trimmed = expected_base_hash.trim();
    if trimmed.is_empty() || trimmed == "initial" {
        return Ok(None);
    }

    let out = ssh
        .exec(OPENWRT_PREFLIGHT_HASH_COMMAND, SSH_INSPECT_TIMEOUT_MS)
        .await?;
    if out.exit_code.unwrap_or(0) != 0 {
        return Err(AppError::business_rule(format!(
            "Falha ao verificar estado UCI vivo antes do apply: {}",
            out.stderr.trim()
        )));
    }

    let sections = split_delimited_sections(&out.stdout);
    if sections
        .get("UCI_CHANGES")
        .is_some_and(|changes| !changes.trim().is_empty())
    {
        return Err(AppError::conflict(
            "Alterações UCI não commitadas detectadas no roteador OpenWrt.",
        ));
    }

    let live_uci = sections
        .get("UCI_FIREWALL")
        .map(String::as_str)
        .unwrap_or("");
    let live_doc = parse_uci_show(live_uci);
    let live_hash = compute_managed_state_hash(&live_doc, &BTreeSet::new());
    if live_hash != trimmed {
        return Err(AppError::conflict(format!(
            "Drift detectado no roteador OpenWrt antes do apply (esperado {trimmed}, observado {live_hash}). Reinspecione e gere um novo plano."
        )));
    }

    let file_hash = sections
        .get("FILE_HASH")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()));
    Ok(file_hash)
}

pub fn build_apply_command(
    tx_id: Uuid,
    uci_batch: &str,
    loadfiles: &[(String, String)],
    confirm_timeout_secs: Option<u32>,
) -> AppResult<String> {
    build_apply_command_with_file_guard(tx_id, uci_batch, loadfiles, confirm_timeout_secs, None)
}

fn build_apply_command_with_file_guard(
    tx_id: Uuid,
    uci_batch: &str,
    loadfiles: &[(String, String)],
    confirm_timeout_secs: Option<u32>,
    expected_file_sha256: Option<&str>,
) -> AppResult<String> {
    let safe_batch = validate_uci_batch_for_heredoc(uci_batch)?;
    let validated_loadfiles: Vec<(String, String)> = loadfiles
        .iter()
        .map(|(p, c)| validate_loadfile_artifact(p, c))
        .collect::<AppResult<Vec<_>>>()?;

    let tx_dir = format!("/tmp/nm-fw-tx/{tx_id}");
    let mut script = String::new();
    script.push_str("set -e\n");
    script.push_str(
        "[ -z \"$(uci changes firewall)\" ] || { echo 'NM_ERR:uncommitted_uci_changes' >&2; exit 2; }\n",
    );
    if let Some(file_sha) = expected_file_sha256 {
        if file_sha.len() == 64 && file_sha.chars().all(|c| c.is_ascii_hexdigit()) {
            script.push_str(&format!(
                "if command -v sha256sum >/dev/null 2>&1; then \
                   [ \"$(sha256sum /etc/config/firewall 2>/dev/null | awk '{{print $1}}')\" = '{file_sha}' ] || \
                   {{ echo 'NM_ERR:state_hash_mismatch' >&2; exit 3; }}; \
                 fi\n"
            ));
        }
    }
    script.push_str(&format!(
        "mkdir -p {LOADFILE_DIR} {SETS_LOADFILE_DIR} {tx_dir}\n"
    ));
    // Garante existência dos 4 arquivos loadfile de quick-block para o `fw4` nunca falhar.
    script.push_str(&format!(
        "touch {LOADFILE_DIR}/fw-qb-in-v4.txt {LOADFILE_DIR}/fw-qb-in-v6.txt \
         {LOADFILE_DIR}/fw-qb-out-v4.txt {LOADFILE_DIR}/fw-qb-out-v6.txt\n"
    ));
    // Backup local antes de tocar em `/etc/netmonitor/sets` ou `/etc/config/firewall`.
    script.push_str(&format!("cp /etc/config/firewall {tx_dir}/firewall.bak\n"));
    let has_sets_backup = !validated_loadfiles.is_empty();
    if has_sets_backup {
        script.push_str(&format!(
            "mkdir -p {tx_dir}/sets.bak\n\
             if [ -d {SETS_LOADFILE_DIR} ]; then cp -r {SETS_LOADFILE_DIR}/. {tx_dir}/sets.bak/ 2>/dev/null || true; fi\n"
        ));
    }

    for (path, content) in validated_loadfiles {
        let safe_path = escape_uci(&path);
        script.push_str(&format!(
            "cat > '{safe_path}.tmp' <<'{LOADFILE_HEREDOC_MARKER}'\n{content}{LOADFILE_HEREDOC_MARKER}\n\
             mv '{safe_path}.tmp' '{safe_path}'\n"
        ));
    }

    let restore_sets_snippet = if has_sets_backup {
        format!(
            "if [ -d {tx_dir}/sets.bak ]; then rm -rf {SETS_LOADFILE_DIR} && mkdir -p {SETS_LOADFILE_DIR} && cp -r {tx_dir}/sets.bak/. {SETS_LOADFILE_DIR}/ 2>/dev/null || true; fi; "
        )
    } else {
        String::new()
    };

    // Aplica em staging primeiro e roda `fw4 check` antes de tocar em `/etc/config/firewall`.
    script.push_str(&format!(
        "uci batch <<'{UCI_HEREDOC_MARKER}'\n{safe_batch}{UCI_HEREDOC_MARKER}\n\
         if ! fw4 check; then uci revert firewall; {restore_sets_snippet}rm -rf {tx_dir}; exit 1; fi\n"
    ));

    if let Some(timeout) = confirm_timeout_secs {
        // Watchdog POSIX local desacoplado de SIGHUP: restaura `firewall.bak` e `sets.bak` se `pending` continuar presente.
        script.push_str(&format!(
            "touch {tx_dir}/pending\n\
             printf '{{\"txId\":\"{tx_id}\",\"timeoutSecs\":{timeout}}}\\n' > /tmp/nm-fw-tx/pending.json\n\
             uci commit firewall\n\
             if ! fw4 reload; then \
               cp {tx_dir}/firewall.bak /etc/config/firewall; {restore_sets_snippet}fw4 reload; \
               rm -rf {tx_dir} /tmp/nm-fw-tx/pending.json; \
               exit 1; \
             fi\n\
             ( sleep {timeout}; \
               if [ -f {tx_dir}/pending ]; then \
                 cp {tx_dir}/firewall.bak /etc/config/firewall && \
                 {restore_sets_snippet}\
                 rm -rf {tx_dir} /tmp/nm-fw-tx/pending.json && \
                 fw4 reload; \
               fi ) </dev/null >/dev/null 2>&1 &\n\
             echo $! > {tx_dir}/pid\n"
        ));
    } else {
        script.push_str(&format!(
            "uci commit firewall\n\
             if ! fw4 reload; then \
               cp {tx_dir}/firewall.bak /etc/config/firewall; {restore_sets_snippet}fw4 reload; \
               rm -rf {tx_dir}; \
               exit 1; \
             fi\n\
             rm -rf {tx_dir}\n"
        ));
    }

    Ok(script)
}

#[must_use]
pub fn build_confirm_command(tx_id: Uuid) -> String {
    let tx_dir = format!("/tmp/nm-fw-tx/{tx_id}");
    format!(
        "set -e\n\
         [ -f {tx_dir}/pending ] || {{ echo 'NM_ERR:tx_not_pending' >&2; exit 1; }}\n\
         rm -f {tx_dir}/pending /tmp/nm-fw-tx/pending.json\n\
         if [ -f {tx_dir}/pid ]; then kill \"$(cat {tx_dir}/pid)\" 2>/dev/null || true; fi\n\
         rm -rf {tx_dir}\n"
    )
}

#[must_use]
pub fn build_rollback_command(tx_id: Uuid) -> String {
    let tx_dir = format!("/tmp/nm-fw-tx/{tx_id}");
    format!(
        "set -e\n\
         [ -f {tx_dir}/firewall.bak ] || {{ echo 'NM_ERR:rollback_backup_missing' >&2; exit 1; }}\n\
         rm -f {tx_dir}/pending /tmp/nm-fw-tx/pending.json\n\
         if [ -f {tx_dir}/pid ]; then kill \"$(cat {tx_dir}/pid)\" 2>/dev/null || true; fi\n\
         cp {tx_dir}/firewall.bak /etc/config/firewall\n\
         if [ -d {tx_dir}/sets.bak ]; then rm -rf {SETS_LOADFILE_DIR} && mkdir -p {SETS_LOADFILE_DIR} && cp -r {tx_dir}/sets.bak/. {SETS_LOADFILE_DIR}/ 2>/dev/null || true; fi\n\
         fw4 reload\n\
         rm -rf {tx_dir}\n"
    )
}

#[must_use]
pub fn build_quick_block_command(
    set_name: &str,
    loadfile: &str,
    cidr: &str,
    timeout_secs: Option<u32>,
    persist: bool,
    remove: bool,
) -> String {
    let mut lines = vec!["set -e".to_owned()];
    if remove {
        lines.push(format!(
            "nft delete element {NFT_FW4_TABLE} {set_name} '{{ {cidr} }}' 2>/dev/null || true"
        ));
        lines.push(format!(
            "if [ -f '{loadfile}' ]; then grep -vxF '{cidr}' '{loadfile}' > '{loadfile}.tmp' || true; mv '{loadfile}.tmp' '{loadfile}'; fi"
        ));
    } else {
        let elem = match timeout_secs {
            Some(secs) => format!("{cidr} timeout {secs}s"),
            None => cidr.to_owned(),
        };
        lines.push(format!(
            "nft add element {NFT_FW4_TABLE} {set_name} '{{ {elem} }}'"
        ));
        if persist {
            lines.push(format!(
                "mkdir -p {LOADFILE_DIR}; touch '{loadfile}'; \
                 grep -qxF '{cidr}' '{loadfile}' || echo '{cidr}' >> '{loadfile}'"
            ));
        }
    }
    format!("{}\n", lines.join("\n"))
}

fn extract_uci_batch(plan: &ApplyPlan) -> AppResult<String> {
    plan.rendered_artifacts
        .iter()
        .find(|a| a.format == ArtifactFormat::UciBatch && !a.filename.starts_with('/'))
        .map(|a| a.content.clone())
        .ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!(
                "ApplyPlan do OpenWrt não contém artefato UciBatch principal"
            ))
        })
}

fn extract_loadfile_artifacts(plan: &ApplyPlan) -> AppResult<Vec<(String, String)>> {
    plan.rendered_artifacts
        .iter()
        .filter(|a| a.format == ArtifactFormat::UciBatch && a.filename.starts_with('/'))
        .map(|a| validate_loadfile_artifact(&a.filename, &a.content))
        .collect()
}

/// Separa blocos delimitados por linhas `===NOME===` (mesmo idioma de `openwrt_adapter.rs`).
#[must_use]
pub fn split_delimited_sections(output: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::<String, String>::new();
    let mut current: Option<String> = None;

    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("===") {
            if let Some(name) = rest.strip_suffix("===") {
                if !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
                {
                    current = Some(name.to_owned());
                    map.entry(name.to_owned()).or_default();
                    continue;
                }
            }
        }
        if let Some(key) = &current {
            if let Some(buf) = map.get_mut(key) {
                buf.push_str(line);
                buf.push('\n');
            }
        }
    }
    map
}
