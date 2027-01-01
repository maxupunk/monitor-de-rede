//! Validador estrutural de escopo do script `nftables` no `netmonitor-agent`.
//!
//! Defesa em profundidade (`AGENTS.md §7`, ADR 036): mesmo que a central fosse
//! comprometida, o agente valida o script por **nível de chaves** e por
//! **sub-instrução separada por `;`** antes de invocar `Command::new("nft")`,
//! garantindo que **nada** fora da tabela isolada `inet netmonitor_fw` seja
//! tocado e que nenhum comando perigoso (`flush ruleset`, `include`,
//! `define`/`redefine`/`undefine`, `delete table`, `destroy table`) seja
//! executado.

/// Teto máximo do script `nftables` aceito pelo agente (2 MiB).
pub const MAX_NFT_SCRIPT_BYTES: usize = 2 * 1024 * 1024;

/// Tabela exclusiva gerenciada pelo NetMonitor.
pub const MANAGED_TABLE_DECL: &str = "table inet netmonitor_fw";

/// Erros de violação de escopo detectados localmente pelo agente.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScopeViolation {
    #[error("script nftables excede o limite de {MAX_NFT_SCRIPT_BYTES} bytes")]
    TooLarge,
    #[error("script nftables contém caractere NUL inválido")]
    NullByte,
    #[error("chaves desbalanceadas no script nftables (linha {line})")]
    UnbalancedBraces { line: usize },
    #[error("string entre aspas não fechada ou continuação inválida na linha {line}")]
    UnclosedQuote { line: usize },
    #[error("diretiva proibida '{directive}' na linha {line}")]
    ForbiddenDirective { directive: String, line: usize },
    #[error("instrução fora da tabela isolada 'inet netmonitor_fw' na linha {line}: {statement}")]
    OutsideManagedTable { line: usize, statement: String },
    #[error(
        "script nftables precisa definir exatamente um bloco 'table inet netmonitor_fw {{ ... }}'"
    )]
    MissingOrDuplicateTableBlock,
    #[error("script nftables sem chain obrigatória '{chain}' dentro de 'inet netmonitor_fw'")]
    MissingRequiredChain { chain: &'static str },
}

/// Valida o script `nft` antes de passá-lo para `nft -c -f -` ou `nft -f -`.
///
/// Quando `require_management_guard` é `true`, exige que `chain management_guard_in`
/// e `chain management_guard_out` estejam declaradas dentro do bloco da tabela.
///
/// # Errors
///
/// Retorna [`ScopeViolation`] caso qualquer linha ou sub-instrução viole o escopo isolado.
pub fn validate_nft_script_scope(
    script: &str,
    require_management_guard: bool,
) -> Result<(), ScopeViolation> {
    if script.len() > MAX_NFT_SCRIPT_BYTES {
        return Err(ScopeViolation::TooLarge);
    }
    if script.as_bytes().contains(&0) {
        return Err(ScopeViolation::NullByte);
    }

    let mut depth: i32 = 0;
    let mut main_table_blocks: usize = 0;
    let mut has_guard_in = false;
    let mut has_guard_out = false;

    for (idx, raw_line) in script.lines().enumerate() {
        let line_no = idx + 1;
        // Rejeita continuação de linha com `\` fora de comentários/aspas e strings
        // entre aspas que atravessam linhas (evita dessincronia de profundidade com `nft`).
        let code = strip_line_comment_checked(raw_line, line_no)?.trim();
        if code.is_empty() {
            continue;
        }
        if code.ends_with('\\') {
            return Err(ScopeViolation::UnclosedQuote { line: line_no });
        }

        // Em `depth == 0`, nenhuma linha pode combinar múltiplas instruções por `;`
        // nem sair das 3 formas exatas da tabela gerenciada.
        if depth == 0 {
            let normalized = collapse_spaces(code);
            check_substatement_forbidden(&normalized, line_no, true)?;
            if normalized == "table inet netmonitor_fw {}"
                || normalized == "table inet netmonitor_fw { }"
                || normalized == "flush table inet netmonitor_fw"
            {
                continue;
            }
            if normalized == "table inet netmonitor_fw {" {
                main_table_blocks += 1;
                depth += 1;
                continue;
            }
            return Err(ScopeViolation::OutsideManagedTable {
                line: line_no,
                statement: normalized,
            });
        }

        // Dentro de `table inet netmonitor_fw { ... }` (`depth >= 1`):
        // inspeciona cada sub-instrução separada por `;` fora de aspas e também
        // cada segmento separado por `{`/`}` para barrar diretivas após chaves na
        // mesma linha (ex.: `chain c {} define x = 1` ou `chain c { define x = 1 }`).
        for sub in split_statements_outside_quotes(code) {
            let trimmed_sub = sub.trim();
            if trimmed_sub.is_empty() {
                continue;
            }
            let normalized_sub = collapse_spaces(trimmed_sub);
            check_substatement_forbidden(&normalized_sub, line_no, false)?;

            for seg in split_brace_segments_outside_quotes(trimmed_sub) {
                let trimmed_seg = seg.trim();
                if trimmed_seg.is_empty() {
                    continue;
                }
                let normalized_seg = collapse_spaces(trimmed_seg);
                check_substatement_forbidden(&normalized_seg, line_no, false)?;
            }

            if depth == 1 {
                if matches!(
                    normalized_sub.as_str(),
                    "chain management_guard_in {"
                        | "chain management_guard_in {}"
                        | "chain management_guard_in { }"
                ) {
                    has_guard_in = true;
                } else if matches!(
                    normalized_sub.as_str(),
                    "chain management_guard_out {"
                        | "chain management_guard_out {}"
                        | "chain management_guard_out { }"
                ) {
                    has_guard_out = true;
                }
            }
        }

        // Atualiza profundidade de chaves e recusa qualquer texto não-espaço após
        // fechar o bloco raiz (`depth` voltando a `0` no meio da linha).
        depth = advance_brace_depth(code, depth, line_no)?;
    }

    if depth != 0 {
        return Err(ScopeViolation::UnbalancedBraces {
            line: script.lines().count().max(1),
        });
    }
    if main_table_blocks != 1 {
        return Err(ScopeViolation::MissingOrDuplicateTableBlock);
    }
    if require_management_guard {
        if !has_guard_in {
            return Err(ScopeViolation::MissingRequiredChain {
                chain: "management_guard_in",
            });
        }
        if !has_guard_out {
            return Err(ScopeViolation::MissingRequiredChain {
                chain: "management_guard_out",
            });
        }
    }
    Ok(())
}

/// Verifica diretivas proibidas em uma sub-instrução já normalizada (sem comentários).
fn check_substatement_forbidden(
    normalized: &str,
    line_no: usize,
    at_root: bool,
) -> Result<(), ScopeViolation> {
    let lower = normalized.to_ascii_lowercase();
    let stripped = lower.trim_start_matches('}').trim_start();
    let first_word = stripped.split_whitespace().next().unwrap_or_default();

    if matches!(first_word, "include" | "define" | "redefine" | "undefine") {
        return Err(ScopeViolation::ForbiddenDirective {
            directive: first_word.to_string(),
            line: line_no,
        });
    }
    if lower.contains("flush ruleset") {
        return Err(ScopeViolation::ForbiddenDirective {
            directive: "flush ruleset".into(),
            line: line_no,
        });
    }
    if lower.contains("include ") || lower.contains("include\"") || lower.contains("include\t") {
        return Err(ScopeViolation::ForbiddenDirective {
            directive: "include".into(),
            line: line_no,
        });
    }

    if !at_root {
        // Dentro da tabela, nenhuma sub-instrução pode abrir/alterar/apagar/resetar
        // outra tabela, chain, regra, set, mapa ou executar `flush` arbitrário.
        const FORBIDDEN_INNER_VERBS: &[&str] = &[
            "add", "create", "delete", "destroy", "flush", "insert", "replace", "rename", "reset",
            "list", "monitor", "describe", "import", "export", "table",
        ];
        if FORBIDDEN_INNER_VERBS.contains(&first_word) {
            return Err(ScopeViolation::ForbiddenDirective {
                directive: normalized.to_string(),
                line: line_no,
            });
        }
    }
    Ok(())
}

/// Divide uma linha por `;` ignorando ponto-e-vírgula dentro de aspas duplas.
fn split_statements_outside_quotes(code: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in code.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => {
                parts.push(&code[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start <= code.len() {
        parts.push(&code[start..]);
    }
    parts
}

/// Divide uma sub-instrução por `{` e `}` ignorando chaves dentro de aspas duplas.
/// Garante que diretivas proibidas colocadas imediatamente dentro ou após `{}` na
/// mesma linha sejam inspecionadas como início de instrução independente.
fn split_brace_segments_outside_quotes(code: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in code.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '{' | '}' if !in_quotes => {
                parts.push(&code[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start <= code.len() {
        parts.push(&code[start..]);
    }
    parts
}

fn strip_line_comment_checked(line: &str, line_no: usize) -> Result<&str, ScopeViolation> {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return Ok(&line[..idx]),
            _ => {}
        }
    }
    if in_quotes || escaped {
        return Err(ScopeViolation::UnclosedQuote { line: line_no });
    }
    Ok(line)
}

fn collapse_spaces(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn advance_brace_depth(code: &str, mut depth: i32, line: usize) -> Result<i32, ScopeViolation> {
    let mut in_quotes = false;
    let mut escaped = false;
    let mut closed_root = false;

    for (idx, ch) in code.char_indices() {
        if closed_root {
            if !ch.is_whitespace() {
                return Err(ScopeViolation::OutsideManagedTable {
                    line,
                    statement: code[idx..].trim().to_string(),
                });
            }
            continue;
        }
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '{' if !in_quotes => depth += 1,
            '}' if !in_quotes => {
                depth -= 1;
                if depth < 0 {
                    return Err(ScopeViolation::UnbalancedBraces { line });
                }
                if depth == 0 {
                    closed_root = true;
                }
            }
            _ => {}
        }
    }
    Ok(depth)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_SCRIPT: &str = r#"
# Gerado pelo NetMonitor
table inet netmonitor_fw {}
flush table inet netmonitor_fw

table inet netmonitor_fw {
    chain management_guard_in {
        iifname "lo" accept comment "nm:guard:loopback"
    }
    chain management_guard_out {
        oifname "lo" accept comment "nm:guard:loopback_out"
    }
    chain input {
        type filter hook input priority filter; policy drop;
        jump management_guard_in
        tcp dport { 80, 443 } accept comment "nm:test"
    }
}
"#;

    #[test]
    fn aceita_script_isolado_valido_com_guardas() {
        assert_eq!(validate_nft_script_scope(VALID_SCRIPT, true), Ok(()));
    }

    #[test]
    fn recusa_flush_ruleset_global() {
        let bad = format!("flush ruleset\n{VALID_SCRIPT}");
        assert!(matches!(
            validate_nft_script_scope(&bad, true),
            Err(ScopeViolation::ForbiddenDirective { .. })
        ));
    }

    #[test]
    fn recusa_include_e_define() {
        let with_include = format!("include \"/etc/shadow\"\n{VALID_SCRIPT}");
        assert!(matches!(
            validate_nft_script_scope(&with_include, true),
            Err(ScopeViolation::ForbiddenDirective { .. })
        ));

        let with_define = format!("define x = 1\n{VALID_SCRIPT}");
        assert!(matches!(
            validate_nft_script_scope(&with_define, true),
            Err(ScopeViolation::ForbiddenDirective { .. })
        ));
    }

    #[test]
    fn recusa_escape_de_escopo_em_linha_unica_e_ponto_e_virgula() {
        // Vetor 1: fecha o bloco raiz e reabre/altera tabela na mesma linha.
        let one_line_escape = r#"
table inet netmonitor_fw {}
flush table inet netmonitor_fw
table inet netmonitor_fw {
    }; delete table ip filter; table inet netmonitor_fw {
    chain input {
        type filter hook input priority filter; policy drop;
    }
}
"#;
        assert!(validate_nft_script_scope(one_line_escape, false).is_err());

        // Vetor 2: sub-instrução maliciosa após `;` dentro da chain.
        let semicolon_delete = r#"
table inet netmonitor_fw {}
flush table inet netmonitor_fw
table inet netmonitor_fw {
    chain input {
        accept; delete table ip filter
    }
}
"#;
        assert!(matches!(
            validate_nft_script_scope(semicolon_delete, false),
            Err(ScopeViolation::ForbiddenDirective { .. })
        ));

        // Vetor 3: `define` ou `include` escondido após `;` dentro da chain.
        let semicolon_define = r#"
table inet netmonitor_fw {}
flush table inet netmonitor_fw
table inet netmonitor_fw {
    chain input {
        accept; define x = 1
    }
}
"#;
        assert!(matches!(
            validate_nft_script_scope(semicolon_define, false),
            Err(ScopeViolation::ForbiddenDirective { .. })
        ));

        // Vetor 4: trailing token após `}` que fecha a tabela raiz.
        let trailing_after_close = r#"
table inet netmonitor_fw {}
flush table inet netmonitor_fw
table inet netmonitor_fw {
    chain input {}
} flush ruleset
"#;
        assert!(validate_nft_script_scope(trailing_after_close, false).is_err());

        // Vetor 5: string multilinhas tentando fechar a tabela fora do parser.
        let multiline_quote = "table inet netmonitor_fw {\n    chain input {\n        comment \"open\n\" } }\ndelete chain ip filter DOCKER-USER\n}\n";
        assert!(matches!(
            validate_nft_script_scope(multiline_quote, false),
            Err(ScopeViolation::UnclosedQuote { .. })
        ));

        // Vetor 6: `add table` / `delete chain` / `reset` dentro da tabela.
        let inner_cmd = "table inet netmonitor_fw {\n    chain input {\n        delete chain ip filter DOCKER-USER\n    }\n}\n";
        assert!(matches!(
            validate_nft_script_scope(inner_cmd, false),
            Err(ScopeViolation::ForbiddenDirective { .. })
        ));
    }

    #[test]
    fn recusa_delete_ou_tabela_fora_de_netmonitor_fw() {
        let bad = format!("delete table ip filter\n{VALID_SCRIPT}");
        assert!(matches!(
            validate_nft_script_scope(&bad, true),
            Err(ScopeViolation::OutsideManagedTable { .. })
        ));

        let extra_table = format!("{VALID_SCRIPT}\ntable ip docker_hijack {{\n}}\n");
        assert!(matches!(
            validate_nft_script_scope(&extra_table, true),
            Err(ScopeViolation::OutsideManagedTable { .. })
        ));
    }

    #[test]
    fn recusa_chaves_desbalanceadas_e_falta_de_guarda() {
        let unbalanced = "table inet netmonitor_fw {\n    chain input {\n}\n";
        assert!(matches!(
            validate_nft_script_scope(unbalanced, false),
            Err(ScopeViolation::UnbalancedBraces { .. })
        ));

        let no_guard = "table inet netmonitor_fw {}\nflush table inet netmonitor_fw\ntable inet netmonitor_fw {\n    chain input {}\n}\n";
        assert_eq!(
            validate_nft_script_scope(no_guard, true),
            Err(ScopeViolation::MissingRequiredChain {
                chain: "management_guard_in"
            })
        );
        assert_eq!(validate_nft_script_scope(no_guard, false), Ok(()));
    }
}
