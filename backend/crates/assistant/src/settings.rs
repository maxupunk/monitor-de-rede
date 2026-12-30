//! Configurações do Assistente IA e gerenciamento de drivers.
//!
//! Armazenado em `system_settings`, chave [`STORAGE_KEY`], em formato JSON. As
//! chaves de API vão cifradas ([`sealed_keys`]): [`load`] e `persist` são as
//! únicas portas de leitura e gravação.

use sea_orm::{ConnectionTrait, DatabaseConnection};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{
    decider::config::AiDeciderSettings, google, ollama, proactive::config::AiProactiveSettings,
    response_style::AiResponseStyle,
};
use netmonitor_core::{
    ai::sealed_keys,
    models::system_settings,
    shared::errors::{AppError, AppResult},
};

/// Chave em `system_settings`.
pub use sealed_keys::STORAGE_KEY;

/// Valor exibido para chaves mascaradas no frontend.
pub const MASKED_KEY: &str = "********";

pub const OPENCODE_DEFAULT_BASE_URL: &str = "https://opencode.ai/zen/v1";
pub const DEFAULT_OPENCODE_MODEL: &str = "muse-spark-1.3-contributor-free";
pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://ollama:11434/v1";
pub const DEFAULT_OLLAMA_MODEL: &str = "lfm3-netmonitor:latest";
pub const DEFAULT_OLLAMA_NUM_CTX: u64 = 16_384;
pub const DEFAULT_OPENROUTER_MODEL: &str = "openrouter/free";

/// Deserializa campos de modelo de forma resiliente, aceitando tanto uma `String`
/// direta ("slug") quanto um objeto JSON contendo `{ "id": "slug", ... }` ou `{ "name": "slug", ... }`.
pub fn deserialize_optional_model_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum ModelInput {
        String(String),
        ObjectWithId { id: String },
        ObjectWithName { name: String },
        Fallback(serde_json::Value),
    }

    let opt = Option::<ModelInput>::deserialize(deserializer)?;
    Ok(opt.and_then(|input| {
        let val = match input {
            ModelInput::String(s) => s,
            ModelInput::ObjectWithId { id } => id,
            ModelInput::ObjectWithName { name } => name,
            ModelInput::Fallback(val) => val
                .get("id")
                .and_then(|v| v.as_str())
                .or_else(|| val.get("name").and_then(|v| v.as_str()))
                .unwrap_or("")
                .to_string(),
        };
        let trimmed = val.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiSettingsHelper {
    #[serde(default)]
    enabled: bool,
    #[serde(default = "default_driver")]
    active_driver: String,
    #[serde(default = "default_opencode_base_url")]
    opencode_base_url: Option<String>,
    #[serde(default)]
    opencode_api_key: Option<String>,
    #[serde(default)]
    opencode_api_key_unreadable: bool,
    #[serde(
        default = "default_opencode_model",
        deserialize_with = "deserialize_optional_model_id"
    )]
    opencode_model: Option<String>,
    #[serde(default)]
    openrouter_api_key: Option<String>,
    #[serde(default)]
    openrouter_api_key_unreadable: bool,
    #[serde(
        default = "default_openrouter_model",
        deserialize_with = "deserialize_optional_model_id"
    )]
    openrouter_model: Option<String>,
    #[serde(default)]
    google_api_key: Option<String>,
    #[serde(default)]
    google_api_key_unreadable: bool,
    #[serde(
        default = "default_google_model",
        deserialize_with = "deserialize_optional_model_id"
    )]
    google_model: Option<String>,
    #[serde(default = "default_ollama_base_url")]
    ollama_base_url: Option<String>,
    #[serde(
        default = "default_ollama_model",
        deserialize_with = "deserialize_optional_model_id"
    )]
    ollama_model: Option<String>,
    #[serde(default = "default_ollama_num_ctx")]
    ollama_num_ctx: Option<u64>,
    #[serde(default)]
    ollama_reasoning: bool,
    #[serde(default)]
    ollama_netmonitor_trained: Option<bool>,
    #[serde(default = "default_true")]
    allow_active_tools: bool,
    #[serde(default)]
    require_tool_confirmation: bool,
    /// Configuração antiga (antes de `actionMode`): `true` vira "pedir permissão".
    #[serde(default)]
    allow_actions: bool,
    #[serde(default)]
    action_mode: Option<AiAutomationMode>,
    #[serde(default)]
    container_actions: AiAutomationMode,
    #[serde(default)]
    response_style: AiResponseStyle,
    #[serde(default)]
    proactive: AiProactiveSettings,
    /// Gravada como `laya` antes do renome para Decisor.
    #[serde(default, alias = "laya")]
    decider: AiDeciderSettings,
    #[serde(default)]
    custom_system_prompt: Option<String>,
}

/// O modo de automação mora no núcleo (a política das ferramentas o lê).
pub use netmonitor_core::ai::automation::AiAutomationMode;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct AiSettings {
    pub enabled: bool,

    /// Driver ativo: "opencode" | "openrouter" | "google" | "ollama"
    pub active_driver: String,

    pub opencode_base_url: Option<String>,

    pub opencode_api_key: Option<String>,

    /// Há uma chave gravada que a `ENCRYPTION_KEY` atual não abre: é preciso
    /// salvá-la de novo.
    pub opencode_api_key_unreadable: bool,

    pub opencode_model: Option<String>,

    pub openrouter_api_key: Option<String>,

    /// O mesmo que `opencode_api_key_unreadable`, para o OpenRouter.
    pub openrouter_api_key_unreadable: bool,

    pub openrouter_model: Option<String>,

    pub google_api_key: Option<String>,

    /// O mesmo que `opencode_api_key_unreadable`, para o Google.
    pub google_api_key_unreadable: bool,

    pub google_model: Option<String>,

    pub ollama_base_url: Option<String>,

    pub ollama_model: Option<String>,

    /// Janela de contexto solicitada ao Ollama (num_ctx), padrão 16.384 tokens.
    #[ts(type = "number | null")]
    pub ollama_num_ctx: Option<u64>,

    /// Deixa o modelo raciocinar antes de responder (modelos que pensam, como
    /// o `lfm3`). Desligado por padrão: no benchmark de chat do Laya-tuning o
    /// raciocínio deixou a resposta ~7× mais lenta e gastava o teto de tokens
    /// do estilo Direto, saindo vazia.
    pub ollama_reasoning: bool,

    /// O modelo do Ollama foi treinado com as ferramentas do NetMonitor?
    /// `None` (padrão) detecta pelo nome ([`ollama::is_known_netmonitor_trained`]);
    /// `Some` é a escolha da tela, para um modelo que a própria pessoa ajustou.
    /// A tela volta para `None` ao trocar de modelo.
    pub ollama_netmonitor_trained: Option<bool>,

    /// Permite executar ferramentas ativas (ping, traceroute, scan de portas)
    pub allow_active_tools: bool,

    /// Exige confirmação do usuário antes de rodar ferramentas ativas
    pub require_tool_confirmation: bool,

    /// Ações (reconhecer/silenciar alerta, janela de manutenção, criar
    /// monitor, regras de alerta): desligadas (padrão), com confirmação ou
    /// automáticas com critério de risco.
    pub action_mode: AiAutomationMode,

    /// Iniciar, parar e reiniciar containers: desligado, com confirmação
    /// (padrão) ou automático com critério de risco.
    pub container_actions: AiAutomationMode,

    /// Quanto texto a IA devolve: direto (mínimo de tokens) ou normal.
    pub response_style: AiResponseStyle,

    /// O que a IA faz sozinha: resumo de incidente e resumo periódico.
    pub proactive: AiProactiveSettings,

    /// Decisor (via Ollaya): decide antes do chat quais ferramentas mandar.
    pub decider: AiDeciderSettings,

    pub custom_system_prompt: Option<String>,
}

impl<'de> Deserialize<'de> for AiSettings {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let h = AiSettingsHelper::deserialize(deserializer)?;
        Ok(Self {
            enabled: h.enabled,
            active_driver: h.active_driver,
            opencode_base_url: h.opencode_base_url,
            opencode_api_key: h.opencode_api_key,
            opencode_api_key_unreadable: h.opencode_api_key_unreadable,
            opencode_model: h.opencode_model,
            openrouter_api_key: h.openrouter_api_key,
            openrouter_api_key_unreadable: h.openrouter_api_key_unreadable,
            openrouter_model: h.openrouter_model,
            google_api_key: h.google_api_key,
            google_api_key_unreadable: h.google_api_key_unreadable,
            google_model: h.google_model,
            ollama_base_url: h.ollama_base_url,
            ollama_model: h.ollama_model,
            ollama_num_ctx: h.ollama_num_ctx,
            ollama_reasoning: h.ollama_reasoning,
            ollama_netmonitor_trained: h.ollama_netmonitor_trained,
            allow_active_tools: h.allow_active_tools,
            require_tool_confirmation: h.require_tool_confirmation,
            action_mode: h.action_mode.unwrap_or(if h.allow_actions {
                AiAutomationMode::Confirm
            } else {
                AiAutomationMode::Off
            }),
            container_actions: h.container_actions,
            response_style: h.response_style,
            proactive: h.proactive,
            decider: h.decider,
            custom_system_prompt: h.custom_system_prompt,
        })
    }
}

fn default_driver() -> String {
    "ollama".to_string()
}

fn default_opencode_base_url() -> Option<String> {
    Some(OPENCODE_DEFAULT_BASE_URL.to_string())
}

fn default_opencode_model() -> Option<String> {
    Some(DEFAULT_OPENCODE_MODEL.to_string())
}

fn default_openrouter_model() -> Option<String> {
    Some(DEFAULT_OPENROUTER_MODEL.to_string())
}

fn default_google_model() -> Option<String> {
    Some(google::DEFAULT_MODEL.to_string())
}

fn default_ollama_base_url() -> Option<String> {
    Some(DEFAULT_OLLAMA_BASE_URL.to_string())
}

fn default_ollama_model() -> Option<String> {
    Some(DEFAULT_OLLAMA_MODEL.to_string())
}

fn default_ollama_num_ctx() -> Option<u64> {
    Some(DEFAULT_OLLAMA_NUM_CTX)
}

const fn default_true() -> bool {
    true
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            active_driver: default_driver(),
            opencode_base_url: default_opencode_base_url(),
            opencode_api_key: None,
            opencode_api_key_unreadable: false,
            opencode_model: default_opencode_model(),
            openrouter_api_key: None,
            openrouter_api_key_unreadable: false,
            openrouter_model: default_openrouter_model(),
            google_api_key: None,
            google_api_key_unreadable: false,
            google_model: default_google_model(),
            ollama_base_url: default_ollama_base_url(),
            ollama_model: default_ollama_model(),
            ollama_num_ctx: Some(DEFAULT_OLLAMA_NUM_CTX),
            ollama_reasoning: false,
            ollama_netmonitor_trained: None,
            allow_active_tools: true,
            require_tool_confirmation: false,
            action_mode: AiAutomationMode::Off,
            container_actions: AiAutomationMode::default(),
            response_style: AiResponseStyle::default(),
            proactive: AiProactiveSettings::default(),
            decider: AiDeciderSettings::default(),
            custom_system_prompt: None,
        }
    }
}

impl AiSettings {
    /// O modelo de chat ativo foi treinado com as ferramentas do NetMonitor:
    /// o chat dispensa o roteamento do Decisor e manda o prompt enxuto. Só o
    /// Ollama tem essa família; a revisão das ações não muda.
    #[must_use]
    pub fn is_netmonitor_trained(&self) -> bool {
        if self.active_driver != "ollama" {
            return false;
        }
        self.ollama_netmonitor_trained.unwrap_or_else(|| {
            ollama::is_known_netmonitor_trained(
                self.ollama_model.as_deref().unwrap_or(DEFAULT_OLLAMA_MODEL),
            )
        })
    }

    /// Devolve uma cópia segura para ser enviada ao frontend, com chaves secretas mascaradas.
    pub fn masked_view(&self) -> Self {
        let mut view = self.clone();
        mask_secret(&mut view.opencode_api_key, view.opencode_api_key_unreadable);
        mask_secret(
            &mut view.openrouter_api_key,
            view.openrouter_api_key_unreadable,
        );
        mask_secret(&mut view.google_api_key, view.google_api_key_unreadable);
        // O Decisor vem junto: a chave dele também não sai.
        view.decider = masked_decider(view.decider);
        view
    }

    /// Mescla os valores mascarados enviados pelo frontend com os valores reais persistidos.
    ///
    /// Só restaura `opencode_api_key` quando o `opencode_base_url` coincide com o
    /// endereço já gravado (ou o padrão), impedindo exfiltração da chave ao trocar o host.
    ///
    /// # Errors
    ///
    /// Validação quando a URL do OpenCode mudou e a chave veio mascarada: a
    /// chave salva não vai para o novo host, e apagá-la em silêncio deixaria o
    /// provedor sem chave sem o operador saber — ele redigita.
    pub fn merge_unmasked(&mut self, existing: &AiSettings) -> AppResult<()> {
        if opencode_url_matches(
            self.opencode_base_url.as_deref(),
            existing.opencode_base_url.as_deref(),
        ) {
            restore_secret(
                (
                    &mut self.opencode_api_key,
                    &mut self.opencode_api_key_unreadable,
                ),
                (
                    &existing.opencode_api_key,
                    existing.opencode_api_key_unreadable,
                ),
            );
        } else if self.opencode_api_key.as_deref() == Some(MASKED_KEY) {
            return Err(AppError::validation(RETYPE_KEY_OPENCODE));
        } else {
            self.opencode_api_key_unreadable = false;
        }
        restore_secret(
            (
                &mut self.openrouter_api_key,
                &mut self.openrouter_api_key_unreadable,
            ),
            (
                &existing.openrouter_api_key,
                existing.openrouter_api_key_unreadable,
            ),
        );
        restore_secret(
            (
                &mut self.google_api_key,
                &mut self.google_api_key_unreadable,
            ),
            (&existing.google_api_key, existing.google_api_key_unreadable),
        );
        Ok(())
    }
}

/// A URL do OpenCode mudou com a chave mascarada.
const RETYPE_KEY_OPENCODE: &str = "A URL do OpenCode mudou: digite a API Key de novo. A chave salva não é enviada a outro endereço.";

/// A chave gravada foi cifrada com outra `ENCRYPTION_KEY`.
pub const KEY_UNREADABLE: &str = "A chave de API salva não pode ser lida, porque a chave de cifra \
    do servidor (ENCRYPTION_KEY) mudou. Digite a chave de API de novo e salve.";

/// O provedor ou a URL do Decisor mudou com a chave mascarada.
const RETYPE_KEY_DECIDER: &str = "O provedor ou a URL do Decisor mudou: digite a API Key de novo. A chave salva não é enviada a outro destino.";

/// Normaliza uma URL para comparação de destino de segredo (trim + sem `/` final).
fn normalize_secret_url<'a>(raw: Option<&'a str>, default: &'a str) -> &'a str {
    raw.map(|u| u.trim().trim_end_matches('/'))
        .filter(|u| !u.is_empty())
        .unwrap_or(default)
}

/// A URL pedida para o OpenCode aponta para o mesmo destino cuja chave está salva?
#[must_use]
pub fn opencode_url_matches(requested: Option<&str>, stored: Option<&str>) -> bool {
    let default = OPENCODE_DEFAULT_BASE_URL.trim_end_matches('/');
    normalize_secret_url(requested, default)
        .eq_ignore_ascii_case(normalize_secret_url(stored, default))
}

/// A listagem de modelos pede outra URL que não a salva? Listar pelo salvo é
/// leitura, de qualquer papel; apontar o servidor para outro endereço é
/// configurar a IA, e isso é do administrador.
#[must_use]
pub fn listing_overrides_saved(
    requested_url: Option<&str>,
    saved_url: Option<&str>,
    default_url: &str,
) -> bool {
    let default = default_url.trim_end_matches('/');
    requested_url.is_some_and(|url| !url.trim().is_empty())
        && !normalize_secret_url(requested_url, default)
            .eq_ignore_ascii_case(normalize_secret_url(saved_url, default))
}

impl netmonitor_core::ai::tools::ToolSettings for AiSettings {
    fn allow_active_tools(&self) -> bool {
        self.allow_active_tools
    }

    fn action_mode(&self) -> AiAutomationMode {
        self.action_mode
    }

    fn require_tool_confirmation(&self) -> bool {
        self.require_tool_confirmation
    }

    fn container_actions(&self) -> AiAutomationMode {
        self.container_actions
    }
}

/// Troca uma chave gravada pela máscara, para ir ao frontend. A ilegível também
/// está gravada: devolvida a máscara, ela é mantida.
pub fn mask_secret(key: &mut Option<String>, unreadable: bool) {
    if unreadable || key.as_deref().is_some_and(|key| !key.trim().is_empty()) {
        *key = Some(MASKED_KEY.to_string());
    }
}

/// A máscara voltou do frontend: vale a chave que já estava gravada, legível ou
/// não. Se a chave é ilegível, só o banco diz — nunca o formulário.
fn restore_secret(
    (key, unreadable): (&mut Option<String>, &mut bool),
    (stored, stored_unreadable): (&Option<String>, bool),
) {
    let keep = key.as_deref() == Some(MASKED_KEY);
    if keep {
        key.clone_from(stored);
    }
    *unreadable = keep && stored_unreadable;
}

/// A chave de que o provedor precisa, ou o motivo de não haver uma.
///
/// # Errors
///
/// Validação: chave ilegível ou ausente (`missing`).
pub fn require_key(key: Option<&str>, unreadable: bool, missing: &str) -> AppResult<String> {
    match key.filter(|key| !key.trim().is_empty()) {
        Some(key) => Ok(key.to_owned()),
        None if unreadable => Err(AppError::validation(KEY_UNREADABLE)),
        None => Err(AppError::validation(missing)),
    }
}

/// A chave do Google a usar numa consulta: a digitada ou, com a máscara (ou
/// nada) no lugar, a salva.
///
/// # Errors
///
/// Validação: chave ilegível ou ausente.
pub fn resolve_google_key(existing: &AiSettings, typed: Option<String>) -> AppResult<String> {
    let typed = typed.filter(|key| !key.trim().is_empty() && key != MASKED_KEY);
    let unreadable = typed.is_none() && existing.google_api_key_unreadable;
    require_key(
        typed.or_else(|| existing.google_api_key.clone()).as_deref(),
        unreadable,
        "Informe a chave de API do Google Gemini",
    )
}

/// Carrega as configurações de IA. Se não existir, retorna os padrões.
pub async fn load<C: ConnectionTrait>(db: &C) -> AppResult<AiSettings> {
    let mut s: AiSettings = system_settings::Model::get(db, STORAGE_KEY)
        .await?
        .and_then(|linha| linha.value)
        .and_then(|texto| sealed_keys::open(&texto))
        .and_then(|valor| serde_json::from_value(valor).ok())
        .unwrap_or_default();

    // Migração de modelos obsoletos / descontinuados no OpenRouter
    if s.openrouter_model.as_deref() == Some("meta-llama/llama-3.3-70b-instruct:free") {
        s.openrouter_model = Some(DEFAULT_OPENROUTER_MODEL.to_string());
    }

    Ok(s)
}

/// Salva as configurações de IA, mesclando chaves mascaradas com as existentes.
pub async fn save(db: &DatabaseConnection, mut new_settings: AiSettings) -> AppResult<AiSettings> {
    let tx = netmonitor_core::shared::transaction::begin_write(db).await?;
    let existing = load(&tx).await?;
    new_settings.merge_unmasked(&existing)?;
    new_settings.proactive = new_settings.proactive.normalized();
    // O Decisor tem card e endpoint próprios (`save_decider`): o formulário do
    // provedor não o altera, nem com uma cópia desatualizada.
    new_settings.decider = existing.decider;

    // Validações básicas
    match new_settings.active_driver.as_str() {
        "opencode" => {
            if new_settings
                .opencode_base_url
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
            {
                new_settings.opencode_base_url = Some(OPENCODE_DEFAULT_BASE_URL.to_string());
            }
            if new_settings
                .opencode_model
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
            {
                new_settings.opencode_model = Some(DEFAULT_OPENCODE_MODEL.to_string());
            }
            if new_settings.enabled {
                require_key(
                    new_settings.opencode_api_key.as_deref(),
                    new_settings.opencode_api_key_unreadable,
                    "Informe a API Key para o provedor OpenCode Go / Zen",
                )?;
            }
        }
        "openrouter" => {
            if new_settings
                .openrouter_model
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
                || new_settings.openrouter_model.as_deref()
                    == Some("meta-llama/llama-3.3-70b-instruct:free")
            {
                new_settings.openrouter_model = Some(DEFAULT_OPENROUTER_MODEL.to_string());
            }
            if new_settings.enabled {
                require_key(
                    new_settings.openrouter_api_key.as_deref(),
                    new_settings.openrouter_api_key_unreadable,
                    "Informe a API Key para o provedor OpenRouter",
                )?;
            }
        }
        "google" => {
            if new_settings
                .google_model
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
            {
                new_settings.google_model = default_google_model();
            }
            if new_settings.enabled {
                require_key(
                    new_settings.google_api_key.as_deref(),
                    new_settings.google_api_key_unreadable,
                    "Informe a chave de API do Google Gemini",
                )?;
            }
        }
        "ollama" => {
            if new_settings
                .ollama_model
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
            {
                new_settings.ollama_model = Some(DEFAULT_OLLAMA_MODEL.to_string());
            }
            if new_settings.enabled
                && new_settings
                    .ollama_base_url
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .is_empty()
            {
                return Err(AppError::validation("Informe a URL Base para o Ollama"));
            }
            if new_settings.ollama_num_ctx.is_none() || new_settings.ollama_num_ctx == Some(0) {
                new_settings.ollama_num_ctx = Some(DEFAULT_OLLAMA_NUM_CTX);
            }
        }
        outro => {
            return Err(AppError::validation(format!(
                "Driver desconhecido: '{outro}'. Use 'opencode', 'openrouter', 'google' ou 'ollama'."
            )));
        }
    }

    persist(&tx, &new_settings).await?;
    tx.commit().await?;
    forget_located_servers();
    Ok(new_settings)
}

/// A procura dos servidores locais recomeça com a configuração nova: o
/// Ollama/Ollaya que acabou de subir, ou a URL trocada, não espera o cache.
fn forget_located_servers() {
    ollama::OLLAMA.forget();
    crate::decider::locate::OLLAYA.forget();
}

/// Grava só a parte do Decisor, sem passar pelas validações do provedor: um
/// provedor mal configurado não pode impedir de ligar ou desligar o Decisor.
/// Devolve como a tela vê: a chave mascarada.
pub async fn save_decider(
    db: &DatabaseConnection,
    decider: AiDeciderSettings,
) -> AppResult<AiDeciderSettings> {
    let tx = netmonitor_core::shared::transaction::begin_write(db).await?;
    let mut settings = load(&tx).await?;
    settings.decider = with_stored_key(decider, &settings.decider)?.normalized();
    persist(&tx, &settings).await?;
    tx.commit().await?;
    forget_located_servers();
    Ok(masked_decider(settings.decider))
}

/// O Decisor como a tela vê: a chave mascarada.
#[must_use]
pub fn masked_decider(mut decider: AiDeciderSettings) -> AiDeciderSettings {
    mask_secret(&mut decider.api_key, decider.api_key_unreadable);
    decider
}

/// O formulário do Decisor pronto para uso (teste, download, lista de modelos):
/// a máscara volta a ser a chave gravada.
pub async fn resolve_decider<C: ConnectionTrait>(
    db: &C,
    form: AiDeciderSettings,
) -> AppResult<AiDeciderSettings> {
    Ok(with_stored_key(form, &load(db).await?.decider)?.normalized())
}

/// A máscara vira a chave gravada — só se o provedor e a URL base forem os
/// mesmos: trocar de provedor ou apontar para outro host nunca envia a chave
/// salva para um destino diferente. Se o novo destino pede chave, o operador
/// a redigita (erro de validação) em vez de ela sumir em silêncio.
fn with_stored_key(
    mut form: AiDeciderSettings,
    stored: &AiDeciderSettings,
) -> AppResult<AiDeciderSettings> {
    let preset_url = form.preset().default_base_url.trim_end_matches('/');
    let same_url = normalize_secret_url(Some(&form.base_url), preset_url)
        .eq_ignore_ascii_case(normalize_secret_url(Some(&stored.base_url), preset_url));
    if form.provider == stored.provider && same_url {
        restore_secret(
            (&mut form.api_key, &mut form.api_key_unreadable),
            (&stored.api_key, stored.api_key_unreadable),
        );
        return Ok(form);
    }
    form.api_key_unreadable = false;
    if form.api_key.as_deref() == Some(MASKED_KEY) {
        if form.preset().requires_key {
            return Err(AppError::validation(RETYPE_KEY_DECIDER));
        }
        form.api_key = None;
    }
    Ok(form)
}

async fn persist<C: ConnectionTrait>(db: &C, settings: &AiSettings) -> AppResult<()> {
    let valor = serde_json::to_value(settings)
        .map_err(|error| AppError::Internal(anyhow::Error::new(error)))?;
    let gravado = system_settings::Model::get(db, STORAGE_KEY)
        .await?
        .and_then(|linha| linha.value);
    let texto = sealed_keys::seal(valor, gravado.as_deref())?;
    system_settings::Model::set(db, STORAGE_KEY, Some(texto)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listar_pelo_salvo_nao_e_configurar_e_outra_url_e() {
        let salvo = Some("http://ollama:11434");
        let padrao = DEFAULT_OLLAMA_BASE_URL;
        assert!(!listing_overrides_saved(None, salvo, padrao));
        assert!(!listing_overrides_saved(Some("  "), salvo, padrao));
        assert!(!listing_overrides_saved(
            Some("HTTP://ollama:11434/"),
            salvo,
            padrao
        ));
        assert!(listing_overrides_saved(
            Some("http://169.254.169.254"),
            salvo,
            padrao
        ));
        // Sem URL salva, a padrão é o salvo.
        assert!(!listing_overrides_saved(Some(padrao), None, padrao));
    }

    #[test]
    fn test_deserialize_ai_settings_with_object_models() {
        let json_data = r#"{
            "enabled": true,
            "activeDriver": "openrouter",
            "opencodeBaseUrl": "https://opencode.ai/zen/v1",
            "opencodeApiKey": null,
            "opencodeModel": "zen-1",
            "openrouterApiKey": "test-openrouter-key-12345",
            "openrouterModel": {
                "id": "google/gemma-4-26b-a4b-it:free",
                "name": "Google: Gemma 4 26B A4B  (free)",
                "isFree": true,
                "description": "Gemma 4 26B A4B IT is an instruction-tuned...",
                "supportsTools": true
            },
            "ollamaBaseUrl": "http://10.0.0.200:11434/v1",
            "ollamaModel": "gemma4:e4b",
            "allowActiveTools": true,
            "requireToolConfirmation": false,
            "customSystemPrompt": null
        }"#;

        let settings: AiSettings =
            serde_json::from_str(json_data).expect("Must deserialize settings successfully");
        assert_eq!(settings.active_driver, "openrouter");
        assert_eq!(
            settings.openrouter_model.as_deref(),
            Some("google/gemma-4-26b-a4b-it:free")
        );
        assert_eq!(settings.ollama_model.as_deref(), Some("gemma4:e4b"));
    }

    #[test]
    fn test_deserialize_ai_settings_with_plain_string_models() {
        let json_data = r#"{
            "enabled": true,
            "activeDriver": "openrouter",
            "openrouterModel": "meta-llama/llama-3.3-70b-instruct"
        }"#;

        let settings: AiSettings =
            serde_json::from_str(json_data).expect("Must deserialize settings successfully");
        assert_eq!(
            settings.openrouter_model.as_deref(),
            Some("meta-llama/llama-3.3-70b-instruct")
        );
    }

    #[test]
    fn test_deserialize_ai_settings_with_name_object_model() {
        let json_data = r#"{
            "ollamaModel": {
                "name": "qwen2.5:7b"
            }
        }"#;

        let settings: AiSettings =
            serde_json::from_str(json_data).expect("Must deserialize settings successfully");
        assert_eq!(settings.ollama_model.as_deref(), Some("qwen2.5:7b"));
    }

    #[test]
    fn test_deserialize_ai_settings_with_null_and_empty_models() {
        let json_data = r#"{
            "openrouterModel": null,
            "opencodeModel": "",
            "ollamaModel": "   "
        }"#;

        let settings: AiSettings =
            serde_json::from_str(json_data).expect("Must deserialize settings successfully");
        assert_eq!(settings.openrouter_model, None);
        assert_eq!(settings.opencode_model, None);
        assert_eq!(settings.ollama_model, None);
    }

    #[test]
    fn chave_do_decider_volta_da_mascara_so_no_mesmo_provedor() {
        use crate::decider::providers::DeciderProvider;
        let stored = AiDeciderSettings {
            provider: DeciderProvider::Typesafe,
            api_key: Some("ts-secreta".into()),
            ..AiDeciderSettings::default()
        };
        let mesma = with_stored_key(masked_decider(stored.clone()), &stored).unwrap();
        assert_eq!(mesma.api_key.as_deref(), Some("ts-secreta"));

        let trocou = AiDeciderSettings {
            provider: DeciderProvider::Openai,
            ..masked_decider(stored.clone())
        };
        assert!(
            with_stored_key(trocou, &stored).is_err(),
            "a chave da TypeSafe não vai para a OpenAI: o operador redigita"
        );
        let sem_chave = AiDeciderSettings {
            provider: DeciderProvider::Ollaya,
            ..masked_decider(stored.clone())
        };
        assert_eq!(
            with_stored_key(sem_chave, &stored).unwrap().api_key,
            None,
            "provedor que dispensa chave só descarta a máscara"
        );
        let outra_url = AiDeciderSettings {
            base_url: "https://evil.example/v1".into(),
            ..masked_decider(stored.clone())
        };
        assert!(
            with_stored_key(outra_url, &stored).is_err(),
            "a chave salva não vai para outro host mesmo mantendo o provedor"
        );
        assert_eq!(masked_decider(stored).api_key.as_deref(), Some(MASKED_KEY));
    }

    #[test]
    fn chave_do_opencode_nao_e_desmascarada_para_outra_url() {
        let existing = AiSettings {
            opencode_base_url: Some("https://opencode.ai/zen/v1".into()),
            opencode_api_key: Some("segredo-opencode".into()),
            ..AiSettings::default()
        };

        let mut mesma_url = existing.masked_view();
        mesma_url.opencode_base_url = Some("https://opencode.ai/zen/v1/".into());
        mesma_url.merge_unmasked(&existing).unwrap();
        assert_eq!(
            mesma_url.opencode_api_key.as_deref(),
            Some("segredo-opencode")
        );

        let mut url_diferente = existing.masked_view();
        url_diferente.opencode_base_url = Some("https://atacante.example/v1".into());
        assert!(
            url_diferente.merge_unmasked(&existing).is_err(),
            "a chave não some em silêncio: o operador redigita"
        );

        // Chave nova digitada junto com a URL nova: vale a digitada.
        let mut redigitada = existing.masked_view();
        redigitada.opencode_base_url = Some("https://outro.example/v1".into());
        redigitada.opencode_api_key = Some("nova".into());
        redigitada.merge_unmasked(&existing).unwrap();
        assert_eq!(redigitada.opencode_api_key.as_deref(), Some("nova"));
    }

    #[test]
    fn configuracao_gravada_como_laya_continua_valendo() {
        let antiga: AiSettings =
            serde_json::from_str(r#"{ "laya": { "enabled": true, "model": "laya:en" } }"#).unwrap();
        assert!(antiga.decider.enabled);
        assert_eq!(antiga.decider.model, "laya:en");
        let gravada = serde_json::to_value(&antiga).unwrap();
        assert!(gravada.get("decider").is_some() && gravada.get("laya").is_none());
    }

    #[test]
    fn modelo_treinado_com_o_netmonitor_detecta_pelo_nome_ou_obedece_a_tela() {
        let padrao = AiSettings::default();
        assert!(
            padrao.is_netmonitor_trained(),
            "o padrão é o lfm3-netmonitor"
        );

        let generico = AiSettings {
            ollama_model: Some("qwen2.5:7b".into()),
            ..AiSettings::default()
        };
        assert!(!generico.is_netmonitor_trained());

        let marcado = AiSettings {
            ollama_netmonitor_trained: Some(true),
            ..generico.clone()
        };
        assert!(
            marcado.is_netmonitor_trained(),
            "modelo ajustado pela pessoa"
        );

        let desmarcado = AiSettings {
            ollama_netmonitor_trained: Some(false),
            ..AiSettings::default()
        };
        assert!(!desmarcado.is_netmonitor_trained());

        let nuvem = AiSettings {
            active_driver: "openrouter".into(),
            ollama_netmonitor_trained: Some(true),
            ..AiSettings::default()
        };
        assert!(!nuvem.is_netmonitor_trained(), "só vale para o Ollama");

        let antiga: AiSettings = serde_json::from_str(r#"{ "enabled": true }"#).unwrap();
        assert_eq!(antiga.ollama_netmonitor_trained, None);
    }

    #[test]
    fn acoes_em_container_pedem_confirmacao_por_padrao() {
        let antiga: AiSettings = serde_json::from_str(r#"{ "enabled": true }"#).unwrap();
        assert_eq!(antiga.container_actions, AiAutomationMode::Confirm);
        assert_eq!(
            AiSettings::default().container_actions,
            AiAutomationMode::Confirm
        );

        let auto: AiSettings = serde_json::from_str(r#"{ "containerActions": "auto" }"#).unwrap();
        assert_eq!(auto.container_actions, AiAutomationMode::Auto);
    }

    #[test]
    fn configuracao_antiga_sem_estilo_assume_o_modo_direto() {
        let settings: AiSettings = serde_json::from_str(r#"{ "enabled": true }"#).unwrap();
        assert_eq!(settings.response_style, AiResponseStyle::Concise);

        let normal: AiSettings = serde_json::from_str(r#"{ "responseStyle": "normal" }"#).unwrap();
        assert_eq!(normal.response_style, AiResponseStyle::Normal);
    }

    #[test]
    fn configuracao_antiga_nao_libera_acoes_nem_rotinas_automaticas() {
        let settings: AiSettings = serde_json::from_str(r#"{ "enabled": true }"#).unwrap();
        assert_eq!(settings.action_mode, AiAutomationMode::Off);
        assert!(!settings.proactive.incident_summaries);
    }

    #[test]
    fn acoes_liberadas_na_configuracao_antiga_continuam_pedindo_permissao() {
        let antiga: AiSettings = serde_json::from_str(r#"{ "allowActions": true }"#).unwrap();
        assert_eq!(antiga.action_mode, AiAutomationMode::Confirm);

        let nova: AiSettings =
            serde_json::from_str(r#"{ "allowActions": true, "actionMode": "auto" }"#).unwrap();
        assert_eq!(nova.action_mode, AiAutomationMode::Auto);

        let gravada = serde_json::to_value(&nova).unwrap();
        assert_eq!(gravada["actionMode"], "auto");
        assert!(gravada.get("allowActions").is_none());
    }
}
