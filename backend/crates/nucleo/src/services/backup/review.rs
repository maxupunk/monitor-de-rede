//! O que quem restaura precisa saber sobre o arquivo, além das contagens.
//!
//! A prévia e a restauração leem o mesmo fluxo de eventos e juntam aqui os
//! mesmos avisos: segredos que a chave daqui não abre, arquivo de uma versão
//! mais nova, tabela que não veio e vai ficar vazia.

use std::{cmp::Ordering, collections::HashSet};

use netmonitor_core::{build::compare_release, shared::crypto};

use super::{
    archive::{Event, Meta},
    catalog::{self, BackupScope, Store},
    service::BACKED_UP_TABLES,
};
use crate::{
    models::tables::label,
    services::shared::errors::{AppError, AppResult},
};

/// Quantos nomes de tabela um aviso cita antes de resumir.
const NAMED_TABLES: usize = 6;

/// Os achados da leitura de um arquivo.
#[derive(Debug, Default)]
pub struct Review {
    pub meta: Meta,
    /// Tabelas que o escopo grava e o arquivo traz.
    present: HashSet<(Store, String)>,
    /// Tabelas com linhas que este sistema não conhece.
    unknown: Vec<String>,
    unreadable_secrets: bool,
    vpn_rows: bool,
}

impl Review {
    /// Anota o que o evento revela.
    pub fn observe(&mut self, event: &Event) {
        match event {
            Event::Meta(meta) => self.meta = meta.clone(),
            Event::Secret(secret) => self.unreadable_secrets = crypto::decrypt(secret).is_err(),
            Event::Rows { .. } => {}
            Event::TableEnd {
                store,
                table,
                rows,
                accepted,
            } => {
                if *accepted {
                    self.vpn_rows |= table == "vpn_servers" && *rows > 0;
                    self.present.insert((*store, table.clone()));
                } else if *rows > 0 && !catalog::is_known(*store, table) {
                    self.unknown.push(table.clone());
                }
            }
        }
    }

    /// Recusa o arquivo que não traz nenhuma tabela do escopo: restaurá-lo
    /// apagaria tudo sem pôr nada no lugar.
    ///
    /// # Errors
    ///
    /// Nenhuma tabela reconhecida.
    pub fn ensure_has_content(&self) -> AppResult<()> {
        if self.present.is_empty() {
            return Err(AppError::validation(
                "O arquivo não traz nenhuma tabela do NetMonitor. Nada foi alterado.",
            ));
        }
        Ok(())
    }

    /// Os avisos, na ordem de gravidade.
    #[must_use]
    pub fn warnings(&self, app_version: &str) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.unreadable_secrets {
            warnings.push(
                "Os segredos deste backup foram cifrados com outra ENCRYPTION_KEY: senhas, \
                 credenciais SNMP e chaves da VPN não vão funcionar. Use nesta instalação a mesma \
                 chave da original ou cadastre as credenciais de novo."
                    .to_owned(),
            );
        }
        if let Some(theirs) = self.meta.app_version.as_deref() {
            if compare_release(theirs, app_version) == Some(Ordering::Greater) {
                warnings.push(format!(
                    "O backup foi feito numa versão mais nova ({theirs}) do que esta \
                     ({app_version}): o que só existe lá se perde. Atualize o NetMonitor antes de \
                     restaurar."
                ));
            }
        }
        if !self.unknown.is_empty() {
            warnings.push(format!(
                "Esta versão não conhece estas tabelas do arquivo, e elas não serão restauradas: {}.",
                self.unknown.join(", ")
            ));
        }
        let missing = self.missing();
        if !missing.is_empty() {
            warnings.push(format!(
                "O arquivo não traz estes dados, e eles ficam vazios depois da restauração: {}.",
                named(&missing)
            ));
        }
        if self.vpn_rows {
            warnings.push(
                "O servidor VPN em execução continua com a configuração de antes: depois de \
                 restaurar, abra a VPN e salve o servidor para aplicar a do backup."
                    .to_owned(),
            );
        }
        warnings
    }

    /// As tabelas do escopo que não vieram no arquivo.
    fn missing(&self) -> Vec<&'static str> {
        let expected: Vec<(Store, &'static str)> = match self.meta.scope {
            BackupScope::Config => BACKED_UP_TABLES
                .iter()
                .map(|table| (Store::Main, *table))
                .collect(),
            BackupScope::Full => [Store::Main, Store::Logs]
                .into_iter()
                .flat_map(|store| catalog::full_tables(store).map(move |io| (store, io.name)))
                .collect(),
        };
        expected
            .into_iter()
            .filter(|(store, table)| !self.present.contains(&(*store, (*table).to_owned())))
            .map(|(_, table)| table)
            .collect()
    }
}

fn named(tables: &[&'static str]) -> String {
    let mut text = tables
        .iter()
        .take(NAMED_TABLES)
        .map(|table| label(table))
        .collect::<Vec<_>>()
        .join(", ");
    if tables.len() > NAMED_TABLES {
        text.push_str(&format!(" e mais {}", tables.len() - NAMED_TABLES));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lido(eventos: Vec<Event>) -> Review {
        let mut review = Review::default();
        for evento in &eventos {
            review.observe(evento);
        }
        review
    }

    fn fim(table: &str, rows: usize, accepted: bool) -> Event {
        Event::TableEnd {
            store: Store::Main,
            table: table.into(),
            rows,
            accepted,
        }
    }

    fn configuracao_inteira() -> Vec<Event> {
        BACKED_UP_TABLES.iter().map(|t| fim(t, 0, true)).collect()
    }

    #[test]
    fn arquivo_inteiro_da_mesma_versao_nao_tem_aviso() {
        let mut eventos = vec![Event::Meta(Meta {
            app_version: Some("v1.0.9 (abc)".into()),
            ..Meta::default()
        })];
        eventos.push(Event::Secret(crypto::encrypt("public").unwrap()));
        eventos.extend(configuracao_inteira());
        let review = lido(eventos);
        review.ensure_has_content().unwrap();
        assert_eq!(review.warnings("1.0.9 (def)"), Vec::<String>::new());
    }

    #[test]
    fn chave_diferente_versao_mais_nova_e_tabela_desconhecida_avisam() {
        let mut eventos = vec![
            Event::Meta(Meta {
                app_version: Some("v1.2.0 (abc)".into()),
                ..Meta::default()
            }),
            Event::Secret("bmFvIGZvaSBlc3RhIGNoYXZlIHF1ZSBjaWZyb3UgaXN0byBhcXVp".into()),
            fim("tabela_do_futuro", 3, false),
            // Conhecida, só não é deste escopo: não é perda.
            fim("users", 3, false),
        ];
        eventos.extend(configuracao_inteira());
        let avisos = lido(eventos).warnings("v1.0.9 (def)").join("\n");
        assert!(avisos.contains("ENCRYPTION_KEY"), "{avisos}");
        assert!(avisos.contains("versão mais nova"), "{avisos}");
        assert!(avisos.contains("tabela_do_futuro"), "{avisos}");
        assert!(!avisos.contains("users"), "{avisos}");
    }

    #[test]
    fn tabela_que_nao_veio_e_citada_e_arquivo_vazio_e_recusado() {
        let avisos = lido(vec![fim("sites", 1, true)])
            .warnings("1.0.9")
            .join("\n");
        assert!(avisos.contains("Dispositivos"), "{avisos}");
        assert!(lido(vec![fim("users", 1, false)])
            .ensure_has_content()
            .is_err());
    }
}
