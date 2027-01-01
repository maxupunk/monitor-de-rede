//! Construção pura dos comandos de rollback, watchdog 2 pulsos (`/system scheduler`
//! com `start-time=[/system clock get time]` + fallback `/file`+`/import`), envelope
//! `:do ... on-error` em chunks `<= 4 KiB` e bloqueio rápido O(1) (`quick_block` /
//! `quick_unblock`) no MikroTik RouterOS.
//!
//! **Importante (ADR 016):** nunca usa `/system/backup load` (que exige política
//! `reboot` fora do grupo `netmonitor` e reinicia o roteador inteiro). Toda
//! reversão é cirúrgica nas regras/listas `nm:*` sem derrubar o roteador.

use netmonitor_core::shared::errors::AppResult;
use uuid::Uuid;

use crate::{
    driver::{QuickBlockEntry, QuickBlockRef},
    model::{IpFamily, QuickBlockDirection},
};

use super::{
    helpers::{
        escape_routeros, escape_routeros_multiline, format_routeros_duration,
        normalize_routeros_address_list_entry, short_uuid, TerseEntry,
    },
    parser::{parse_raw_sections, ParsedRouterOsSnapshot},
    QUICK_BLOCK_EGRESS_LIST, QUICK_BLOCK_INGRESS_LIST,
};

/// Limite seguro para gravar o rollback em `/system script`.
/// Acima deste tamanho, alterna automaticamente para fallback `/file` + `/import`.
pub const MAX_SYSTEM_SCRIPT_BYTES: usize = 3_500;

/// Prefixo transitório usado no script compilado puro (17 bytes fixos, idêntico ao de produção).
pub const PLACEHOLDER_NEXT_PREFIX: &str = "nm-next:00000000:";

/// Tamanho de cada bloco ao gravar arquivo de rollback via `/file` (mantém cada chamada SSH <= 4 KiB).
const FILE_CHUNK_SIZE: usize = 1_800;

/// Teto conservador de bytes por comando SSH único no RouterOS (v6 e v7).
const MAX_SSH_COMMAND_BYTES: usize = 3_800;

/// Plano de rollback montado antes do `Apply`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackPlan {
    pub tx_short: String,
    pub scheduler_name: String,
    pub script_name: String,
    pub file_name: String,
    pub uses_file_fallback: bool,
    pub rollback_script: String,
    /// Comando principal de ativação do watchdog (sempre `<= 4_000` bytes).
    pub arm_command: String,
    /// Sequência completa de comandos SSH curtos (<= 4 KiB cada) para gravar o rollback
    /// e armar o watchdog no roteador.
    pub arm_commands: Vec<String>,
}

/// Gera o script RouterOS cirúrgico que restaura exatamente o estado `nm:*` anterior
/// (sintaxe separada por espaço compatível com RouterOS v6 e v7, sem `destination=0`).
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
        format!("/ip firewall raw remove [find comment~\"^nm-next:{tx_short}:\"]"),
        format!("/ip firewall filter remove [find comment~\"^nm-next:{tx_short}:\"]"),
        format!("/ip firewall nat remove [find comment~\"^nm-next:{tx_short}:\"]"),
        format!("/ip firewall mangle remove [find comment~\"^nm-next:{tx_short}:\"]"),
        "/ip firewall raw remove [find comment~\"^nm:\"]".to_owned(),
        "/ip firewall filter remove [find comment~\"^nm:\"]".to_owned(),
        "/ip firewall nat remove [find comment~\"^nm:\"]".to_owned(),
        "/ip firewall mangle remove [find comment~\"^nm:\"]".to_owned(),
        format!(
            "/ip firewall address-list remove [find where comment~\"^nm:\" and list!=\"{QUICK_BLOCK_INGRESS_LIST}\" and list!=\"{QUICK_BLOCK_EGRESS_LIST}\"]"
        ),
    ];

    if parsed.ipv6_enabled {
        lines.extend([
            format!("/ipv6 firewall raw remove [find comment~\"^nm-next:{tx_short}:\"]"),
            format!("/ipv6 firewall filter remove [find comment~\"^nm-next:{tx_short}:\"]"),
            format!("/ipv6 firewall nat remove [find comment~\"^nm-next:{tx_short}:\"]"),
            format!("/ipv6 firewall mangle remove [find comment~\"^nm-next:{tx_short}:\"]"),
            "/ipv6 firewall raw remove [find comment~\"^nm:\"]".to_owned(),
            "/ipv6 firewall filter remove [find comment~\"^nm:\"]".to_owned(),
            "/ipv6 firewall nat remove [find comment~\"^nm:\"]".to_owned(),
            "/ipv6 firewall mangle remove [find comment~\"^nm:\"]".to_owned(),
            format!(
                "/ipv6 firewall address-list remove [find where comment~\"^nm:\" and list!=\"{QUICK_BLOCK_INGRESS_LIST}\" and list!=\"{QUICK_BLOCK_EGRESS_LIST}\"]"
            ),
        ]);
    }

    // Restaura /interface list e /interface list member gerenciados (`nm:*`) ANTES de restaurar regras.
    lines.push("/interface list member remove [find comment~\"^nm:\"]".to_owned());
    lines.push("/interface list remove [find comment~\"^nm:\"]".to_owned());
    append_restore_entries(
        &mut lines,
        "/interface list",
        &parsed.iface_lists,
        false,
        false,
    );
    append_restore_entries(
        &mut lines,
        "/interface list member",
        &parsed.iface_members,
        false,
        false,
    );

    append_restore_entries(
        &mut lines,
        "/ip firewall address-list",
        &parsed.ip_addrlist,
        true,
        false,
    );
    append_restore_entries(&mut lines, "/ip firewall raw", &parsed.ip_raw, false, true);
    append_restore_entries(
        &mut lines,
        "/ip firewall filter",
        &parsed.ip_filter,
        false,
        true,
    );
    append_restore_entries(&mut lines, "/ip firewall nat", &parsed.ip_nat, false, true);
    append_restore_entries(
        &mut lines,
        "/ip firewall mangle",
        &parsed.ip_mangle,
        false,
        true,
    );

    if parsed.ipv6_enabled {
        append_restore_entries(
            &mut lines,
            "/ipv6 firewall address-list",
            &parsed.ipv6_addrlist,
            true,
            false,
        );
        append_restore_entries(
            &mut lines,
            "/ipv6 firewall raw",
            &parsed.ipv6_raw,
            false,
            true,
        );
        append_restore_entries(
            &mut lines,
            "/ipv6 firewall filter",
            &parsed.ipv6_filter,
            false,
            true,
        );
        append_restore_entries(
            &mut lines,
            "/ipv6 firewall nat",
            &parsed.ipv6_nat,
            false,
            true,
        );
        append_restore_entries(
            &mut lines,
            "/ipv6 firewall mangle",
            &parsed.ipv6_mangle,
            false,
            true,
        );
    }

    // Garante que regras anti-lockout restauradas fiquem no topo via âncora por ID interno
    // (nunca `destination=0` numérico, que falha sem `print` prévio).
    let mut guard_tables = vec!["/ip firewall raw", "/ip firewall filter"];
    if parsed.ipv6_enabled {
        guard_tables.extend(["/ipv6 firewall raw", "/ipv6 firewall filter"]);
    }
    for table in guard_tables {
        lines.push(format!(
            ":foreach g in=[{table} find comment~\"^nm:guard:\"] do={{ :local top ([{table} find]->0); :if ([:len $top] > 0 && $g != $top) do={{ {table} move $g destination=$top }} }}"
        ));
    }
    lines.join("\n")
}

fn append_restore_entries(
    lines: &mut Vec<String>,
    path: &str,
    entries: &[TerseEntry],
    skip_quick_blocks: bool,
    anchored: bool,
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
            // No RouterOS, `!` de negação precisa ficar FORA das aspas (exceto em `comment`).
            if k != "comment" {
                if let Some(rest) = v.strip_prefix('!') {
                    args.push(format!("{k}=!\"{}\"", escape_routeros(rest)));
                    continue;
                }
            }
            args.push(format!("{k}=\"{}\"", escape_routeros(v)));
        }
        if entry.is_disabled() && !entry.fields.contains_key("disabled") {
            args.push("disabled=yes".to_owned());
        }
        if !args.is_empty() {
            let joined = args.join(" ");
            if anchored {
                lines.push(format!(
                    "{{ :local a ([{path} find where !(comment~\"^nm:\")]->0); :if ([:len $a] > 0) do={{ {path} add {joined} place-before=$a }} else={{ {path} add {joined} }} }}"
                ));
            } else {
                lines.push(format!("{path} add {joined}"));
            }
        }
    }
}

/// Monta o plano completo do watchdog local de 2 pulsos (compatível com RouterOS v6 e v7,
/// usando `start-time=[/system clock get time]` em vez de `start-time=now`) e fallback
/// automático em chunks `<= 4 KiB` para `/file` + `/import` quando o rollback excede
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
    let escaped_script = escape_routeros_multiline(&rollback_script);
    let script_add_cmd = format!(
        "/system script add name=\"{script_name}\" policy=\"read,write,policy,test\" comment=\"nm:rollback:{tx_id}\" source=\"{escaped_script}\""
    );
    let uses_file_fallback = rollback_script.len() > MAX_SYSTEM_SCRIPT_BYTES
        || script_add_cmd.len() > MAX_SSH_COMMAND_BYTES;
    let interval = format_routeros_duration(timeout_secs.max(10));

    let cleanup_cmd = format!(
        "/system scheduler remove [find name=\"{scheduler_name}\"]; /system script remove [find name=\"{script_name}\"]; /file remove [find name=\"{file_name}\"]"
    );
    let mut arm_commands = vec![cleanup_cmd.clone()];

    let invoke_rollback = if uses_file_fallback {
        // Grava o script de rollback em arquivo no roteador em chamadas SSH independentes
        // (cada chamada <= 4 KiB) para não estourar o limite de comando nem `/system script`.
        let chunks = split_lines_chunks(&rollback_script, FILE_CHUNK_SIZE);
        let first = chunks.first().map(String::as_str).unwrap_or("");
        arm_commands.push(format!(
            "/file add name=\"{file_name}\" contents=\"{}\\n\"",
            escape_routeros_multiline(first)
        ));
        for chunk in chunks.iter().skip(1) {
            arm_commands.push(format!(
                ":local cur [/file get [find name=\"{file_name}\"] contents]; /file set [find name=\"{file_name}\"] contents=($cur . \"{}\\n\")",
                escape_routeros_multiline(chunk)
            ));
        }
        format!("/import file-name=\"{file_name}\"; /file remove [find name=\"{file_name}\"]")
    } else {
        arm_commands.push(script_add_cmd);
        format!(
            "/system script run \"{script_name}\"; /system script remove [find name=\"{script_name}\"]"
        )
    };

    // Watchdog de 2 pulsos com `start-time=[/system clock get time]` (sintaxe válida em
    // RouterOS v6 e v7 — `start-time=now` é rejeitado pelo RouterOS!).
    // Pulso 1 (imediato) marca `:armed`; Pulso 2 (t=timeout) executa o rollback e limpa.
    let on_event = format!(
        ":if ([:len [/system scheduler find name=\"{scheduler_name}\" comment~\":armed\"]] > 0) do={{ {invoke_rollback}; /system scheduler remove [find name=\"{scheduler_name}\"]; }} else={{ /system scheduler set [find name=\"{scheduler_name}\"] comment=\"nm:watchdog:{tx_id}:armed\"; }}"
    );
    let scheduler_cmd = format!(
        "/system scheduler add name=\"{scheduler_name}\" start-time=[/system clock get time] interval={interval} comment=\"nm:watchdog:{tx_id}:init\" on-event=\"{}\"",
        escape_routeros(&on_event)
    );
    arm_commands.push(scheduler_cmd.clone());

    let combined = arm_commands.join("\n");
    let arm_command = if !uses_file_fallback && combined.len() <= MAX_SSH_COMMAND_BYTES {
        combined
    } else {
        scheduler_cmd
    };

    RollbackPlan {
        tx_short,
        scheduler_name,
        script_name,
        file_name,
        uses_file_fallback,
        rollback_script,
        arm_command,
        arm_commands,
    }
}

/// Divide o script compilado em comandos SSH de linha única (`<= 4_000` bytes cada),
/// cada um envolvido em `:do { ... } on-error={ <rollback>; :error ... }` sem quebras
/// de linha (compatível com SSH não-interativo do RouterOS v6 e v7).
#[must_use]
pub fn build_apply_commands(
    tx_id: Uuid,
    compiled_script: &str,
    uses_file_fallback: bool,
) -> Vec<String> {
    let tx_short = short_uuid(tx_id);
    let real_prefix = format!("nm-next:{tx_short}:");
    let on_error_action = if uses_file_fallback {
        format!("/import file-name=\"nm-fw-rb-{tx_short}.rsc\"")
    } else {
        format!("/system script run \"nm-fw-rb-{tx_short}\"")
    };
    let wrapper_prefix = ":do { ";
    let wrapper_suffix = format!(
        " }} on-error={{ {on_error_action}; :error \"failure: nm_apply_failed_rolled_back\"; }}"
    );
    let max_body =
        MAX_SSH_COMMAND_BYTES.saturating_sub(wrapper_prefix.len() + wrapper_suffix.len());

    let statements: Vec<String> = compiled_script
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.replace(PLACEHOLDER_NEXT_PREFIX, &real_prefix))
        .collect();

    if statements.is_empty() {
        return Vec::new();
    }

    let mut commands = Vec::new();
    let mut current = String::new();
    for stmt in statements {
        let sep_len = if current.is_empty() { 0 } else { 2 };
        if !current.is_empty() && current.len() + sep_len + stmt.len() > max_body {
            commands.push(format!("{wrapper_prefix}{current}{wrapper_suffix}"));
            current.clear();
        }
        if !current.is_empty() {
            current.push_str("; ");
        }
        current.push_str(&stmt);
    }
    if !current.is_empty() {
        commands.push(format!("{wrapper_prefix}{current}{wrapper_suffix}"));
    }
    commands
}

/// Envolve um trecho curto em `:do { ... } on-error={ ... }` em linha única com a tag `tx_short` real.
#[must_use]
pub fn build_apply_envelope(
    tx_id: Uuid,
    compiled_script: &str,
    uses_file_fallback: bool,
) -> String {
    let tx_short = short_uuid(tx_id);
    let real_prefix = format!("nm-next:{tx_short}:");
    let body = compiled_script
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.replace(PLACEHOLDER_NEXT_PREFIX, &real_prefix))
        .collect::<Vec<_>>()
        .join("; ");
    let on_error_action = if uses_file_fallback {
        format!("/import file-name=\"nm-fw-rb-{tx_short}.rsc\"")
    } else {
        format!("/system script run \"nm-fw-rb-{tx_short}\"")
    };
    format!(
        ":do {{ {body} }} on-error={{ {on_error_action}; :error \"failure: nm_apply_failed_rolled_back\"; }}"
    )
}

/// Remove watchdog e artefatos temporários após confirmação bem-sucedida (`confirm`).
#[must_use]
pub fn build_confirm_command(tx_id: Uuid) -> String {
    let tx_short = short_uuid(tx_id);
    [
        format!("/system scheduler remove [find name=\"nm-fw-wd-{tx_short}\"]"),
        format!("/system script remove [find name=\"nm-fw-rb-{tx_short}\"]"),
        format!("/file remove [find name=\"nm-fw-rb-{tx_short}.rsc\"]"),
    ]
    .join("; ")
}

/// Executa reversão imediata (`rollback`) suportando tanto `/system script` quanto fallback `/file`.
///
/// O watchdog (`/system scheduler`) só é removido **após** a execução bem-sucedida do
/// script/arquivo de rollback, garantindo que uma falha no meio nunca destrua a proteção.
#[must_use]
pub fn build_manual_rollback_command(tx_id: Uuid) -> String {
    let tx_short = short_uuid(tx_id);
    format!(
        ":if ([:len [/system script find name=\"nm-fw-rb-{tx_short}\"]] > 0) do={{ /system script run \"nm-fw-rb-{tx_short}\"; /system script remove [find name=\"nm-fw-rb-{tx_short}\"]; /system scheduler remove [find name=\"nm-fw-wd-{tx_short}\"]; }} else={{ :if ([:len [/file find name=\"nm-fw-rb-{tx_short}.rsc\"]] > 0) do={{ /import file-name=\"nm-fw-rb-{tx_short}.rsc\"; /file remove [find name=\"nm-fw-rb-{tx_short}.rsc\"]; /system scheduler remove [find name=\"nm-fw-wd-{tx_short}\"]; }} else={{ :error \"failure: rollback snapshot not found\"; }} }}"
    )
}

/// Valida e normaliza um IP ou CIDR no formato canônico do RouterOS antes de interpolá-lo
/// em comandos `address-list` (IPv4 sem `/32`, IPv6 host com `/128`).
///
/// # Errors
///
/// Retorna `AppError::Validation` quando o endereço não é IPv4/IPv6 ou CIDR válido,
/// ou quando a família não corresponde ao `IpFamily` solicitado.
pub fn validate_quick_block_address(raw: &str, family: IpFamily) -> AppResult<(String, IpFamily)> {
    normalize_routeros_address_list_entry(raw, family)
}

/// Comando O(1) para inserir/atualizar entrada em `/ip(v6) firewall address-list` com `timeout` nativo.
///
/// # Errors
///
/// Falha se o CIDR/IP for inválido.
pub fn build_quick_block_command(entry: &QuickBlockEntry) -> AppResult<String> {
    let (addr, fam) = validate_quick_block_address(&entry.cidr, entry.family)?;
    let tree = match fam {
        IpFamily::Ipv6 => "/ipv6 firewall address-list",
        IpFamily::Ipv4 | IpFamily::Any => "/ip firewall address-list",
    };
    let list = match entry.direction {
        QuickBlockDirection::Ingress => QUICK_BLOCK_INGRESS_LIST,
        QuickBlockDirection::Egress => QUICK_BLOCK_EGRESS_LIST,
    };
    let add_timeout_clause = entry
        .timeout_secs
        .filter(|secs| *secs > 0)
        .map(|secs| format!(" timeout={}", format_routeros_duration(secs)))
        .unwrap_or_default();
    // No ramo `else` (`set`), promover para permanente precisa enviar `timeout=none`
    // para limpar qualquer TTL anterior.
    let set_timeout_clause = entry
        .timeout_secs
        .filter(|secs| *secs > 0)
        .map(|secs| format!(" timeout={}", format_routeros_duration(secs)))
        .unwrap_or_else(|| " timeout=none".to_owned());
    let comment = format!("nm:qb:{}", entry.block_id);

    Ok(format!(
        ":if ([:len [{tree} find list=\"{list}\" address=\"{addr}\"]] = 0) do={{ {tree} add list=\"{list}\" address=\"{addr}\"{add_timeout_clause} comment=\"{comment}\" }} else={{ {tree} set [find list=\"{list}\" address=\"{addr}\"]{set_timeout_clause} comment=\"{comment}\" }}"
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
        IpFamily::Ipv6 => "/ipv6 firewall address-list",
        IpFamily::Ipv4 | IpFamily::Any => "/ip firewall address-list",
    };
    let list = match reference.direction {
        QuickBlockDirection::Ingress => QUICK_BLOCK_INGRESS_LIST,
        QuickBlockDirection::Egress => QUICK_BLOCK_EGRESS_LIST,
    };
    Ok(format!(
        "{tree} remove [find list=\"{list}\" address=\"{addr}\"]"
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
