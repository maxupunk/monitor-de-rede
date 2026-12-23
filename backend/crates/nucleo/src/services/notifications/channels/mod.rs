//! Os quatro canais de entrega (§8.9).

pub mod discord;
pub mod email;
pub mod telegram;
pub mod webhook;
pub mod webpush;

/// Escapa o mínimo para um corpo HTML: a mensagem carrega nome de dispositivo
/// digitado pelo operador, e um `<` solto quebraria o e-mail e faria o Telegram
/// recusar a mensagem.
pub(crate) fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Corta em `max` caracteres, com reticências — os limites de Telegram e
/// Discord contam caracteres, e a mensagem que passa deles é recusada inteira.
pub(crate) fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// Como [`truncate_chars`], para limite contado em bytes.
pub(crate) fn truncate_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max.saturating_sub('…'.len_utf8());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn o_corte_respeita_o_limite_e_nao_parte_caractere() {
        assert_eq!(truncate_chars("ação", 4), "ação");
        assert_eq!(truncate_chars("açãozinha", 5), "ação…");
        let cortado = truncate_bytes(&"ã".repeat(100), 50);
        assert!(cortado.len() <= 50 && cortado.ends_with('…'));
        assert_eq!(truncate_bytes("curto", 50), "curto");
    }
}
