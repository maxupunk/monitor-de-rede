//! Construção pura dos comandos de rollback, watchdog 2 pulsos (`/system/scheduler`
//! com `start-time=now` + fallback `/file`+`/import`), envelope `:do ... on-error`
//! e bloqueio rápido O(1) (`quick_block` / `quick_unblock`) no MikroTik RouterOS.
//!
//! **Importante (ADR 016):** nunca usa `/system/backup load` (que exige política
//! `reboot` fora do grupo `netmonitor` e reinicia o roteador inteiro). Toda
//! reversão é cirúrgica nas regras/listas `nm:*` sem derrubar o roteador.

use std::net::IpAddr;

use ipnet::IpNet;
use netmonitor_core::shared::errors::{AppError, AppResult};
use uuid::Uuid;

use crate::{
    driver::{QuickBlockEntry, QuickBlockRef},
    model::{IpFamily, QuickBlockDirection},
};

use super::{
    helpers::{
        escape_routeros, escape_routeros_multiline, format_routeros_duration, short_uuid,
        TerseEntry,
    },
    parser::{parse_raw_sections, ParsedRouterOsSnapshot},
    QUICK_BLOCK_EGRESS_LIST, QUICK_BLOCK_INGRESS_LIST,
};

/// Limite seguro para gravar o rollback em `/system/script`.
/// Acima deste tamanho, alterna automaticamente para fallback `/file` + `/import`.
pub const MAX_SYSTEM_SCRIPT_BYTES: usize = 3_500;

/// Prefixo transitório usado no script compilado puro (17 bytes fixos, idêntico ao de produção).
pub const PLACEHOLDER_NEXT_PREFIX: &str = "nm-next:00000000:";

/// Tamanho de cada bloco ao gravar arquivo de rollback via `/file`.
const FILE_CHUNK_SIZE: usize = 2_000;

/// Plano de rollback montado antes do `Apply`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackPlan {
    pub tx_short: String,
    pub scheduler_name: String,
    pub script_name: String,
    pub file_name: String,
    pub uses_file_fallback: bool,
    pub rollback_script: String,
    pub arm_command: String,
}

/// Gera o script RouterOS cirúrgico que restaura exatamente o estado `nm:*` anterior.
#[must_use]
pub fn build_rollback_script(observed_raw: &str, tx_short: &str) -> String {
    let parsed = parse_raw_sections(observed_raw);
    build_rollback_script_from_parsed(&parsed, tx_short)
}

/// Versão sobre snapshot já parseado (usada internamente e em testes).
#[must_use]
pub fn build_rollback_script_from_parsed(
    parsed: &ParsedRouterOsSnapshot,
    tx_short: &str,
) -> String {
    let mut lines = vec![
        format!("/ip/firewall/raw/remove [find comment~\"^nm-next:{tx_short}:\"]"),
        format!("/ip/firewall/filter/remove [find comment~\"^nm-next:{tx_short}:\"]"),
        format!("/ip/firewall/nat/remove [find comment~\"^nm-next:{tx_short}:\"]"),
        format!("/ip/firewall/mangle/remove [find comment~\"^nm-next:{tx_short}:\"]"),
        "/ip/firewall/raw/remove [find comment~\"^nm:\"]".to_owned(),
        "/ip/firewall/filter/remove [find comment~\"^nm:\"]".to_owned(),
        "/ip/firewall/nat/remove [find comment~\"^nm:\"]".to_owned(),
        "/ip/firewall/mangle/remove [find comment~\"^nm:\"]".to_owned(),
        format!(
            "/ip/firewall/address-list/remove [find comment~\"^nm:\" list!=\"{QUICK_BLOCK_INGRESS_LIST}\" list!=\"{QUICK_BLOCK_EGRESS_LIST}\"]"
        ),
    ];

    if parsed.ipv6_enabled {
        lines.extend([
            format!("/ipv6/firewall/raw/remove [find comment~\"^nm-next:{tx_short}:\"]"),
            format!("/ipv6/firewall/filter/remove [find comment~\"^nm-next:{tx_short}:\"]"),
            format!("/ipv6/firewall/nat/remove [find comment~\"^nm-next:{tx_short}:\"]"),
            format!("/ipv6/firewall/mangle/remove [find comment~\"^nm-next:{tx_short}:\"]"),
            "/ipv6/firewall/raw/remove [find comment~\"^nm:\"]".to_owned(),
            "/ipv6/firewall/filter/remove [find comment~\"^nm:\"]".to_owned(),
            "/ipv6/firewall/nat/remove [find comment~\"^nm:\"]".to_owned(),
            "/ipv6/firewall/mangle/remove [find comment~\"^nm:\"]".to_owned(),
            format!(
                "/ipv6/firewall/address-list/remove [find comment~\"^nm:\" list!=\"{QUICK_BLOCK_INGRESS_LIST}\" list!=\"{QUICK_BLOCK_EGRESS_LIST}\"]"
            ),
        ]);
    }

    append_restore_entries(
        &mut lines,
        "/ip/firewall/address-list",
        &parsed.ip_addrlist,
        true,
    );
    append_restore_entries(&mut lines, "/ip/firewall/raw", &parsed.ip_raw, false);
    append_restore_entries(&mut lines, "/ip/firewall/filter", &parsed.ip_filter, false);
    append_restore_entries(&mut lines, "/ip/firewall/nat", &parsed.ip_nat, false);
    append_restore_entries(&mut lines, "/ip/firewall/mangle", &parsed.ip_mangle, false);

    if parsed.ipv6_enabled {
        append_restore_entries(
            &mut lines,
            "/ipv6/firewall/address-list",
            &parsed.ipv6_addrlist,
            true,
        );
        append_restore_entries(&mut lines, "/ipv6/firewall/raw", &parsed.ipv6_raw, false);
        append_restore_entries(
            &mut lines,
            "/ipv6/firewall/filter",
            &parsed.ipv6_filter,
            false,
        );
        append_restore_entries(&mut lines, "/ipv6/firewall/nat", &parsed.ipv6_nat, false);
        append_restore_entries(
            &mut lines,
            "/ipv6/firewall/mangle",
            &parsed.ipv6_mangle,
            false,
        );
    }

    // Garante que regras anti-lockout restauradas fiquem no topo absoluto.
    lines.push(
        ":foreach g in=[/ip/firewall/filter/find comment~\"^nm:guard:\"] do={ /ip/firewall/filter/move $g destination=0 }"
            .to_owned(),
    );
    lines.join("\n")
}

fn append_restore_entries(
    lines: &mut Vec<String>,
    path: &str,
    entries: &[TerseEntry],
    skip_quick_blocks: bool,
) {
    const SKIP_KEYS: [&str; 7] = [
        "bytes",
        "packets",
        "creation-time",
        "timeout",
        "dynamic",
        "invalid",
        ".id",
    ];
    for entry in entries {
        if !entry.is_netmonitor_managed() || entry.is_dynamic() {
            continue;
        }
        if skip_quick_blocks
            && matches!(
                entry.get("list"),
                Some(QUICK_BLOCK_INGRESS_LIST | QUICK_BLOCK_EGRESS_LIST)
            )
        {
            continue;
        }
        let mut args = Vec::new();
        for (k, v) in &entry.fields {
            if SKIP_KEYS.contains(&k.as_str()) {
                continue;
            }
            args.push(format!("{k}=\"{}\"", escape_routeros(v)));
        }
        if entry.is_disabled() && !entry.fields.contains_key("disabled") {
            args.push("disabled=yes".to_owned());
        }
        if !args.is_empty() {
            lines.push(format!("{path}/add {}", args.join(" ")));
        }
    }
}

/// Monta o plano completo do watchdog local de 2 pulsos com `start-time=now`
/// e fallback automático para `/file` + `/import` quando o rollback excede
/// [`MAX_SYSTEM_SCRIPT_BYTES`].
#[must_use]
pub fn build_rollback_plan(
    tx_id: Uuid,
    timeout_secs: u32,
    rollback_script: String,
) -> RollbackPlan {
    let tx_short = short_uuid(tx_id);
    let scheduler_name = format!("nm-fw-wd-{tx_short}");
    let script_name = format!("nm-fw-rb-{tx_short}");
    let file_name = format!("nm-fw-rb-{tx_short}.rsc");
    let uses_file_fallback = rollback_script.len() > MAX_SYSTEM_SCRIPT_BYTES;
    let interval = format_routeros_duration(timeout_secs.max(10));

    let mut cmds = vec![
        format!("/system/scheduler/remove [find name=\"{scheduler_name}\"]"),
        format!("/system/script/remove [find name=\"{script_name}\"]"),
        format!("/file/remove [find name=\"{file_name}\"]"),
    ];

    let invoke_rollback = if uses_file_fallback {
        // Grava o script de rollback em arquivo no roteador em blocos inteiros de linhas
        // (preservando `\n` literal entre cada comando) para não esbarrar no limite de `/system/script`.
        let chunks = split_lines_chunks(&rollback_script, FILE_CHUNK_SIZE);
        let first = chunks.first().map(String::as_str).unwrap_or("");
        cmds.push(format!(
            "/file/add name=\"{file_name}\" contents=\"{}\\n\"",
            escape_routeros_multiline(first)
        ));
        for chunk in chunks.iter().skip(1) {
            cmds.push(format!(
                ":local cur [/file/get [find name=\"{file_name}\"] contents]; /file/set [find name=\"{file_name}\"] contents=($cur . \"{}\\n\")",
                escape_routeros_multiline(chunk)
            ));
        }
        format!("/import file-name=\"{file_name}\"; /file/remove [find name=\"{file_name}\"]")
    } else {
        cmds.push(format!(
            "/system/script/add name=\"{script_name}\" policy=\"read,write,policy,test\" comment=\"nm:rollback:{tx_id}\" source=\"{}\"",
            escape_routeros_multiline(&rollback_script)
        ));
        format!(
            "/system/script/run \"{script_name}\"; /system/script/remove [find name=\"{script_name}\"]"
        )
    };

    // Watchdog de 2 pulsos com `start-time=now` explícito (obrigatório no RouterOS v7;
    // omitir `start-time` cai em `startup`!). Pulso 1 (t=0) arma `:armed`;
    // Pulso 2 (t=timeout) executa o rollback e limpa o scheduler — imune à virada de meia-noite.
    let on_event = format!(
        ":if ([:len [/system/scheduler/find name=\"{scheduler_name}\" comment~\":armed\"]] > 0) do={{ {invoke_rollback}; /system/scheduler/remove [find name=\"{scheduler_name}\"]; }} else={{ /system/scheduler/set [find name=\"{scheduler_name}\"] comment=\"nm:watchdog:{tx_id}:armed\"; }}"
    );
    cmds.push(format!(
        "/system/scheduler/add name=\"{scheduler_name}\" start-time=now interval={interval} comment=\"nm:watchdog:{tx_id}:init\" on-event=\"{}\"",
        escape_routeros(&on_event)
    ));

    RollbackPlan {
        tx_short,
        scheduler_name,
        script_name,
        file_name,
        uses_file_fallback,
        rollback_script,
        arm_command: cmds.join("\n"),
    }
}

/// Envolve o script compilado em `:do { ... } on-error={ ... }` com a tag `tx_short` real.
#[must_use]
pub fn build_apply_envelope(
    tx_id: Uuid,
    compiled_script: &str,
    uses_file_fallback: bool,
) -> String {
    let tx_short = short_uuid(tx_id);
    let real_prefix = format!("nm-next:{tx_short}:");
    let materialized = compiled_script.replace(PLACEHOLDER_NEXT_PREFIX, &real_prefix);
    let on_error_action = if uses_file_fallback {
        format!("/import file-name=\"nm-fw-rb-{tx_short}.rsc\"")
    } else {
        format!("/system/script/run \"nm-fw-rb-{tx_short}\"")
    };
    format!(
        ":do {{\n{materialized}\n}} on-error={{\n    {on_error_action};\n    :error \"failure: nm_apply_failed_rolled_back\";\n}}"
    )
}

/// Remove watchdog e artefatos temporários após confirmação bem-sucedida (`confirm`).
#[must_use]
pub fn build_confirm_command(tx_id: Uuid) -> String {
    let tx_short = short_uuid(tx_id);
    [
        format!("/system/scheduler/remove [find name=\"nm-fw-wd-{tx_short}\"]"),
        format!("/system/script/remove [find name=\"nm-fw-rb-{tx_short}\"]"),
        format!("/file/remove [find name=\"nm-fw-rb-{tx_short}.rsc\"]"),
    ]
    .join("; ")
}

/// Executa reversão imediata (`rollback`) suportando tanto `/system/script` quanto fallback `/file`.
///
/// O watchdog (`/system/scheduler`) só é removido **após** a execução bem-sucedida do
/// script/arquivo de rollback, garantindo que uma falha no meio nunca destrua a proteção.
#[must_use]
pub fn build_manual_rollback_command(tx_id: Uuid) -> String {
    let tx_short = short_uuid(tx_id);
    format!(
        ":if ([:len [/system/script/find name=\"nm-fw-rb-{tx_short}\"]] > 0) do={{ /system/script/run \"nm-fw-rb-{tx_short}\"; /system/script/remove [find name=\"nm-fw-rb-{tx_short}\"]; /system/scheduler/remove [find name=\"nm-fw-wd-{tx_short}\"]; }} else={{ :if ([:len [/file/find name=\"nm-fw-rb-{tx_short}.rsc\"]] > 0) do={{ /import file-name=\"nm-fw-rb-{tx_short}.rsc\"; /file/remove [find name=\"nm-fw-rb-{tx_short}.rsc\"]; /system/scheduler/remove [find name=\"nm-fw-wd-{tx_short}\"]; }} else={{ :error \"failure: rollback snapshot not found\"; }} }}"
    )
}

/// Valida e normaliza um IP ou CIDR antes de interpolá-lo em comandos `address-list`.
///
/// # Errors
///
/// Retorna `AppError::Validation` quando o endereço não é IPv4/IPv6 ou CIDR válido,
/// ou quando a família não corresponde ao `IpFamily` solicitado.
pub fn validate_quick_block_address(raw: &str, family: IpFamily) -> AppResult<(String, IpFamily)> {
    let trimmed = raw.trim();
    let (normalized, detected) = if let Ok(net) = trimmed.parse::<IpNet>() {
        let fam = match net {
            IpNet::V4(_) => IpFamily::Ipv4,
            IpNet::V6(_) => IpFamily::Ipv6,
        };
        (net.to_string(), fam)
    } else if let Ok(ip) = trimmed.parse::<IpAddr>() {
        let fam = match ip {
            IpAddr::V4(_) => IpFamily::Ipv4,
            IpAddr::V6(_) => IpFamily::Ipv6,
        };
        (ip.to_string(), fam)
    } else {
        return Err(AppError::Validation(format!(
            "endereço/CIDR inválido para bloqueio rápido: {trimmed}"
        )));
    };

    if family != IpFamily::Any && family != detected {
        return Err(AppError::Validation(format!(
            "endereço {normalized} não corresponde à família solicitada ({family:?})"
        )));
    }
    Ok((normalized, detected))
}

/// Comando O(1) para inserir/atualizar entrada em `/ip(v6)/firewall/address-list` com `timeout` nativo.
///
/// # Errors
///
/// Falha se o CIDR/IP for inválido.
pub fn build_quick_block_command(entry: &QuickBlockEntry) -> AppResult<String> {
    let (addr, fam) = validate_quick_block_address(&entry.cidr, entry.family)?;
    let tree = match fam {
        IpFamily::Ipv6 => "/ipv6/firewall/address-list",
        IpFamily::Ipv4 | IpFamily::Any => "/ip/firewall/address-list",
    };
    let list = match entry.direction {
        QuickBlockDirection::Ingress => QUICK_BLOCK_INGRESS_LIST,
        QuickBlockDirection::Egress => QUICK_BLOCK_EGRESS_LIST,
    };
    let timeout_clause = entry
        .timeout_secs
        .filter(|secs| *secs > 0)
        .map(|secs| format!(" timeout={}", format_routeros_duration(secs)))
        .unwrap_or_default();
    let comment = format!("nm:qb:{}", entry.block_id);

    Ok(format!(
        ":if ([:len [{tree}/find list=\"{list}\" address=\"{addr}\"]] = 0) do={{ {tree}/add list=\"{list}\" address=\"{addr}\"{timeout_clause} comment=\"{comment}\" }} else={{ {tree}/set [find list=\"{list}\" address=\"{addr}\"]{timeout_clause} comment=\"{comment}\" }}"
    ))
}

/// Comando O(1) para remover entrada de bloqueio rápido no MikroTik.
///
/// # Errors
///
/// Falha se o CIDR/IP for inválido.
pub fn build_quick_unblock_command(reference: &QuickBlockRef) -> AppResult<String> {
    let (addr, fam) = validate_quick_block_address(&reference.cidr, reference.family)?;
    let tree = match fam {
        IpFamily::Ipv6 => "/ipv6/firewall/address-list",
        IpFamily::Ipv4 | IpFamily::Any => "/ip/firewall/address-list",
    };
    let list = match reference.direction {
        QuickBlockDirection::Ingress => QUICK_BLOCK_INGRESS_LIST,
        QuickBlockDirection::Egress => QUICK_BLOCK_EGRESS_LIST,
    };
    Ok(format!(
        "{tree}/remove [find list=\"{list}\" address=\"{addr}\"]"
    ))
}

/// Divide um script em blocos de linhas inteiras de até `max_bytes`, nunca
/// partindo uma instrução no meio.
fn split_lines_chunks(input: &str, max_bytes: usize) -> Vec<String> {
    if input.is_empty() {
        return vec![String::new()];
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    for line in input.lines() {
        if !current.is_empty() && current.len() + 1 + line.len() > max_bytes {
            chunks.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(line);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}
