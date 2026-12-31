//! Escape centralizado e parsing de saída de equipamentos (DRY entre `vpn`,
//! `network` e `firewall`).
//!
//! Todos os geradores de config/script (`uci`, RouterOS, WireGuard) devem
//! passar strings dinâmicas por estas funções antes de interpolá-las.

/// Remove caracteres de controle e quebras de linha.
#[must_use]
pub fn strip_controls(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() && *c != '\r' && *c != '\n' && *c != '\t')
        .collect()
}

/// Alias semântico para valores interpolados em arquivos `.conf` do WireGuard.
#[must_use]
pub fn escape_wg_value(s: &str) -> String {
    strip_controls(s)
}

/// Escape para comandos UCI / shell POSIX.
///
/// Remove controles/quebras e escapa aspas simples fechando a string,
/// inserindo uma aspas simples escapada e reabrindo.
#[must_use]
pub fn escape_uci(s: &str) -> String {
    strip_controls(s).replace('\'', "'\\''")
}

/// Escape para comandos RouterOS (MikroTik).
///
/// Remove controles/quebras e escapa aspas duplas e barras invertidas.
#[must_use]
pub fn escape_routeros(s: &str) -> String {
    strip_controls(s).replace('\\', "\\\\").replace('"', "\\\"")
}

/// Sanitiza um nome para uso em nome de arquivo.
#[must_use]
pub fn sanitize_file_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for (idx, c) in s.chars().enumerate() {
        if c.is_control() || c == '/' || c == '\\' || c == '\0' || (idx == 0 && c == '.') {
            out.push('_');
        } else {
            out.push(c);
        }
    }
    out
}

/// Divide uma linha `terse` do RouterOS preservando valores entre aspas.
#[must_use]
pub fn split_terse_tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '\\' if in_quotes => {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            }
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            other => current.push(other),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Detecta erro na saída de um comando RouterOS (o RouterOS devolve erros em
/// texto mesmo com `exit_code == 0`).
#[must_use]
pub fn routeros_failure_message(
    stdout: &str,
    stderr: &str,
    exit_code: Option<i32>,
) -> Option<String> {
    const MARKS: [&str; 8] = [
        "failure:",
        "syntax error",
        "expected ",
        "bad command name",
        "no such item",
        "input does not match",
        "not enough permissions",
        "ambiguous value",
    ];
    let text = format!("{stdout}\n{stderr}");
    let lower = text.to_ascii_lowercase();
    if MARKS.iter().any(|mark| lower.contains(mark)) || exit_code.is_some_and(|code| code != 0) {
        Some(text.trim().to_owned())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_controls_remove_quebras_e_controles() {
        assert_eq!(strip_controls("a\nb\tc\r"), "abc");
        assert_eq!(
            strip_controls("chave\n[Peer]\nInjetado"),
            "chave[Peer]Injetado"
        );
    }

    #[test]
    fn escape_uci_escapa_aspas_simples() {
        assert_eq!(escape_uci("public"), "public");
        assert_eq!(escape_uci("o'neil"), "o'\\''neil");
        assert_eq!(escape_uci("a\nb"), "ab");
    }

    #[test]
    fn escape_routeros_escapa_aspas_e_barras() {
        assert_eq!(escape_routeros("pub"), "pub");
        assert_eq!(escape_routeros("a\\b"), "a\\\\b");
        assert_eq!(escape_routeros("a\"b"), "a\\\"b");
        assert_eq!(escape_routeros("a\nb"), "ab");
    }

    #[test]
    fn split_terse_tokens_preserva_aspas() {
        let tokens = split_terse_tokens("0 D comment=\"nm:abc def\" chain=input");
        assert_eq!(tokens, vec!["0", "D", "comment=nm:abc def", "chain=input"]);
    }

    #[test]
    fn routeros_failure_detecta_erro_textual_com_exit_zero() {
        assert!(routeros_failure_message("", "", Some(0)).is_none());
        assert!(
            routeros_failure_message("failure: already have such entry", "", Some(0)).is_some()
        );
        assert!(routeros_failure_message("ok", "", Some(1)).is_some());
    }
}
