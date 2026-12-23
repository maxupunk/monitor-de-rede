//! O sandbox Rhai que executa uma ação de plugin.
//!
//! # O que o script enxerga
//!
//! Só o que é registrado aqui: o objeto `device` (passado como primeiro
//! argumento de cada ação) e um punhado de utilitários de texto. Não há
//! `import` (feature `no_module`), nem `eval`, nem acesso a arquivo, processo
//! ou rede. A única saída do sandbox é `device.ssh/run/telnet/http`, e cada
//! uma passa por três portas, nesta ordem:
//!
//! 1. o transporte precisa estar declarado no manifesto;
//! 2. o efeito da chamada ([`effect::classify_command`]/[`effect::classify_http`])
//!    não pode exceder o da ação — ação de leitura que tenta escrever é
//!    **recusada**, não perguntada;
//! 3. o [`AccessGate`] da execução aprova (ou pergunta ao operador).
//!
//! # Segredos
//!
//! O script nunca recebe senha. Ele escreve `{{username}}`/`{{password}}` onde
//! precisar (corpo de login, `sudo -S`), e a troca acontece aqui, no último
//! instante antes do transporte. O transcript guarda o texto com o marcador,
//! e toda saída passa pela máscara antes de ser registrada.
//!
//! # Limites
//!
//! Orçamento de operações, profundidade, tamanho de string/lista/mapa e um
//! prazo de relógio. O tempo que uma chamada passa esperando aprovação é
//! devolvido ao prazo: o operador pensando não pode derrubar a execução.
//! Uma chamada longa (`device.ssh_live`, até 5 min) estica o prazo para
//! caber inteira, mais uma folga — nunca além do teto de duas vezes o prazo.
//!
//! # Andamento ao vivo
//!
//! `device.ssh_live(cmd, #{ progress })` lê a saída linha a linha enquanto o
//! comando roda; cada linha que casa com o padrão vira uma
//! [`ProgressSample`] (bps normalizado) entregue ao observador de andamento
//! da execução. `device.progress(#{ flow, bps })` emite à mão.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};

use regex::Regex;
use rhai::{Dynamic, Engine, EvalAltResult, Map, Scope, AST};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use ts_rs::TS;

use super::{
    effect::{self, Effect},
    gate::{AccessGate, AccessRequest},
    manifest::TransportKind,
    transport::{
        DeviceIoCall, DeviceIoReply, DeviceTransport, Endpoint, HttpRequest, LineSink, Login,
    },
};
use netmonitor_core::shared::{errors::AppError, text::truncate_chars};

/// Quanto de cada saída entra no transcript. O script recebe a saída inteira.
const TRANSCRIPT_OUTPUT_CHARS: usize = 8_000;
const DEFAULT_CALL_TIMEOUT_MS: u64 = 30_000;
/// Prazo máximo de um `device.ssh_live` (um teste de vazão de 60 s com
/// instalação e aquecimento cabe com folga).
pub const MAX_LIVE_TIMEOUT_MS: u64 = 300_000;
/// Tempo que sobra ao script, depois de um `ssh_live`, para tratar a saída.
const LIVE_GRACE: Duration = Duration::from_secs(30);
/// Amostras de andamento por segundo que uma execução publica; o excesso é
/// descartado (um laço de `device.progress` não inunda o SSE).
const MAX_SAMPLES_PER_SECOND: u32 = 20;
/// Taxa acima disto (10 Tbit/s) é leitura errada, não amostra.
const MAX_BPS: f64 = 1e13;
pub(super) const CANCELLED: &str = "execução cancelada pelo operador";
pub(super) const OUT_OF_TIME: &str = "a execução passou do tempo limite";
/// Prazo do consolidado de uma frota: cálculo puro, sem equipamento.
const REDUCE_DEADLINE: Duration = Duration::from_secs(60);
/// De quanto em quanto tempo o `sleep` do script confere se deve parar.
const SLEEP_SLICE: Duration = Duration::from_millis(50);
const PASSWORD_PLACEHOLDER: &str = "{{password}}";
const USERNAME_PLACEHOLDER: &str = "{{username}}";

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_operations: u64,
    pub deadline: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_operations: 5_000_000,
            deadline: Duration::from_secs(5 * 60),
        }
    }
}

/// O que o script sabe do equipamento (`device.info`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: i64,
    pub name: String,
    pub ip: String,
    pub vendor: Option<String>,
    pub model: Option<String>,
    pub platform: String,
    pub firmware: Option<String>,
}

/// Como alcançar o equipamento por um transporte.
#[derive(Debug, Clone)]
pub struct AccessProfile {
    pub login: Login,
    pub port: u16,
    pub https: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Credentials {
    pub ssh: Option<AccessProfile>,
    pub http: Option<AccessProfile>,
    pub telnet: Option<AccessProfile>,
}

impl Credentials {
    fn profile(&self, transport: TransportKind) -> Option<&AccessProfile> {
        match transport {
            TransportKind::Ssh => self.ssh.as_ref(),
            TransportKind::Http => self.http.as_ref(),
            TransportKind::Telnet => self.telnet.as_ref(),
        }
    }

    fn secrets(&self) -> Vec<String> {
        [&self.ssh, &self.http, &self.telnet]
            .iter()
            .filter_map(|profile| profile.as_ref())
            .filter_map(|profile| profile.login.password.clone())
            .filter(|password| !password.is_empty())
            .collect()
    }
}

/// Uma linha do registro da execução.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct TranscriptEntry {
    pub seq: u32,
    /// `ssh`, `http`, `telnet`, `log`, `denied` ou `error`.
    pub kind: String,
    pub request: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub effect: Option<Effect>,
    /// Código de saída (SSH) ou status HTTP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub status: Option<i64>,
    pub output: String,
    #[ts(type = "number")]
    pub duration_ms: u64,
    pub origin: String,
    pub at: String,
}

pub type Observer = Arc<dyn Fn(&TranscriptEntry) + Send + Sync>;

/// O sentido de uma amostra, do ponto de vista de quem roda o comando:
/// `tx` envia, `rx` recebe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub enum ProgressFlow {
    Tx,
    Rx,
}

impl ProgressFlow {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "tx" => Some(Self::Tx),
            "rx" => Some(Self::Rx),
            _ => None,
        }
    }
}

/// Uma amostra de andamento — `device.ssh_live` com `progress` ou
/// `device.progress`. Não é gravada: vai ao SSE (`plugin:run_progress`) e a
/// quem pediu a execução.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../frontend/src/bindings/")]
pub struct ProgressSample {
    /// Milissegundos desde o começo da execução.
    #[ts(type = "number")]
    pub t_ms: u64,
    pub flow: ProgressFlow,
    /// Bits por segundo.
    pub bps: f64,
}

pub type ProgressObserver = Arc<dyn Fn(&ProgressSample) + Send + Sync>;

/// Taxa em bps a partir do número e da unidade como os equipamentos a
/// escrevem: `94.5` + `Mbps` (RouterOS), `94.0` + `Mbits/sec` (iperf3), com
/// ou sem espaço, sem diferença de maiúsculas. Sem unidade, bps. Unidade de
/// bytes (`MB/s`, `MBytes`) ou desconhecida: `None` — melhor perder a amostra
/// que mostrar um número oito vezes errado.
#[must_use]
pub fn parse_rate(value: &str, unit: Option<&str>) -> Option<f64> {
    let number: f64 = value.trim().replace(',', ".").parse().ok()?;
    let unit: String = unit
        .unwrap_or("bps")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if unit.contains('B') {
        return None;
    }
    let unit = unit.to_ascii_lowercase();
    let base = unit
        .strip_suffix("/sec")
        .or_else(|| unit.strip_suffix("/s"))
        .or_else(|| unit.strip_suffix("ps"))?;
    let prefix = base
        .strip_suffix("bits")
        .or_else(|| base.strip_suffix("bit"))
        .or_else(|| base.strip_suffix('b'))?;
    let multiplier = match prefix {
        "" => 1.0,
        "k" => 1e3,
        "m" => 1e6,
        "g" => 1e9,
        "t" => 1e12,
        _ => return None,
    };
    let bps = number * multiplier;
    (bps.is_finite() && (0.0..=MAX_BPS).contains(&bps)).then_some(bps)
}

/// Prefixo do `kind` do aviso "começou este acesso" que o observador recebe
/// antes da resposta (não entra no transcript): quem espera vê o que está
/// rodando agora, e não só o que já terminou.
pub const STEP_PREFIX: &str = "step:";

/// Outro plugin que este pode chamar (`device.use_plugin`).
#[derive(Debug, Clone)]
pub struct LibraryPlugin {
    pub slug: String,
    pub manifest: super::manifest::PluginManifest,
    pub script: String,
}

/// O que a execução recebe além do equipamento: configuração guardada,
/// segredos a mascarar e plugins reaproveitáveis.
#[derive(Debug, Clone, Default)]
pub struct Extras {
    /// `{ "fleet": {…}, "device": {…} }` — `device.settings` no script.
    pub settings: Value,
    /// Segredos da configuração (senha do Wi-Fi), mascarados na saída.
    pub secrets: Vec<String>,
    pub library: Vec<LibraryPlugin>,
    /// Espelho de pacotes da central (`device.package_mirror()`, ADR 015 §10).
    /// `None` quando o equipamento não alcança a central (agente remoto).
    pub package_mirror: Option<crate::package_mirror::MirrorAccess>,
}

pub struct ExecutionContext {
    pub extras: Extras,
    pub device: DeviceInfo,
    pub transports: Vec<TransportKind>,
    pub action_effect: Effect,
    /// Motivo registrado em cada pedido de aprovação.
    pub reason: Option<String>,
    pub credentials: Credentials,
    pub transport: Arc<dyn DeviceTransport>,
    pub gate: Arc<dyn AccessGate>,
    pub cancel: CancellationToken,
    pub observer: Option<Observer>,
    /// Quem recebe as amostras de andamento. Sem ele, elas são descartadas.
    pub progress: Option<ProgressObserver>,
    pub limits: Limits,
}

#[derive(Debug, Clone)]
pub struct ExecutionOutcome {
    pub output: Result<Value, String>,
    pub transcript: Vec<TranscriptEntry>,
}

const AST_CACHE_MAX: usize = 256;
const REGEX_CACHE_MAX: usize = 512;

fn compile_cached(script: &str) -> Result<AST, String> {
    static COMPILER: OnceLock<Engine> = OnceLock::new();
    static CACHE: OnceLock<Mutex<HashMap<[u8; 32], AST>>> = OnceLock::new();

    let key: [u8; 32] = Sha256::digest(script.as_bytes()).into();
    let cache = CACHE.get_or_init(Mutex::default);
    if let Some(ast) = lock(cache).get(&key).cloned() {
        return Ok(ast);
    }
    let engine = COMPILER.get_or_init(|| sandboxed_engine(Limits::default(), None));
    let ast = engine.compile(script).map_err(|error| error.to_string())?;
    let mut guard = lock(cache);
    if guard.len() >= AST_CACHE_MAX {
        guard.clear();
    }
    guard.insert(key, ast.clone());
    Ok(ast)
}

/// Teto do programa compilado de uma regex vinda de plugin (o padrão do
/// `regex` é 10 MiB cada): com até [`REGEX_CACHE_MAX`] delas no cache, um
/// padrão inflado (`\w{1000}`) não pode reter centenas de MiB.
const SCRIPT_REGEX_SIZE_LIMIT: usize = 1 << 20;
const SCRIPT_REGEX_DFA_SIZE_LIMIT: usize = 2 << 20;

/// Compila uma regex vinda de plugin (script, manifesto ou parâmetro) com os
/// limites de memória do sandbox. A validação do pacote usa a mesma função,
/// para o que passou na instalação não falhar na execução.
pub(crate) fn script_regex(pattern: &str) -> Result<Regex, regex::Error> {
    regex::RegexBuilder::new(pattern)
        .size_limit(SCRIPT_REGEX_SIZE_LIMIT)
        .dfa_size_limit(SCRIPT_REGEX_DFA_SIZE_LIMIT)
        .build()
}

/// Compila e mantém em cache limitado as regexes usadas pelos plugins.
pub(crate) fn cached_regex(pattern: &str) -> Result<Regex, regex::Error> {
    static CACHE: OnceLock<Mutex<HashMap<String, Regex>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    if let Some(re) = lock(cache).get(pattern).cloned() {
        return Ok(re);
    }
    let re = script_regex(pattern)?;
    let mut guard = lock(cache);
    if guard.len() >= REGEX_CACHE_MAX {
        guard.clear();
    }
    guard.insert(pattern.to_owned(), re.clone());
    Ok(re)
}

/// As funções do script com a aridade — a validação do pacote confere que
/// cada ação tem a sua `fn <id>(device, params)`.
///
/// # Errors
///
/// Erro de sintaxe, com linha e coluna.
pub fn entry_points(script: &str) -> Result<Vec<(String, usize)>, String> {
    let ast = compile_cached(script)?;
    Ok(ast
        .iter_functions()
        .map(|function| (function.name.to_string(), function.params.len()))
        .collect())
}

/// Executa `action` do `script` com os `params` já validados.
///
/// A senha de acesso nunca chega ao script (AGENTS §7): é mascarada no que
/// ele lê do equipamento. Os segredos da configuração (a chave Wi-Fi que a
/// ação edita) chegam intactos ao script e são mascarados no que sai da
/// execução — saída final, erro e transcrição (que alimenta o SSE e o
/// histórico).
pub async fn execute(
    script: &str,
    action: &str,
    params: Value,
    context: ExecutionContext,
) -> ExecutionOutcome {
    run(script, action, params, context, true).await
}

/// Como [`execute`], mas devolve a saída final sem mascarar: só para
/// [`super::reveal`], cujo propósito é entregar o segredo pedido a quem pediu.
/// O erro e a transcrição continuam mascarados.
pub async fn execute_revealing(
    script: &str,
    action: &str,
    params: Value,
    context: ExecutionContext,
) -> ExecutionOutcome {
    run(script, action, params, context, false).await
}

async fn run(
    script: &str,
    action: &str,
    params: Value,
    context: ExecutionContext,
    mask_output: bool,
) -> ExecutionOutcome {
    let limits = context.limits;
    let inner = Arc::new(Inner::new(context));
    let handle = DeviceHandle(inner.clone());
    let script = script.to_owned();
    let action = action.to_owned();

    let worker = {
        let inner = inner.clone();
        tokio::task::spawn_blocking(move || {
            let ast: AST = compile_cached(&script)?;
            let engine = sandboxed_engine(limits, Some(inner.clone()));
            let params = rhai::serde::to_dynamic(&params).map_err(|error| error.to_string())?;
            let mut scope = Scope::new();
            let result: Dynamic = engine
                .call_fn(&mut scope, &ast, &action, (handle, params))
                .map_err(|error| describe_error(&error))?;
            rhai::serde::from_dynamic::<Value>(&result).map_err(|error| error.to_string())
        })
    };
    let output = match worker.await {
        Ok(result) => result,
        Err(error) => Err(format!("a execução do script falhou: {error}")),
    };
    let output = match output {
        Ok(value) if mask_output => Ok(inner.mask_value(value)),
        Ok(value) => Ok(value),
        Err(message) => Err(inner.mask(&message)),
    };
    let transcript = inner.take_transcript();
    ExecutionOutcome { output, transcript }
}

/// Roda a função `reduce` de uma ação de frota: recebe o resultado de todos
/// os membros e a configuração, devolve o consolidado. Pura — o `device`
/// não existe aqui, e qualquer tentativa de acesso falha.
///
/// # Errors
///
/// Erro de compilação ou de execução do script, já em texto.
pub async fn reduce(
    script: &str,
    function: &str,
    results: Value,
    settings: Value,
    secrets: Vec<String>,
) -> Result<Value, String> {
    let script = script.to_owned();
    let function = function.to_owned();
    let output = tokio::task::spawn_blocking(move || {
        let ast: AST = compile_cached(&script)?;
        let limits = Limits {
            deadline: REDUCE_DEADLINE,
            ..Limits::default()
        };
        let engine = sandboxed_engine(limits, None);
        let results = rhai::serde::to_dynamic(&results).map_err(|error| error.to_string())?;
        let settings = rhai::serde::to_dynamic(&settings).map_err(|error| error.to_string())?;
        let mut scope = Scope::new();
        let value: Dynamic = engine
            .call_fn(&mut scope, &ast, &function, (results, settings))
            .map_err(|error| describe_error(&error))?;
        rhai::serde::from_dynamic::<Value>(&value).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("o cálculo do script falhou: {error}"))??;
    Ok(mask_json(output, &masked_forms(secrets)))
}

/// Cada segredo e as formas em que ele aparece num comando ou numa resposta:
/// entre aspas do shell (`'joao'\''s'`), dentro de um JSON e numa URL. Do mais
/// longo para o mais curto — um segredo que começa como outro não pode deixar
/// o resto à mostra.
fn masked_forms(secrets: Vec<String>) -> Vec<String> {
    let mut forms: Vec<String> = secrets
        .into_iter()
        .filter(|secret| !secret.is_empty())
        .flat_map(|secret| {
            let json = Value::String(secret.clone()).to_string();
            let shell = shell_quote(&secret);
            [
                json[1..json.len() - 1].to_owned(),
                shell[1..shell.len() - 1].to_owned(),
                url_encode(&secret),
                secret,
            ]
        })
        .collect();
    forms.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    forms.dedup();
    forms
}

fn mask_text(text: &str, secrets: &[String]) -> String {
    // Segredo vazio mascararia cada posição do texto.
    secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .fold(text.to_owned(), |text, secret| {
            text.replace(secret.as_str(), "********")
        })
}

fn mask_json(value: Value, secrets: &[String]) -> Value {
    if secrets.is_empty() {
        return value;
    }
    match value {
        Value::String(text) => Value::String(mask_text(&text, secrets)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| mask_json(item, secrets))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, item)| (key, mask_json(item, secrets)))
                .collect(),
        ),
        other => other,
    }
}

fn describe_error(error: &EvalAltResult) -> String {
    match error {
        EvalAltResult::ErrorTerminated(reason, _) => reason
            .clone()
            .try_cast::<String>()
            .unwrap_or_else(|| "execução interrompida".into()),
        EvalAltResult::ErrorTooManyOperations(_) => {
            "o script passou do limite de operações (laço infinito?)".into()
        }
        // `throw` do próprio plugin é mensagem para o operador (muitas vezes a
        // resposta do equipamento): vai como está, sem posição no script.
        EvalAltResult::ErrorRuntime(value, _) => value
            .clone()
            .try_cast::<String>()
            .unwrap_or_else(|| value.to_string()),
        EvalAltResult::ErrorInFunctionCall(_, _, inner, _)
            if matches!(**inner, EvalAltResult::ErrorRuntime(..)) =>
        {
            describe_error(inner)
        }
        EvalAltResult::ErrorInFunctionCall(name, _, inner, position) => {
            format!("em `{name}` ({position}): {}", describe_error(inner))
        }
        other => other.to_string(),
    }
}

fn sandboxed_engine(limits: Limits, inner: Option<Arc<Inner>>) -> Engine {
    let mut engine = Engine::new();
    engine.set_max_operations(limits.max_operations);
    engine.set_max_call_levels(48);
    engine.set_max_expr_depths(64, 32);
    engine.set_max_string_size(4 * 1024 * 1024);
    engine.set_max_array_size(100_000);
    engine.set_max_map_size(20_000);
    engine.disable_symbol("eval");
    register_utils(&mut engine);

    let stop: Arc<dyn Fn() -> Option<String> + Send + Sync> = if let Some(inner) = &inner {
        let inner = inner.clone();
        Arc::new(move || inner.should_stop())
    } else {
        let until = Instant::now() + limits.deadline;
        Arc::new(move || (Instant::now() > until).then(|| OUT_OF_TIME.into()))
    };
    let progress = stop.clone();
    engine.on_progress(move |_| progress().map(Dynamic::from));
    // O `sleep` nativo do Rhai para a thread inteira, surdo ao prazo e ao
    // cancelamento: este dorme aos poucos.
    let seconds_stop = stop.clone();
    engine.register_fn("sleep", move |seconds: i64| {
        sleep_until_stopped(
            Duration::from_secs(u64::try_from(seconds).unwrap_or(0)),
            &*seconds_stop,
        )
    });
    engine.register_fn("sleep", move |seconds: f64| {
        sleep_until_stopped(
            Duration::try_from_secs_f64(seconds).unwrap_or_default(),
            &*stop,
        )
    });

    if let Some(inner) = inner {
        let printer = inner.clone();
        engine.on_print(move |text| printer.log(text));
        let debugger = inner;
        engine.on_debug(move |text, _, _| debugger.log(text));
    } else {
        engine.on_print(|_| {});
        engine.on_debug(|_, _, _| {});
    }

    engine
        .register_type_with_name::<DeviceHandle>("Device")
        .register_get("info", DeviceHandle::info)
        .register_fn("ssh", DeviceHandle::ssh)
        .register_fn("ssh_live", DeviceHandle::ssh_live)
        .register_fn("ssh_live", DeviceHandle::ssh_live_default)
        .register_fn("progress", DeviceHandle::progress)
        .register_fn("run", DeviceHandle::run)
        .register_fn("telnet", DeviceHandle::telnet)
        .register_fn("http", DeviceHandle::http)
        .register_fn("get", DeviceHandle::get)
        .register_fn("post_form", DeviceHandle::post_form)
        .register_fn("post_json", DeviceHandle::post_json)
        .register_get("settings", DeviceHandle::settings)
        .register_fn("use_plugin", DeviceHandle::use_plugin)
        .register_fn("package_mirror", DeviceHandle::package_mirror)
        .register_fn("log", DeviceHandle::log);
    engine
}

type RhaiResult<T> = Result<T, Box<EvalAltResult>>;

/// Dorme `total`, acordando para conferir `stop`. O erro é o mesmo da
/// interrupção do sandbox: o `try` do script não o captura.
fn sleep_until_stopped(total: Duration, stop: &dyn Fn() -> Option<String>) -> RhaiResult<()> {
    let started = Instant::now();
    loop {
        if let Some(reason) = stop() {
            return Err(EvalAltResult::ErrorTerminated(reason.into(), rhai::Position::NONE).into());
        }
        let left = total.saturating_sub(started.elapsed());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(SLEEP_SLICE));
    }
}

fn fail<T>(message: impl Into<String>) -> RhaiResult<T> {
    Err(message.into().into())
}

fn compile_regex(pattern: &str) -> RhaiResult<Regex> {
    if pattern.len() > 2_000 {
        return fail("regex longa demais");
    }
    cached_regex(pattern).or_else(|error| fail(format!("regex inválida: {error}")))
}

fn register_utils(engine: &mut Engine) {
    // Identificador estável derivado de um texto (nome de seção UCI, mobility
    // domain do 802.11r): o mesmo em todo equipamento, sem guardar nada.
    engine.register_fn("hash_hex", |text: &str, length: i64| -> String {
        let digest = netmonitor_core::shared::crypto::sha256_hex(text);
        let length = usize::try_from(length.clamp(1, 64)).unwrap_or(8);
        digest[..length].to_owned()
    });
    engine.register_fn(
        "regex_match",
        |text: &str, pattern: &str| -> RhaiResult<bool> {
            Ok(compile_regex(pattern)?.is_match(text))
        },
    );
    engine.register_fn(
        "regex_capture",
        |text: &str, pattern: &str| -> RhaiResult<Dynamic> {
            let re = compile_regex(pattern)?;
            Ok(re
                .captures(text)
                .and_then(|captures| captures.get(1).or_else(|| captures.get(0)))
                .map_or(Dynamic::UNIT, |m| Dynamic::from(m.as_str().to_owned())))
        },
    );
    engine.register_fn(
        "regex_captures",
        |text: &str, pattern: &str| -> RhaiResult<rhai::Array> {
            let re = compile_regex(pattern)?;
            Ok(re
                .captures_iter(text)
                .filter_map(|captures| captures.get(1).or_else(|| captures.get(0)))
                .map(|m| Dynamic::from(m.as_str().to_owned()))
                .collect())
        },
    );
    // O `trim()` nativo do Rhai altera a string no lugar e devolve `()` —
    // `x.trim() == ""` compara `()` com texto. `trimmed` devolve o valor.
    engine.register_fn("trimmed", |text: &str| text.trim().to_owned());
    engine.register_fn("words", |text: &str| -> rhai::Array {
        text.split_whitespace()
            .map(|word| Dynamic::from(word.to_owned()))
            .collect()
    });
    // Todos os grupos de captura (sem o 0), ou `()` quando não casa.
    engine.register_fn(
        "regex_groups",
        |text: &str, pattern: &str| -> RhaiResult<Dynamic> {
            let re = compile_regex(pattern)?;
            Ok(re.captures(text).map_or(Dynamic::UNIT, |captures| {
                let groups: rhai::Array = captures
                    .iter()
                    .skip(1)
                    .map(|group| {
                        group.map_or(Dynamic::UNIT, |m| Dynamic::from(m.as_str().to_owned()))
                    })
                    .collect();
                Dynamic::from_array(groups)
            }))
        },
    );
    engine.register_fn(
        "join_with",
        |items: rhai::Array, separator: &str| -> String {
            items
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(separator)
        },
    );
    engine.register_fn("lines", |text: &str| -> rhai::Array {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| Dynamic::from(line.to_owned()))
            .collect()
    });
    engine.register_fn("parse_kv", |text: &str, separator: &str| -> Map {
        parse_kv(text, separator)
            .into_iter()
            .map(|(key, value)| (key.into(), Dynamic::from(value)))
            .collect()
    });
    engine.register_fn("json_parse", |text: &str| -> RhaiResult<Dynamic> {
        let value: Value =
            serde_json::from_str(text).or_else(|error| fail(format!("JSON inválido: {error}")))?;
        rhai::serde::to_dynamic(&value)
    });
    engine.register_fn("json_encode", |value: Dynamic| -> RhaiResult<String> {
        let value: Value = rhai::serde::from_dynamic(&value)?;
        Ok(value.to_string())
    });
    engine.register_fn("shell_quote", |text: &str| shell_quote(text));
    engine.register_fn("url_encode", |text: &str| url_encode(text));
}

/// `CHAVE='valor'`/`chave: valor` por linha → mapa. Aspas simples e duplas
/// em volta do valor saem.
#[must_use]
pub fn parse_kv(text: &str, separator: &str) -> BTreeMap<String, String> {
    let separator = if separator.is_empty() { "=" } else { separator };
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(separator)?;
            let key = key.trim();
            if key.is_empty() {
                return None;
            }
            let value = value.trim();
            let value = value
                .strip_prefix('\'')
                .and_then(|v| v.strip_suffix('\''))
                .or_else(|| value.strip_prefix('"').and_then(|v| v.strip_suffix('"')))
                .unwrap_or(value);
            Some((key.to_owned(), value.to_owned()))
        })
        .collect()
}

/// Aspas simples de shell POSIX: o valor vira um único argumento literal.
#[must_use]
pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[must_use]
pub fn url_encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Inner {
    context: ExecutionContext,
    runtime: tokio::runtime::Handle,
    credential_secrets: Vec<String>,
    secrets: Vec<String>,
    transcript: Mutex<Vec<TranscriptEntry>>,
    cookies: Mutex<BTreeMap<String, String>>,
    started: Instant,
    deadline: Mutex<Instant>,
    /// Até onde uma chamada longa pode esticar o prazo.
    ceiling: Mutex<Instant>,
    /// Segundo da execução e amostras já publicadas nele.
    sample_window: Mutex<(u64, u32)>,
    /// Dentro de um `use_plugin`: o plugin usado não usa outro.
    nested: std::sync::atomic::AtomicBool,
    /// Transportes permitidos ao plugin aninhado (`use_plugin`), se houver.
    nested_transports: Mutex<Option<Vec<TransportKind>>>,
}

impl Inner {
    fn new(context: ExecutionContext) -> Self {
        let credential_secrets = context.credentials.secrets();
        let mut secrets = credential_secrets.clone();
        secrets.extend(context.extras.secrets.iter().cloned());
        let started = Instant::now();
        let deadline = started + context.limits.deadline;
        let ceiling = started + context.limits.deadline * 2;
        Self {
            context,
            runtime: tokio::runtime::Handle::current(),
            credential_secrets: masked_forms(credential_secrets),
            secrets: masked_forms(secrets),
            transcript: Mutex::default(),
            cookies: Mutex::default(),
            started,
            deadline: Mutex::new(deadline),
            ceiling: Mutex::new(ceiling),
            sample_window: Mutex::new((u64::MAX, 0)),
            nested: std::sync::atomic::AtomicBool::new(false),
            nested_transports: Mutex::new(None),
        }
    }

    /// Estica o prazo para caber uma chamada de `wanted` mais a folga, sem
    /// passar do teto. Devolve quanto a chamada pode durar de fato.
    fn reserve(&self, wanted: Duration) -> Duration {
        let now = Instant::now();
        let ceiling = *lock(&self.ceiling);
        let mut deadline = lock(&self.deadline);
        let end = (now + wanted + LIVE_GRACE).min(ceiling);
        if end > *deadline {
            *deadline = end;
        }
        ceiling
            .saturating_duration_since(now)
            .saturating_sub(LIVE_GRACE)
            .min(wanted)
    }

    /// Publica uma amostra, respeitando o teto por segundo. `false` quando
    /// ela foi descartada.
    fn emit_progress(&self, flow: ProgressFlow, bps: f64) -> bool {
        let Some(observer) = &self.context.progress else {
            return false;
        };
        if !bps.is_finite() || !(0.0..=MAX_BPS).contains(&bps) {
            return false;
        }
        let t_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        {
            let mut window = lock(&self.sample_window);
            let second = t_ms / 1_000;
            if window.0 != second {
                *window = (second, 0);
            }
            if window.1 >= MAX_SAMPLES_PER_SECOND {
                return false;
            }
            window.1 += 1;
        }
        observer(&ProgressSample { t_ms, flow, bps });
        true
    }

    fn mask_value(&self, value: Value) -> Value {
        mask_json(value, &self.secrets)
    }

    fn mask(&self, text: &str) -> String {
        mask_text(text, &self.secrets)
    }

    /// O que o script lê do equipamento: sem a senha de acesso.
    fn mask_credentials(&self, text: &str) -> String {
        mask_text(text, &self.credential_secrets)
    }

    fn should_stop(&self) -> Option<String> {
        if self.context.cancel.is_cancelled() {
            return Some(CANCELLED.into());
        }
        let deadline = *self
            .deadline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (Instant::now() > deadline).then(|| OUT_OF_TIME.into())
    }

    fn extend_deadline(&self, by: Duration) {
        let mut deadline = self
            .deadline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *deadline += by;
        *lock(&self.ceiling) += by;
    }

    fn record(&self, mut entry: TranscriptEntry) {
        entry.request = self.mask(&entry.request);
        entry.output = truncate_chars(&self.mask(&entry.output), TRANSCRIPT_OUTPUT_CHARS);
        let mut transcript = self
            .transcript
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entry.seq = u32::try_from(transcript.len() + 1).unwrap_or(u32::MAX);
        if let Some(observer) = &self.context.observer {
            observer(&entry);
        }
        transcript.push(entry);
    }

    fn log(&self, text: &str) {
        self.record(TranscriptEntry {
            seq: 0,
            kind: "log".into(),
            request: String::new(),
            effect: None,
            status: None,
            output: text.to_owned(),
            duration_ms: 0,
            origin: "script".into(),
            at: chrono::Utc::now().to_rfc3339(),
        });
    }

    fn take_transcript(&self) -> Vec<TranscriptEntry> {
        std::mem::take(
            &mut self
                .transcript
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    fn denied(&self, transport: TransportKind, summary: &str, effect: Effect, why: &str) {
        self.record(TranscriptEntry {
            seq: 0,
            kind: "denied".into(),
            request: format!("{}: {summary}", transport.as_str()),
            effect: Some(effect),
            status: None,
            output: why.to_owned(),
            duration_ms: 0,
            origin: self.context.transport.origin(),
            at: chrono::Utc::now().to_rfc3339(),
        });
    }

    fn substitute(&self, text: &str, login: &Login) -> String {
        text.replace(USERNAME_PLACEHOLDER, &login.username).replace(
            PASSWORD_PLACEHOLDER,
            login.password.as_deref().unwrap_or_default(),
        )
    }

    /// As três portas da nota do módulo, e depois o transporte. Com
    /// `on_line`, a saída chega linha a linha enquanto o comando roda.
    /// Cancelar a execução interrompe a chamada em andamento.
    fn call(
        &self,
        transport: TransportKind,
        summary: &str,
        effect: Effect,
        on_line: Option<LineSink<'_>>,
        build: impl FnOnce(&AccessProfile) -> DeviceIoCall,
    ) -> RhaiResult<DeviceIoReply> {
        if let Some(reason) = self.should_stop() {
            return fail(reason);
        }
        let allowed_by_nested = lock(&self.nested_transports)
            .as_ref()
            .is_none_or(|transports| transports.contains(&transport));
        if !self.context.transports.contains(&transport) || !allowed_by_nested {
            let why = format!(
                "o plugin não declara o transporte `{}` no manifesto",
                transport.as_str()
            );
            self.denied(transport, summary, effect, &why);
            return fail(why);
        }
        if effect > self.context.action_effect {
            let why = "a ação é de leitura e esta chamada altera o equipamento; declare a ação \
                       como `write` se a alteração é intencional"
                .to_string();
            self.denied(transport, summary, effect, &why);
            return fail(why);
        }
        let Some(profile) = self.context.credentials.profile(transport) else {
            let why = format!(
                "não há credencial {} cadastrada para este equipamento",
                transport.as_str()
            );
            self.denied(transport, summary, effect, &why);
            return fail(why);
        };

        let request = AccessRequest {
            transport,
            summary: self.mask(summary),
            effect,
            reason: self.context.reason.clone(),
        };
        let waiting = Instant::now();
        let approval = self.runtime.block_on(self.context.gate.authorize(&request));
        self.extend_deadline(waiting.elapsed());
        if let Err(error) = approval {
            self.denied(transport, summary, effect, &error.to_string());
            return fail(error.to_string());
        }

        let call = build(profile);
        if let Some(observer) = &self.context.observer {
            observer(&TranscriptEntry {
                seq: 0,
                kind: format!("{STEP_PREFIX}{}", transport.as_str()),
                request: self.mask(summary),
                effect: Some(effect),
                status: None,
                output: String::new(),
                duration_ms: 0,
                origin: self.context.transport.origin(),
                at: chrono::Utc::now().to_rfc3339(),
            });
        }
        let started = Instant::now();
        let reply = self.runtime.block_on(async {
            let work = async {
                match on_line {
                    Some(on_line) => {
                        self.context
                            .transport
                            .execute_streaming_with_cancel(&call, on_line, &self.context.cancel)
                            .await
                    }
                    None => {
                        self.context
                            .transport
                            .execute_with_cancel(&call, &self.context.cancel)
                            .await
                    }
                }
            };
            tokio::select! {
                reply = work => reply,
                () = self.context.cancel.cancelled() => Err(AppError::business_rule(CANCELLED)),
            }
        });
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let at = chrono::Utc::now().to_rfc3339();
        let origin = self.context.transport.origin();
        match reply {
            Ok(reply) => {
                let (status, output) = match &reply {
                    DeviceIoReply::Exec {
                        stdout,
                        stderr,
                        exit_code,
                        ..
                    } => (
                        exit_code.map(i64::from),
                        if stderr.is_empty() {
                            stdout.clone()
                        } else {
                            format!("{stdout}\n[stderr]\n{stderr}")
                        },
                    ),
                    DeviceIoReply::Http { status, body, .. } => {
                        (Some(i64::from(*status)), body.clone())
                    }
                };
                self.record(TranscriptEntry {
                    seq: 0,
                    kind: transport.as_str().into(),
                    request: summary.to_owned(),
                    effect: Some(effect),
                    status,
                    output,
                    duration_ms,
                    origin,
                    at,
                });
                Ok(reply)
            }
            Err(error) => {
                self.record(TranscriptEntry {
                    seq: 0,
                    kind: "error".into(),
                    request: format!("{}: {summary}", transport.as_str()),
                    effect: Some(effect),
                    status: None,
                    output: error.to_string(),
                    duration_ms,
                    origin,
                    at,
                });
                fail(self.mask(&error.to_string()))
            }
        }
    }

    fn endpoint(&self, profile: &AccessProfile) -> Endpoint {
        Endpoint {
            host: self.context.device.ip.clone(),
            port: profile.port,
        }
    }

    fn exec(
        &self,
        transport: TransportKind,
        command: &str,
    ) -> RhaiResult<(String, String, Option<i32>)> {
        self.exec_with(transport, command, DEFAULT_CALL_TIMEOUT_MS, None)
    }

    /// `device.ssh_live`: o mesmo `exec`, com prazo próprio e cada linha da
    /// saída virando amostra quando casa com o padrão de `progress`.
    fn exec_live(
        &self,
        command: &str,
        options: &LiveOptions,
    ) -> RhaiResult<(String, String, Option<i32>)> {
        let allowed = self.reserve(Duration::from_millis(options.timeout_ms));
        let timeout_ms = u64::try_from(allowed.as_millis())
            .unwrap_or(options.timeout_ms)
            .max(1_000);
        let on_line = |line: &str| {
            if let Some((flow, bps)) = options
                .progress
                .as_ref()
                .and_then(|pattern| pattern.sample(line))
            {
                self.emit_progress(flow, bps);
            }
        };
        self.exec_with(TransportKind::Ssh, command, timeout_ms, Some(&on_line))
    }

    fn exec_with(
        &self,
        transport: TransportKind,
        command: &str,
        timeout_ms: u64,
        on_line: Option<LineSink<'_>>,
    ) -> RhaiResult<(String, String, Option<i32>)> {
        let effect = effect::classify_command(command);
        let reply = self.call(transport, command, effect, on_line, |profile| {
            let endpoint = self.endpoint(profile);
            let command = self.substitute(command, &profile.login);
            let login = profile.login.clone();
            if transport == TransportKind::Telnet {
                DeviceIoCall::TelnetExec {
                    endpoint,
                    login,
                    command,
                    timeout_ms,
                }
            } else {
                DeviceIoCall::SshExec {
                    endpoint,
                    login,
                    command,
                    timeout_ms,
                }
            }
        })?;
        match reply {
            DeviceIoReply::Exec {
                stdout,
                stderr,
                exit_code,
                ..
            } => Ok((
                self.mask_credentials(&stdout),
                self.mask_credentials(&stderr),
                exit_code,
            )),
            DeviceIoReply::Http { .. } => fail("resposta inesperada do transporte"),
        }
    }

    fn http(&self, spec: &HttpSpec) -> RhaiResult<Map> {
        if !spec.path.starts_with('/') || spec.path.starts_with("//") || spec.path.contains("://") {
            return fail("`path` precisa ser um caminho relativo (\"/cgi-bin/luci\"): o plugin só alcança o próprio equipamento");
        }
        let effect = if spec.login && spec.method.eq_ignore_ascii_case("POST") {
            Effect::Read
        } else {
            effect::classify_http(&spec.method)
        };
        let summary = format!(
            "{} {}{}",
            spec.method.to_ascii_uppercase(),
            spec.path,
            if spec.login { " (login)" } else { "" }
        );
        let cookie_header = {
            let cookies = self
                .cookies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (!cookies.is_empty()).then(|| {
                cookies
                    .iter()
                    .map(|(name, value)| format!("{name}={value}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            })
        };
        let reply = self.call(TransportKind::Http, &summary, effect, None, |profile| {
            let mut headers: Vec<(String, String)> = spec
                .headers
                .iter()
                .map(|(name, value)| (name.clone(), self.substitute(value, &profile.login)))
                .collect();
            if let Some(cookie) = &cookie_header {
                if !headers
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case("cookie"))
                {
                    headers.push(("Cookie".into(), cookie.clone()));
                }
            }
            DeviceIoCall::HttpRequest {
                endpoint: self.endpoint(profile),
                https: spec.https.unwrap_or(profile.https),
                request: HttpRequest {
                    method: spec.method.to_ascii_uppercase(),
                    path: spec.path.clone(),
                    headers,
                    body: spec
                        .body
                        .as_ref()
                        .map(|body| self.substitute(body, &profile.login)),
                    basic_auth: spec.basic_auth.then(|| profile.login.clone()),
                },
                timeout_ms: spec.timeout_ms.unwrap_or(DEFAULT_CALL_TIMEOUT_MS),
            }
        })?;
        let DeviceIoReply::Http {
            status,
            headers,
            body,
        } = reply
        else {
            return fail("resposta inesperada do transporte");
        };
        self.remember_cookies(&headers);
        let mut header_map = Map::new();
        for (name, value) in &headers {
            header_map.insert(
                name.as_str().into(),
                Dynamic::from(self.mask_credentials(value)),
            );
        }
        let mut result = Map::new();
        result.insert("status".into(), Dynamic::from(i64::from(status)));
        result.insert("headers".into(), Dynamic::from_map(header_map));
        result.insert("body".into(), Dynamic::from(self.mask_credentials(&body)));
        Ok(result)
    }

    fn remember_cookies(&self, headers: &[(String, String)]) {
        let mut cookies = self
            .cookies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (name, value) in headers {
            if !name.eq_ignore_ascii_case("set-cookie") {
                continue;
            }
            let pair = value.split(';').next().unwrap_or_default();
            if let Some((key, value)) = pair.split_once('=') {
                cookies.insert(key.trim().to_owned(), value.trim().to_owned());
            }
        }
    }
}

/// Um pedido HTTP vindo do script (`device.http(#{...})`).
#[derive(Debug, Clone, Default)]
struct HttpSpec {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
    https: Option<bool>,
    basic_auth: bool,
    login: bool,
    timeout_ms: Option<u64>,
}

impl HttpSpec {
    fn from_map(map: &Map) -> RhaiResult<Self> {
        let text = |key: &str| {
            map.get(key)
                .filter(|value| !value.is_unit())
                .map(|value| {
                    value
                        .clone()
                        .into_string()
                        .or_else(|_| fail(format!("`{key}` precisa ser texto")))
                })
                .transpose()
        };
        let flag = |key: &str| map.get(key).and_then(|value| value.as_bool().ok());
        let mut headers = Vec::new();
        if let Some(value) = map.get("headers") {
            let Some(values) = value.read_lock::<Map>() else {
                return fail("`headers` precisa ser um mapa");
            };
            for (name, value) in values.iter() {
                headers.push((name.to_string(), value.to_string()));
            }
        }
        let mut body = text("body")?;
        if let Some(form) = map.get("form") {
            let Some(form) = form.read_lock::<Map>() else {
                return fail("`form` precisa ser um mapa");
            };
            body = Some(form_encode(&form));
            headers.push((
                "Content-Type".into(),
                "application/x-www-form-urlencoded".into(),
            ));
        } else if let Some(json) = map.get("json") {
            let value: Value = rhai::serde::from_dynamic(json)?;
            body = Some(value.to_string());
            headers.push(("Content-Type".into(), "application/json".into()));
        }
        Ok(Self {
            method: text("method")?.unwrap_or_else(|| "GET".into()),
            path: text("path")?
                .ok_or_else(|| Box::<EvalAltResult>::from("`path` é obrigatório"))?,
            headers,
            body,
            https: flag("https"),
            basic_auth: flag("basic_auth").unwrap_or(false),
            login: flag("login").unwrap_or(false),
            timeout_ms: map
                .get("timeout_ms")
                .and_then(|value| value.as_int().ok())
                .and_then(|value| u64::try_from(value).ok()),
        })
    }
}

fn text_of(map: &Map, key: &str) -> Option<String> {
    map.get(key)
        .filter(|value| !value.is_unit())
        .and_then(|value| value.clone().into_string().ok())
}

/// Como uma linha da saída vira amostra (`progress` do `ssh_live`).
#[derive(Debug)]
struct ProgressPattern {
    regex: Regex,
    /// Sentido fixo; o grupo `flow` da regex, quando casa, vale mais.
    flow: Option<ProgressFlow>,
}

impl ProgressPattern {
    fn from_map(map: &Map) -> RhaiResult<Self> {
        let Some(pattern) = text_of(map, "pattern") else {
            return fail("`progress.pattern` é obrigatório (uma regex)");
        };
        let regex = compile_regex(&pattern)?;
        let has_group = |name: &str| regex.capture_names().flatten().any(|group| group == name);
        if !has_group("value") {
            return fail(
                "`progress.pattern` precisa do grupo nomeado `value` (e, se houver, `unit`): \
                 \"tx-current: (?<value>[0-9.]+)\\\\s*(?<unit>\\\\w+)\"",
            );
        }
        let flow = match map.get("flow").filter(|value| !value.is_unit()) {
            None => None,
            Some(value) => Some(
                value
                    .clone()
                    .into_string()
                    .ok()
                    .and_then(|text| ProgressFlow::parse(&text))
                    .ok_or_else(|| Box::<EvalAltResult>::from("`progress.flow` é `tx` ou `rx`"))?,
            ),
        };
        if flow.is_none() && !has_group("flow") {
            return fail(
                "diga o sentido das amostras: `progress.flow` (`tx`/`rx`) ou um grupo `flow` na regex",
            );
        }
        Ok(Self { regex, flow })
    }

    fn sample(&self, line: &str) -> Option<(ProgressFlow, f64)> {
        let captures = self.regex.captures(line)?;
        let flow = captures
            .name("flow")
            .and_then(|group| ProgressFlow::parse(group.as_str()))
            .or(self.flow)?;
        let bps = parse_rate(
            captures.name("value")?.as_str(),
            captures.name("unit").map(|group| group.as_str()),
        )?;
        Some((flow, bps))
    }
}

/// As opções de `device.ssh_live(cmd, #{ timeout_ms, progress })`.
#[derive(Debug)]
struct LiveOptions {
    timeout_ms: u64,
    progress: Option<ProgressPattern>,
}

impl LiveOptions {
    fn from_map(map: &Map) -> RhaiResult<Self> {
        let timeout_ms = match map.get("timeout_ms").filter(|value| !value.is_unit()) {
            None => DEFAULT_CALL_TIMEOUT_MS,
            Some(value) => value
                .as_int()
                .ok()
                .and_then(|ms| u64::try_from(ms).ok())
                .filter(|ms| (1_000..=MAX_LIVE_TIMEOUT_MS).contains(ms))
                .ok_or_else(|| {
                    Box::<EvalAltResult>::from(format!(
                        "`timeout_ms` vai de 1000 a {MAX_LIVE_TIMEOUT_MS}"
                    ))
                })?,
        };
        let progress = match map.get("progress").filter(|value| !value.is_unit()) {
            None => None,
            Some(value) => {
                let Some(progress) = value.read_lock::<Map>() else {
                    return fail("`progress` precisa ser um mapa: #{ pattern, flow }");
                };
                Some(ProgressPattern::from_map(&progress)?)
            }
        };
        Ok(Self {
            timeout_ms,
            progress,
        })
    }
}

fn exec_map(stdout: String, stderr: String, exit_code: Option<i32>) -> Map {
    let mut map = Map::new();
    map.insert("stdout".into(), Dynamic::from(stdout));
    map.insert("stderr".into(), Dynamic::from(stderr));
    map.insert(
        "exit".into(),
        exit_code.map_or(Dynamic::UNIT, |code| Dynamic::from(i64::from(code))),
    );
    map
}

fn form_encode(form: &Map) -> String {
    form.iter()
        .map(|(key, value)| format!("{}={}", url_encode(key), url_encode(&value.to_string())))
        .collect::<Vec<_>>()
        .join("&")
}

/// O `device` que o script recebe.
#[derive(Clone)]
pub struct DeviceHandle(Arc<Inner>);

impl DeviceHandle {
    fn info(&mut self) -> Map {
        let device = &self.0.context.device;
        let mut map = Map::new();
        map.insert("id".into(), Dynamic::from(device.id));
        map.insert("name".into(), Dynamic::from(device.name.clone()));
        map.insert("ip".into(), Dynamic::from(device.ip.clone()));
        map.insert("platform".into(), Dynamic::from(device.platform.clone()));
        for (key, value) in [
            ("vendor", &device.vendor),
            ("model", &device.model),
            ("firmware", &device.firmware),
        ] {
            map.insert(
                key.into(),
                value.clone().map_or(Dynamic::UNIT, Dynamic::from),
            );
        }
        map
    }

    fn ssh(&mut self, command: &str) -> RhaiResult<Map> {
        let (stdout, stderr, exit_code) = self.0.exec(TransportKind::Ssh, command)?;
        Ok(exec_map(stdout, stderr, exit_code))
    }

    /// `device.ssh_live(cmd, #{ timeout_ms, progress: #{ pattern, flow } })`:
    /// o mesmo `ssh` (portas, transcript, máscara), com prazo próprio e
    /// amostras de andamento a partir das linhas da saída.
    fn ssh_live(&mut self, command: &str, options: Map) -> RhaiResult<Map> {
        let options = LiveOptions::from_map(&options)?;
        let (stdout, stderr, exit_code) = self.0.exec_live(command, &options)?;
        Ok(exec_map(stdout, stderr, exit_code))
    }

    fn ssh_live_default(&mut self, command: &str) -> RhaiResult<Map> {
        self.ssh_live(command, Map::new())
    }

    /// `device.package_mirror()`: `#{ port, path }` do espelho de pacotes da
    /// central para este pedido (o roteador monta `http://<IP da central>:port`
    /// com o `$SSH_CLIENT` dele), ou `()` quando o equipamento não alcança a
    /// central. Cada chamada emite um token novo, de vida curta.
    fn package_mirror(&mut self) -> Dynamic {
        let Some(access) = self.0.context.extras.package_mirror.as_ref() else {
            return Dynamic::UNIT;
        };
        let mut map = Map::new();
        map.insert("port".into(), Dynamic::from(i64::from(access.port)));
        map.insert(
            "path".into(),
            Dynamic::from(format!("/api/package-mirror/openwrt/{}", access.token())),
        );
        Dynamic::from_map(map)
    }

    /// `device.progress(#{ flow, bps })`: uma amostra à mão.
    #[allow(clippy::cast_precision_loss)]
    fn progress(&mut self, sample: Map) -> RhaiResult<()> {
        let flow = text_of(&sample, "flow")
            .and_then(|text| ProgressFlow::parse(&text))
            .ok_or_else(|| Box::<EvalAltResult>::from("`flow` é `tx` ou `rx`"))?;
        let bps = sample
            .get("bps")
            .and_then(|value| {
                value
                    .as_float()
                    .ok()
                    .or_else(|| value.as_int().ok().map(|bps| bps as f64))
            })
            .filter(|bps| bps.is_finite() && (0.0..=MAX_BPS).contains(bps))
            .ok_or_else(|| {
                Box::<EvalAltResult>::from("`bps` é um número de 0 a 10 Tbit/s (bits por segundo)")
            })?;
        self.0.emit_progress(flow, bps);
        Ok(())
    }

    fn run(&mut self, command: &str) -> RhaiResult<String> {
        let (stdout, stderr, exit_code) = self.0.exec(TransportKind::Ssh, command)?;
        match exit_code {
            Some(0) | None => Ok(stdout),
            Some(code) => fail(format!(
                "`{}` saiu com código {code}: {}",
                self.0.mask(command),
                self.0.mask(stderr.trim())
            )),
        }
    }

    fn telnet(&mut self, command: &str) -> RhaiResult<String> {
        Ok(self.0.exec(TransportKind::Telnet, command)?.0)
    }

    fn http(&mut self, request: Map) -> RhaiResult<Map> {
        self.0.http(&HttpSpec::from_map(&request)?)
    }

    fn get(&mut self, path: &str) -> RhaiResult<Map> {
        self.0.http(&HttpSpec {
            method: "GET".into(),
            path: path.into(),
            ..HttpSpec::default()
        })
    }

    fn post_form(&mut self, path: &str, form: Map) -> RhaiResult<Map> {
        self.0.http(&HttpSpec {
            method: "POST".into(),
            path: path.into(),
            body: Some(form_encode(&form)),
            headers: vec![(
                "Content-Type".into(),
                "application/x-www-form-urlencoded".into(),
            )],
            ..HttpSpec::default()
        })
    }

    fn post_json(&mut self, path: &str, value: Dynamic) -> RhaiResult<Map> {
        let value: Value = rhai::serde::from_dynamic(&value)?;
        self.0.http(&HttpSpec {
            method: "POST".into(),
            path: path.into(),
            body: Some(value.to_string()),
            headers: vec![("Content-Type".into(), "application/json".into())],
            ..HttpSpec::default()
        })
    }

    fn log(&mut self, text: &str) {
        self.0.log(text);
    }

    fn settings(&mut self) -> RhaiResult<Dynamic> {
        rhai::serde::to_dynamic(&self.0.context.extras.settings)
    }

    /// Chama a ação de outro plugin (declarado em `uses`) no mesmo
    /// equipamento, pelas mesmas portas: o efeito não pode passar o da ação
    /// atual, e os acessos entram no mesmo transcript.
    fn use_plugin(&mut self, slug: &str, action: &str, params: Map) -> RhaiResult<Dynamic> {
        use std::sync::atomic::Ordering;

        struct NestedGuard<'a>(&'a Inner);
        impl Drop for NestedGuard<'_> {
            fn drop(&mut self) {
                *lock(&self.0.nested_transports) = None;
                self.0.nested.store(false, Ordering::SeqCst);
            }
        }

        let inner = self.0.clone();
        let Some(library) = inner
            .context
            .extras
            .library
            .iter()
            .find(|plugin| plugin.slug == slug)
            .cloned()
        else {
            return fail(format!(
                "o plugin `{slug}` não está disponível: declare-o em `uses` e mantenha-o ativo"
            ));
        };
        let Some(declared) = library.manifest.action(action).cloned() else {
            return fail(format!("o plugin `{slug}` não tem a ação `{action}`"));
        };
        if declared.reveals {
            return fail(super::reveal::ONLY_HERE);
        }
        if declared.effect > inner.context.action_effect {
            return fail(format!(
                "`{slug}.{action}` altera o equipamento; a ação atual é de leitura"
            ));
        }
        let params: Value = rhai::serde::from_dynamic(&Dynamic::from_map(params))?;
        let params = super::params::validate(declared.params.as_ref(), &params)
            .or_else(|errors| fail(format!("`{slug}.{action}`: {}", errors.join("; "))))?;
        if inner.nested.swap(true, Ordering::SeqCst) {
            return fail("um plugin usado por outro não pode usar um terceiro");
        }
        *lock(&inner.nested_transports) = Some(library.manifest.transports.clone());
        let _guard = NestedGuard(&inner);
        let ast = compile_cached(&library.script).map_err(Box::<EvalAltResult>::from)?;
        let engine = sandboxed_engine(inner.context.limits, Some(inner.clone()));
        let params = rhai::serde::to_dynamic(&params)?;
        let mut scope = Scope::new();
        let result =
            engine.call_fn::<Dynamic>(&mut scope, &ast, &declared.id, (self.clone(), params));
        result.or_else(|error| fail(format!("`{slug}.{action}`: {}", describe_error(&error))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{gate::AllowAll, package::Fixture, transport::fake::FakeTransport};
    use serde_json::json;

    fn context(fixtures: Vec<Fixture>, effect: Effect) -> ExecutionContext {
        ExecutionContext {
            extras: Extras::default(),
            device: DeviceInfo {
                id: 1,
                name: "Roteador".into(),
                ip: "192.0.2.1".into(),
                platform: "openwrt".into(),
                ..DeviceInfo::default()
            },
            transports: vec![TransportKind::Ssh, TransportKind::Http],
            action_effect: effect,
            reason: None,
            credentials: Credentials {
                ssh: Some(AccessProfile {
                    login: Login::with_password("root", Some("s3nh4".into())),
                    port: 22,
                    https: false,
                }),
                http: Some(AccessProfile {
                    login: Login::with_password("admin", Some("s3nh4".into())),
                    port: 80,
                    https: false,
                }),
                telnet: None,
            },
            transport: Arc::new(FakeTransport::new(fixtures)),
            gate: Arc::new(AllowAll),
            cancel: CancellationToken::new(),
            observer: None,
            progress: None,
            limits: Limits::default(),
        }
    }

    /// Contexto que guarda as amostras de andamento.
    fn with_samples(
        mut ctx: ExecutionContext,
    ) -> (ExecutionContext, Arc<Mutex<Vec<ProgressSample>>>) {
        let samples = Arc::new(Mutex::new(Vec::new()));
        let sink = samples.clone();
        ctx.progress = Some(Arc::new(move |sample: &ProgressSample| {
            sink.lock().unwrap().push(*sample);
        }));
        (ctx, samples)
    }

    #[test]
    fn taxa_normalizada_em_bps() {
        for (value, unit, bps) in [
            ("94.5", Some("Mbps"), 94.5e6),
            ("94.0", Some("Mbits/sec"), 94.0e6),
            ("1.2", Some("Gbits/sec"), 1.2e9),
            ("512", Some("Kbps"), 512e3),
            ("800", Some("kbits / sec"), 800e3),
            ("10", Some("bits/sec"), 10.0),
            ("10", Some("bps"), 10.0),
            ("10", None, 10.0),
            ("2,5", Some("Gbps"), 2.5e9),
        ] {
            let parsed = parse_rate(value, unit).unwrap();
            assert!((parsed - bps).abs() < 1e-3, "{value} {unit:?} → {parsed}");
        }
        for (value, unit) in [
            ("11.2", Some("MBytes")),
            ("5", Some("MB/s")),
            ("5", Some("furlongs")),
            ("x", Some("Mbps")),
            ("-1", Some("Mbps")),
        ] {
            assert_eq!(parse_rate(value, unit), None, "{value} {unit:?}");
        }
    }

    #[tokio::test]
    async fn ssh_live_transforma_linhas_em_amostras() {
        let script = r#"
            fn tp_run(device, params) {
                let r = device.ssh_live("iperf3 -c 10.0.0.2 -t 2", #{
                    timeout_ms: 60000,
                    progress: #{ pattern: "\\]\\s+[0-9.]+-[0-9.]+\\s+sec\\s+[0-9.]+\\s+\\w+\\s+(?<value>[0-9.]+)\\s*(?<unit>\\S+)", flow: "tx" }
                });
                r.exit
            }
        "#;
        let stdout = "Connecting to host 10.0.0.2, port 5201\n\
                      [  5]   0.00-1.00   sec  11.2 MBytes  94.0 Mbits/sec\n\
                      [  5]   1.00-2.00   sec  11.4 MBytes  95.5 Mbits/sec\n\
                      iperf Done.\n";
        let (ctx, samples) = with_samples(context(
            vec![ssh("iperf3 -c 10.0.0.2 -t 2", stdout)],
            Effect::Read,
        ));
        let outcome = execute(script, "tp_run", json!({}), ctx).await;
        assert_eq!(outcome.output.unwrap(), json!(0));
        let samples = samples.lock().unwrap().clone();
        let rates: Vec<f64> = samples.iter().map(|sample| sample.bps).collect();
        assert_eq!(rates, [94.0e6, 95.5e6]);
        assert!(samples.iter().all(|sample| sample.flow == ProgressFlow::Tx));
        assert_eq!(outcome.transcript.len(), 1);
        assert_eq!(outcome.transcript[0].kind, "ssh");
    }

    #[tokio::test]
    async fn sentido_pode_vir_da_propria_linha() {
        let script = r#"
            fn tp_run(device, params) {
                device.ssh_live("/tool bandwidth-test address=10.0.0.2 duration=2s direction=both", #{
                    progress: #{ pattern: "(?<flow>tx|rx)-current:\\s*(?<value>[0-9.]+)\\s*(?<unit>\\w+)" }
                });
                ()
            }
        "#;
        let stdout = "status: running\ntx-current: 94.5Mbps\nrx-current: 12Mbps\n";
        let (ctx, samples) = with_samples(context(
            vec![ssh(
                "/tool bandwidth-test address=10.0.0.2 duration=2s direction=both",
                stdout,
            )],
            Effect::Read,
        ));
        execute(script, "tp_run", json!({}), ctx)
            .await
            .output
            .unwrap();
        let samples: Vec<(ProgressFlow, f64)> = samples
            .lock()
            .unwrap()
            .iter()
            .map(|sample| (sample.flow, sample.bps))
            .collect();
        assert_eq!(
            samples,
            [(ProgressFlow::Tx, 94.5e6), (ProgressFlow::Rx, 12e6)]
        );
    }

    #[tokio::test]
    async fn opcoes_invalidas_do_ssh_live_sao_recusadas() {
        for (options, message) in [
            ("#{ timeout_ms: 500 }", "timeout_ms"),
            ("#{ timeout_ms: 400000 }", "timeout_ms"),
            (
                "#{ progress: #{ pattern: \"x\", flow: \"tx\" } }",
                "`value`",
            ),
            (
                "#{ progress: #{ pattern: \"(?<value>\\\\d+)\" } }",
                "sentido",
            ),
            (
                "#{ progress: #{ pattern: \"(?<value>\\\\d+)\", flow: \"up\" } }",
                "`tx` ou `rx`",
            ),
        ] {
            let script =
                format!("fn tp_run(device, params) {{ device.ssh_live(\"uptime\", {options}) }}");
            let error = execute(&script, "tp_run", json!({}), context(vec![], Effect::Read))
                .await
                .output
                .unwrap_err();
            assert!(error.contains(message), "{options}: {error}");
        }
    }

    #[tokio::test]
    async fn servidor_em_segundo_plano_e_escrita() {
        let script = r#"fn tp_run(device, params) { device.ssh_live("iperf3 -s -D -p 5201") }"#;
        let outcome = execute(
            script,
            "tp_run",
            json!({}),
            context(vec![ssh("iperf3 -s -D -p 5201", "")], Effect::Read),
        )
        .await;
        assert!(outcome.output.unwrap_err().contains("leitura"));
        assert_eq!(outcome.transcript[0].kind, "denied");
    }

    #[tokio::test]
    async fn progress_manual_valida_e_respeita_o_teto_por_segundo() {
        let script = r#"fn tp_run(device, params) {
            for i in 0..50 { device.progress(#{ flow: "rx", bps: 1000 + i }); }
            device.progress(#{ flow: "tx", bps: 2.5e6 });
        }"#;
        let (ctx, samples) = with_samples(context(vec![], Effect::Read));
        execute(script, "tp_run", json!({}), ctx)
            .await
            .output
            .unwrap();
        let count = samples.lock().unwrap().len();
        assert!(count <= MAX_SAMPLES_PER_SECOND as usize * 2, "{count}");
        assert!(count >= 1);

        let errado = r#"fn tp_run(device, params) { device.progress(#{ flow: "up", bps: 1 }) }"#;
        let error = execute(errado, "tp_run", json!({}), context(vec![], Effect::Read))
            .await
            .output
            .unwrap_err();
        assert!(error.contains("`tx` ou `rx`"), "{error}");
        let negativo = r#"fn tp_run(device, params) { device.progress(#{ flow: "tx", bps: -1 }) }"#;
        assert!(
            execute(negativo, "tp_run", json!({}), context(vec![], Effect::Read))
                .await
                .output
                .is_err()
        );
    }

    #[tokio::test]
    async fn cancelar_interrompe_a_chamada_em_andamento() {
        struct Lento;
        #[async_trait::async_trait]
        impl DeviceTransport for Lento {
            async fn execute(
                &self,
                _call: &DeviceIoCall,
            ) -> netmonitor_core::shared::errors::AppResult<DeviceIoReply> {
                tokio::time::sleep(Duration::from_secs(30)).await;
                unreachable!("cancelada antes")
            }
            fn origin(&self) -> String {
                "lento".into()
            }
        }
        let script =
            r#"fn tp_run(device, params) { device.ssh_live("sleep 30", #{ timeout_ms: 60000 }) }"#;
        let mut ctx = context(vec![], Effect::Read);
        ctx.transport = Arc::new(Lento);
        let cancel = ctx.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel.cancel();
        });
        let started = Instant::now();
        let outcome = execute(script, "tp_run", json!({}), ctx).await;
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(outcome.output.unwrap_err().contains("cancelada"));
    }

    #[test]
    fn chamada_longa_estica_o_prazo_ate_o_teto() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut ctx = context(vec![], Effect::Read);
        ctx.limits.deadline = Duration::from_secs(60);
        let inner = Inner::new(ctx);
        // Cabe: o prazo passa a cobrir a chamada e a folga.
        assert_eq!(
            inner.reserve(Duration::from_secs(50)),
            Duration::from_secs(50)
        );
        assert!(*lock(&inner.deadline) >= inner.started + Duration::from_secs(80));
        // Não cabe: limitada ao teto (2 × prazo) menos a folga.
        let allowed = inner.reserve(Duration::from_secs(300));
        assert!(allowed <= Duration::from_secs(90), "{allowed:?}");
        assert!(*lock(&inner.deadline) <= inner.started + Duration::from_secs(121));
    }

    fn ssh(command: &str, stdout: &str) -> Fixture {
        Fixture {
            ssh: Some(command.into()),
            stdout: stdout.into(),
            ..Fixture::default()
        }
    }

    #[tokio::test]
    async fn acao_le_o_equipamento_e_devolve_json() {
        let script = r#"
            fn detect(device, params) {
                let release = parse_kv(device.run("cat /etc/openwrt_release"), "=");
                #{ firmware: release.DISTRIB_RELEASE, name: device.info.name }
            }
        "#;
        let outcome = execute(
            script,
            "detect",
            json!({}),
            context(
                vec![ssh(
                    "cat /etc/openwrt_release",
                    "DISTRIB_RELEASE='23.05.2'\n",
                )],
                Effect::Read,
            ),
        )
        .await;
        assert_eq!(
            outcome.output.unwrap(),
            json!({ "firmware": "23.05.2", "name": "Roteador" })
        );
        assert_eq!(outcome.transcript.len(), 1);
        assert_eq!(outcome.transcript[0].kind, "ssh");
    }

    #[tokio::test]
    async fn acao_de_leitura_nao_escreve() {
        let script = r#"fn detect(device, params) { device.run("reboot") }"#;
        let outcome = execute(
            script,
            "detect",
            json!({}),
            context(vec![ssh("reboot", "")], Effect::Read),
        )
        .await;
        assert!(outcome.output.unwrap_err().contains("leitura"));
        assert_eq!(outcome.transcript[0].kind, "denied");
    }

    #[tokio::test]
    async fn senha_entra_pelo_marcador_e_nao_aparece_no_registro() {
        let script = r#"
            fn login(device, params) {
                let r = device.http(#{ method: "POST", path: "/login", login: true,
                                       form: #{ user: "{{username}}", pass: "{{password}}" } });
                r.body
            }
        "#;
        let fixture = Fixture {
            http: Some("POST /login".into()),
            body: "ok s3nh4".into(),
            ..Fixture::default()
        };
        let outcome = execute(
            script,
            "login",
            json!({}),
            context(vec![fixture], Effect::Read),
        )
        .await;
        // O equipamento ecoou a senha: ela não chega à tela nem pela saída.
        assert_eq!(outcome.output.unwrap(), json!("ok ********"));
        assert!(outcome.transcript[0].output.contains("********"));
        assert!(!outcome.transcript[0].output.contains("s3nh4"));
    }

    #[tokio::test]
    async fn senha_de_acesso_nao_chega_ao_script_e_segredo_da_config_so_sai_no_revelar() {
        let script = r#"
            fn detect(device, params) {
                let eco = device.run("echo test");
                let k = device.run("uci get wireless.k");
                #{ vazou: eco.contains("s3nh4"), eco: eco, chave: k, leu_chave: k == "senha-wifi" }
            }
        "#;
        let ctx = || {
            let mut ctx = context(
                vec![
                    ssh("echo test", "eco s3nh4"),
                    ssh("uci get wireless.k", "senha-wifi"),
                ],
                Effect::Read,
            );
            ctx.extras.secrets = vec!["senha-wifi".into()];
            ctx
        };
        let outcome = execute(script, "detect", json!({}), ctx()).await;
        let output = outcome.output.unwrap();
        assert_eq!(output["vazou"], json!(false));
        assert_eq!(output["eco"], json!("eco ********"));
        assert_eq!(output["leu_chave"], json!(true));
        assert_eq!(output["chave"], json!("********"));
        assert!(outcome
            .transcript
            .iter()
            .all(|entry| !entry.output.contains("senha-wifi") && !entry.output.contains("s3nh4")));

        // Revelar entrega a chave pedida; a senha de acesso continua fora.
        let outcome = execute_revealing(script, "detect", json!({}), ctx()).await;
        let output = outcome.output.unwrap();
        assert_eq!(output["chave"], json!("senha-wifi"));
        assert_eq!(output["eco"], json!("eco ********"));
        assert!(outcome
            .transcript
            .iter()
            .all(|entry| !entry.output.contains("senha-wifi")));
    }

    #[test]
    fn regex_de_plugin_tem_teto_de_memoria() {
        assert!(script_regex(r"^\d+ (\w+)$").is_ok());
        assert!(script_regex(r"\w{2000}\w{2000}").is_err());
        assert!(cached_regex(r"(\w{1000}){1000}").is_err());
    }

    #[test]
    fn segredo_vazio_nao_mascara_o_texto_todo() {
        assert_eq!(mask_text("abc", &[String::new()]), "abc");
        assert_eq!(
            mask_text("x s3nh4 y", &[String::new(), "s3nh4".into()]),
            "x ******** y"
        );
    }

    fn library(slug: &str, manifest: serde_json::Value, script: &str) -> LibraryPlugin {
        LibraryPlugin {
            slug: slug.into(),
            manifest: serde_json::from_value(manifest).unwrap(),
            script: script.into(),
        }
    }

    fn pacotes() -> LibraryPlugin {
        library(
            "pacotes",
            json!({ "slug": "pacotes", "name": "P", "version": "1.0.0", "transports": ["ssh"],
                    "actions": [
                        { "id": "detect", "title": "D", "effect": "read" },
                        { "id": "listar", "title": "L", "effect": "read" },
                        { "id": "instalar", "title": "I", "effect": "write",
                          "params": { "type": "object", "properties": {
                              "name": { "type": "string", "pattern": "[a-z]+" } } } } ] }),
            "fn detect(device, params) { 1 }
             fn listar(device, params) { device.run(\"opkg list-installed\") }
             fn instalar(device, params) { device.run(\"opkg install \" + params.name) }",
        )
    }

    #[tokio::test]
    async fn use_plugin_reaproveita_outro_plugin_pelas_mesmas_portas() {
        let script = r#"fn detect(device, params) { device.use_plugin("pacotes", "listar", #{}) }"#;
        let mut ctx = context(
            vec![ssh("opkg list-installed", "wpad-basic - 1\n")],
            Effect::Read,
        );
        ctx.extras.library = vec![pacotes()];
        let outcome = execute(script, "detect", json!({}), ctx).await;
        assert_eq!(outcome.output.unwrap(), json!("wpad-basic - 1\n"));
        assert_eq!(outcome.transcript[0].request, "opkg list-installed");

        // A ação de leitura não pode usar uma ação de escrita do outro plugin.
        let escrita = r#"fn detect(device, params) { device.use_plugin("pacotes", "instalar", #{ name: "x" }) }"#;
        let mut ctx = context(vec![], Effect::Read);
        ctx.extras.library = vec![pacotes()];
        let error = execute(escrita, "detect", json!({}), ctx)
            .await
            .output
            .unwrap_err();
        assert!(error.contains("altera o equipamento"), "{error}");

        let ausente = r#"fn detect(device, params) { device.use_plugin("outro", "x", #{}) }"#;
        let error = execute(ausente, "detect", json!({}), context(vec![], Effect::Read))
            .await
            .output
            .unwrap_err();
        assert!(error.contains("não está disponível"), "{error}");
    }

    #[tokio::test]
    async fn configuracao_chega_ao_script_e_segredo_sai_mascarado() {
        let script = r#"fn detect(device, params) {
            let s = device.settings;
            #{ ssid: s.fleet.ssid, key: s.fleet.key, id: hash_hex(s.fleet.ssid, 4) }
        }"#;
        let mut ctx = context(vec![], Effect::Read);
        ctx.extras.settings =
            json!({ "fleet": { "ssid": "Loja", "key": "senha-wifi" }, "device": {} });
        ctx.extras.secrets = vec!["senha-wifi".into()];
        let output = execute(script, "detect", json!({}), ctx)
            .await
            .output
            .unwrap();
        assert_eq!(output["ssid"], "Loja");
        assert_eq!(output["key"], "********");
        assert_eq!(output["id"].as_str().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn reduce_e_puro_e_consolida_os_membros() {
        let script = r#"
            fn detect(device, params) { 1 }
            fn somar(results, settings) {
                let total = 0;
                for r in results { total += r.output; }
                #{ total: total, alvo: settings.fleet.alvo }
            }
            fn espiar(results, settings) { device.run("uptime") }
        "#;
        let results = json!([ { "deviceId": 1, "output": 2 }, { "deviceId": 2, "output": 3 } ]);
        let settings = json!({ "fleet": { "alvo": 5 } });
        let total = reduce(script, "somar", results.clone(), settings.clone(), vec![])
            .await
            .unwrap();
        assert_eq!(total, json!({ "total": 5, "alvo": 5 }));
        assert!(reduce(script, "espiar", results, settings, vec![])
            .await
            .is_err());
    }

    #[tokio::test]
    async fn throw_do_plugin_chega_limpo_ao_operador() {
        let script = r#"
            fn falha(device) { throw "Unknown package 'x'"; }
            fn detect(device, params) { falha(device) }
        "#;
        let outcome = execute(script, "detect", json!({}), context(vec![], Effect::Read)).await;
        assert_eq!(outcome.output.unwrap_err(), "Unknown package 'x'");
    }

    #[tokio::test]
    async fn laco_infinito_e_interrompido() {
        let script = "fn detect(device, params) { loop { } }";
        let mut ctx = context(vec![], Effect::Read);
        ctx.limits.max_operations = 10_000;
        let outcome = execute(script, "detect", json!({}), ctx).await;
        assert!(outcome.output.unwrap_err().contains("limite de operações"));
    }

    #[tokio::test]
    async fn eval_e_import_nao_existem() {
        let eval = "fn detect(device, params) { eval(\"1\") }";
        assert!(
            execute(eval, "detect", json!({}), context(vec![], Effect::Read))
                .await
                .output
                .is_err()
        );
        assert!(entry_points("import \"x\" as y; fn detect(device, params) { 1 }").is_err());
    }

    #[tokio::test]
    async fn url_absoluta_e_recusada() {
        let script = r#"fn detect(device, params) { device.get("http://8.8.8.8/") }"#;
        let outcome = execute(script, "detect", json!({}), context(vec![], Effect::Read)).await;
        assert!(outcome.output.unwrap_err().contains("caminho relativo"));
    }

    #[tokio::test]
    async fn transporte_nao_declarado_e_recusado() {
        let script = r#"fn detect(device, params) { device.telnet("uptime") }"#;
        let outcome = execute(script, "detect", json!({}), context(vec![], Effect::Read)).await;
        assert!(outcome.output.unwrap_err().contains("não declara"));
    }

    #[tokio::test]
    async fn cookie_do_login_volta_na_proxima_chamada() {
        struct Echo;
        #[async_trait::async_trait]
        impl DeviceTransport for Echo {
            async fn execute(
                &self,
                call: &DeviceIoCall,
            ) -> netmonitor_core::shared::errors::AppResult<DeviceIoReply> {
                let DeviceIoCall::HttpRequest { request, .. } = call else {
                    unreachable!()
                };
                let cookie = request
                    .headers
                    .iter()
                    .find(|(name, _)| name == "Cookie")
                    .map(|(_, value)| value.clone())
                    .unwrap_or_default();
                Ok(DeviceIoReply::Http {
                    status: 200,
                    headers: vec![("set-cookie".into(), "sysauth=abc; path=/".into())],
                    body: cookie,
                })
            }
            fn origin(&self) -> String {
                "eco".into()
            }
        }
        let script = r#"
            fn detect(device, params) {
                device.get("/a");
                device.get("/b").body
            }
        "#;
        let mut ctx = context(vec![], Effect::Read);
        ctx.transport = Arc::new(Echo);
        let outcome = execute(script, "detect", json!({}), ctx).await;
        assert_eq!(outcome.output.unwrap(), json!("sysauth=abc"));
    }

    #[tokio::test]
    async fn grupos_de_regex_e_juncao() {
        let script = r#"fn detect(device, params) {
            let g = regex_groups("wireless.radio0.channel='36'", "^wireless\\.([^.=]+)\\.([^=]+)=(.*)$");
            #{ groups: g, none: regex_groups("x", "^y$"), joined: join_with(["a", 1, "b"], ", ") }
        }"#;
        let output = execute(script, "detect", json!({}), context(vec![], Effect::Read))
            .await
            .output
            .unwrap();
        assert_eq!(output["groups"], json!(["radio0", "channel", "'36'"]));
        assert_eq!(output["none"], Value::Null);
        assert_eq!(output["joined"], "a, 1, b");
    }

    #[test]
    fn utilitarios_de_texto() {
        let kv = parse_kv("A='1'\nB=\"dois\"\nsem separador\n", "=");
        assert_eq!(kv.get("A").map(String::as_str), Some("1"));
        assert_eq!(kv.get("B").map(String::as_str), Some("dois"));
        assert_eq!(kv.len(), 2);
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(url_encode("a b&c"), "a%20b%26c");
    }

    #[test]
    fn funcoes_do_script_com_aridade() {
        let functions = entry_points("fn detect(device, params) { 1 } fn aux(x) { x }").unwrap();
        assert!(functions.contains(&("detect".to_string(), 2)));
        assert!(functions.contains(&("aux".to_string(), 1)));
    }

    #[tokio::test]
    async fn use_plugin_recusa_acao_que_revela_segredo() {
        let revelador = library(
            "wifi",
            json!({
                "slug": "wifi", "name": "Wi-Fi", "version": "1.0.0", "transports": ["ssh"],
                "actions": [
                    { "id": "detect", "title": "D", "effect": "read" },
                    { "id": "show_key", "title": "Ver senha", "effect": "read", "reveals": true }
                ]
            }),
            "fn detect(device, params) { 1 } fn show_key(device, params) { #{ key: \"segredo\" } }",
        );
        let script = r#"fn detect(device, params) { device.use_plugin("wifi", "show_key", #{}) }"#;
        let mut ctx = context(vec![], Effect::Read);
        ctx.extras.library = vec![revelador];
        let error = execute(script, "detect", json!({}), ctx)
            .await
            .output
            .unwrap_err();
        assert!(error.contains(super::super::reveal::ONLY_HERE), "{error}");
    }

    #[tokio::test]
    async fn login_true_nao_rebaixa_delete_ou_put_para_leitura() {
        for method in ["DELETE", "PUT", "PATCH"] {
            let script = format!(
                r#"fn detect(device, params) {{ device.http(#{{ method: "{method}", path: "/api/x", login: true }}) }}"#
            );
            let outcome =
                execute(&script, "detect", json!({}), context(vec![], Effect::Read)).await;
            let error = outcome.output.unwrap_err();
            assert!(error.contains("leitura"), "{method}: {error}");
            assert_eq!(outcome.transcript[0].kind, "denied");
        }
    }

    #[tokio::test]
    async fn sleep_do_script_respeita_o_prazo_e_o_cancelamento() {
        let script = "fn tp_run(device, params) { try { sleep(6); } catch { } 1 }";
        let mut ctx = context(vec![], Effect::Read);
        ctx.limits.deadline = Duration::from_millis(200);
        let started = Instant::now();
        let error = execute(script, "tp_run", json!({}), ctx)
            .await
            .output
            .unwrap_err();
        assert!(error.contains("tempo limite"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(3));

        let ctx = context(vec![], Effect::Read);
        let cancel = ctx.cancel.clone();
        let started = Instant::now();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel.cancel();
        });
        let error = execute(
            "fn tp_run(device, params) { sleep(6.0); 1 }",
            "tp_run",
            json!({}),
            ctx,
        )
        .await
        .output
        .unwrap_err();
        assert!(error.contains("cancelada"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn segredo_escapado_para_o_shell_json_ou_url_tambem_e_mascarado() {
        let script = r#"fn tp_run(device, params) {
            let senha = params.key;
            print("shell " + shell_quote(senha));
            print("json " + json_encode(#{ k: senha }));
            print("url " + url_encode(senha));
            print("puro " + senha);
        }"#;
        let mut ctx = context(vec![], Effect::Read);
        let senha = r#"joao's "casa" 123"#;
        ctx.extras.secrets = vec!["joao".into(), senha.into()];
        let outcome = execute(script, "tp_run", json!({ "key": senha }), ctx).await;
        let text = outcome
            .transcript
            .iter()
            .map(|entry| entry.output.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for piece in ["joao", "casa", "123"] {
            assert!(!text.contains(piece), "vazou `{piece}`: {text}");
        }
    }
}
