//! Configuração do agente, lida do ambiente do host remoto.
//!
//! | Variável              | Padrão                          |
//! |-----------------------|---------------------------------|
//! | `AGENT_SERVER_URL`    | obrigatória                     |
//! | `AGENT_ENROLL_CODE`   | usada só se ainda não há token  |
//! | `AGENT_TOKEN`         | lido de `AGENT_TOKEN_FILE`      |
//! | `AGENT_TOKEN_FILE`    | `<state>/token`; o agente local lê o que a central grava (ADR 014) |
//! | `AGENT_STATE_DIR`     | `/var/lib/netmonitor-agent`     |
//! | `AGENT_ALLOW`         | `read,lifecycle,monitor,discovery` (`device_io` libera plugins de dispositivo; `throughput`, testes de vazão) |
//! | `AGENT_DEVICE_CIDRS`  | vazio = qualquer rede privada; restringe o alvo dos plugins e dos testes de vazão |
//! | `AGENT_DATABASE_TARGETS` | vazio = nenhum; `IP:porta` ou `faixa:porta` liberados para a ponte de banco (exige `database` em `AGENT_ALLOW`) |
//! | `AGENT_OUTBOX_MAX`    | 10 000 eventos (e, sempre, no máximo 64 MiB); acima disso saem os mais antigos |
//! | `HOST_PROC`/`HOST_ROOT` | `/proc` e `/`                 |

use std::path::{Path, PathBuf};

use crate::services::agents::policy::Policy;

use super::tunnel::{parse_targets, TunnelTarget};

#[cfg(windows)]
pub const DEFAULT_STATE_DIR: &str = r"C:\ProgramData\NetMonitorAgent";
#[cfg(not(windows))]
pub const DEFAULT_STATE_DIR: &str = "/var/lib/netmonitor-agent";
const DEFAULT_OUTBOX_MAX: usize = 10_000;
const ENV_FILE_NAME: &str = "agent.env";

#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub server_url: String,
    pub enroll_code: Option<String>,
    pub token: Option<String>,
    /// Onde o token fica (ou de onde é lido, no agente local).
    pub token_file: Option<PathBuf>,
    pub state_dir: PathBuf,
    pub policy: Policy,
    pub outbox_max: usize,
    /// Bancos que a ponte pode alcançar (ADR 013).
    pub database_targets: Vec<TunnelTarget>,
}

fn env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Caminho padrão do arquivo `agent.env` lido na inicialização quando as
/// variáveis não chegam pelo ambiente do processo (ex.: Windows Service, ADR 034).
#[must_use]
pub fn default_env_file_path() -> PathBuf {
    if let Some(explicit) = env("AGENT_ENV_FILE") {
        return PathBuf::from(explicit);
    }
    let state_dir = env("AGENT_STATE_DIR").map_or_else(|| DEFAULT_STATE_DIR.into(), PathBuf::from);
    state_dir.join(ENV_FILE_NAME)
}

/// Interpreta linhas `CHAVE=VALOR` de um `agent.env`, ignorando comentários,
/// linhas vazias e eventual BOM UTF-8.
#[must_use]
pub fn parse_env_file(contents: &str) -> Vec<(String, String)> {
    let stripped = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    stripped
        .lines()
        .filter_map(|raw_line| {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (raw_key, raw_value) = line.split_once('=')?;
            let key = raw_key.trim();
            if key.is_empty() {
                return None;
            }
            let mut value = raw_value.trim();
            if value.len() >= 2
                && ((value.starts_with('"') && value.ends_with('"'))
                    || (value.starts_with('\'') && value.ends_with('\'')))
            {
                value = &value[1..value.len() - 1];
            }
            Some((key.to_string(), value.to_string()))
        })
        .collect()
}

/// Carrega variáveis ausentes do processo a partir de um arquivo `agent.env`.
///
/// Variáveis já presentes no ambiente do processo têm precedência e não são
/// sobrescritas. Deve ser chamada na partida, antes de subir o runtime async.
pub fn load_env_file_defaults(path: &Path) -> usize {
    let Ok(contents) = std::fs::read_to_string(path) else {
        return 0;
    };
    let mut loaded = 0;
    for (key, value) in parse_env_file(&contents) {
        if std::env::var_os(&key).is_none() {
            std::env::set_var(key, value);
            loaded += 1;
        }
    }
    loaded
}

/// Carrega `<state_dir>/agent.env` (ou `AGENT_ENV_FILE`) antes de ler o ambiente.
pub fn load_default_env_file() -> usize {
    load_env_file_defaults(&default_env_file_path())
}

impl AgentConfig {
    /// # Errors
    ///
    /// URL da central ausente ou política com permissão desconhecida.
    pub fn from_env() -> Result<Self, String> {
        let server_url = env("AGENT_SERVER_URL")
            .ok_or("AGENT_SERVER_URL é obrigatória (ex.: http://10.8.0.1:3333)")?;
        let policy = Policy::parse(&env("AGENT_ALLOW").unwrap_or_default())?;
        let database_targets = parse_targets(&env("AGENT_DATABASE_TARGETS").unwrap_or_default())?;
        Ok(Self {
            server_url: normalize_server_url(&server_url)?,
            enroll_code: env("AGENT_ENROLL_CODE"),
            token: env("AGENT_TOKEN"),
            token_file: env("AGENT_TOKEN_FILE").map(PathBuf::from),
            state_dir: env("AGENT_STATE_DIR")
                .map_or_else(|| DEFAULT_STATE_DIR.into(), PathBuf::from),
            policy,
            outbox_max: env("AGENT_OUTBOX_MAX")
                .and_then(|value| value.parse().ok())
                .filter(|value| *value > 0)
                .unwrap_or(DEFAULT_OUTBOX_MAX),
            database_targets,
        })
    }

    #[must_use]
    pub fn token_path(&self) -> PathBuf {
        self.token_file
            .clone()
            .unwrap_or_else(|| self.state_dir.join("token"))
    }

    #[must_use]
    pub fn outbox_path(&self) -> PathBuf {
        self.state_dir.join("deliveries.jsonl")
    }

    /// O buffer dos agentes até o protocolo 12, noutro formato.
    #[must_use]
    pub fn legacy_outbox_path(&self) -> PathBuf {
        self.state_dir.join("outbox.json")
    }

    /// Endereço do canal: `http` vira `ws`, `https` vira `wss`.
    #[must_use]
    pub fn websocket_url(&self) -> String {
        websocket_url(&self.server_url)
    }
}

/// # Errors
///
/// Esquema diferente de http/https.
pub fn normalize_server_url(raw: &str) -> Result<String, String> {
    let url = raw.trim().trim_end_matches('/').to_string();
    if url.starts_with("http://") || url.starts_with("https://") {
        Ok(url)
    } else {
        Err(format!(
            "AGENT_SERVER_URL precisa começar com http:// ou https://: {raw}"
        ))
    }
}

#[must_use]
pub fn websocket_url(server_url: &str) -> String {
    let base = server_url
        .strip_prefix("https://")
        .map(|rest| format!("wss://{rest}"))
        .or_else(|| {
            server_url
                .strip_prefix("http://")
                .map(|rest| format!("ws://{rest}"))
        })
        .unwrap_or_else(|| server_url.to_string());
    format!("{base}/api/agents/connect")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_do_canal_segue_o_esquema_da_central() {
        assert_eq!(
            websocket_url("http://10.8.0.1:3333"),
            "ws://10.8.0.1:3333/api/agents/connect"
        );
        assert_eq!(
            websocket_url("https://monitor.exemplo.com"),
            "wss://monitor.exemplo.com/api/agents/connect"
        );
        assert_eq!(
            normalize_server_url("http://10.8.0.1:3333/").expect("url"),
            "http://10.8.0.1:3333"
        );
        assert!(normalize_server_url("10.8.0.1:3333").is_err());
    }

    #[test]
    fn parse_env_file_ignora_comentarios_bom_e_aspas() {
        let raw = "\u{feff}# comentário\n\nAGENT_SERVER_URL=https://central.exemplo.com\r\nAGENT_ALLOW=\"read,runner_native\"\r\nAGENT_RUNNER_BIN_DIR='C:\\Runner\\bin'\nLINHA_SEM_IGUAL\n=sem_chave\n";
        let pairs = parse_env_file(raw);
        assert_eq!(
            pairs,
            vec![
                (
                    "AGENT_SERVER_URL".to_string(),
                    "https://central.exemplo.com".to_string()
                ),
                ("AGENT_ALLOW".to_string(), "read,runner_native".to_string()),
                (
                    "AGENT_RUNNER_BIN_DIR".to_string(),
                    r"C:\Runner\bin".to_string()
                ),
            ]
        );
    }

    #[test]
    #[serial_test::serial]
    fn load_env_file_defaults_preenche_ausentes_e_preserva_existentes() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("agent.env");
        std::fs::write(
            &path,
            "NETMONITOR_TEST_ENV_A=do_arquivo\nNETMONITOR_TEST_ENV_B=valor_b\n",
        )
        .expect("write");
        std::env::set_var("NETMONITOR_TEST_ENV_A", "do_processo");
        std::env::remove_var("NETMONITOR_TEST_ENV_B");

        let count = load_env_file_defaults(&path);
        assert_eq!(count, 1);
        assert_eq!(
            std::env::var("NETMONITOR_TEST_ENV_A").as_deref(),
            Ok("do_processo")
        );
        assert_eq!(
            std::env::var("NETMONITOR_TEST_ENV_B").as_deref(),
            Ok("valor_b")
        );

        std::env::remove_var("NETMONITOR_TEST_ENV_A");
        std::env::remove_var("NETMONITOR_TEST_ENV_B");
    }
}
