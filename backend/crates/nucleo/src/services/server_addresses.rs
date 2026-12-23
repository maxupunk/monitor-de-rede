//! Por onde os equipamentos alcançam este servidor.
//!
//! # O conceito
//!
//! Um servidor, várias portas de entrada. Quando se configura um roteador para
//! mandar syslog (ou qualquer outra coisa) para o NetMonitor, a pergunta é
//! sempre a mesma — *para qual endereço?* — e a resposta honesta é **depende de
//! onde o equipamento está**:
//!
//! | de onde o equipamento fala | por onde ele alcança |
//! |---|---|
//! | mesma rede local | o IP deste servidor na LAN |
//! | atrás do túnel | o IP deste servidor dentro da VPN |
//! | outro local, pela internet | o IP público ou o DDNS |
//!
//! Sem um lugar para isso, cada tela reinventava um palpite. A tela de logs
//! mandava o host da barra de endereços do navegador — que é `localhost` para
//! quem abre a interface na própria máquina, e `localhost` gravado num roteador
//! o faz mandar o log para si mesmo, sem erro e sem nada chegando.
//!
//! # A lista é descoberta, não digitada
//!
//! Três dos endereços o sistema já conhece, e obrigar o operador a redigitá-los
//! seria pedir que ele repita o que a máquina sabe:
//!
//! - **Rede local** — a rota de saída deste servidor;
//! - **Túnel VPN** — o primeiro endereço útil da faixa do WireGuard, que é o
//!   mesmo cálculo que o `server_service` usa para configurar a interface;
//! - **Internet** — o `public_endpoint` do servidor VPN, que o operador já teve
//!   de preencher para os peers funcionarem.
//!
//! O que se guarda é só o que o operador **acrescentou ou corrigiu**. Guardar
//! também os detectados os congelaria: o IP da LAN muda, e a lista continuaria
//! mostrando o antigo com toda a confiança.
//!
//! # O que se guarda
//!
//! Em `system_settings`, chave [`STORAGE_KEY`], pelo mesmo motivo do
//! `syslog.source_bindings`: são poucas linhas, escritas por ação manual, sem
//! FK para lugar nenhum — e a tabela já entra no backup e no `truncate` de
//! teste sem trabalho adicional.

use std::{collections::HashMap, net::IpAddr};

use sea_orm::{ConnectionTrait, DatabaseConnection, EntityTrait};
use serde::{Deserialize, Serialize};

use crate::{
    models::{
        _entities::{devices, networks, vpn_servers},
        system_settings,
    },
    services::{
        devices::access,
        shared::{
            cidr::first_usable_address,
            errors::{AppError, AppResult},
        },
        syslog::{hints, nat::NatDetector},
    },
};

/// Chave em `system_settings`.
pub const STORAGE_KEY: &str = "server.addresses";

/// Destino usado só para descobrir a rota de saída.
///
/// É a faixa de documentação da RFC 5737: não existe host lá, e **nada é
/// transmitido** — o `connect` de UDP apenas faz o kernel consultar a tabela de
/// rotas. Usar um IP real (um resolvedor público, por exemplo) daria o mesmo
/// resultado e insinuaria um tráfego que não acontece.
const DESTINO_DE_SONDAGEM: &str = "192.0.2.1";

/// Os tipos que o sistema conhece, mais o que o operador inventar.
///
/// O domínio não é detectado — nenhum lado do servidor sabe por qual nome o
/// mundo o chama —, mas é um tipo próprio e não um "outro endereço": quando
/// existe, é o caminho que sobrevive a troca de IP e a proxy HTTPS, e por isso
/// vira o padrão dos comandos de instalação.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressKind {
    Lan,
    Vpn,
    Public,
    Domain,
    Custom,
}

impl AddressKind {
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Lan => "lan",
            Self::Vpn => "vpn",
            Self::Public => "public",
            Self::Domain => "domain",
            Self::Custom => "custom",
        }
    }

    /// O tipo de um endereço fixo da lista; `None` para o personalizado, que
    /// tem id próprio.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        [Self::Lan, Self::Vpn, Self::Public, Self::Domain]
            .into_iter()
            .find(|kind| kind.id() == id)
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Lan => "Rede local",
            Self::Vpn => "Túnel VPN",
            Self::Public => "Internet",
            Self::Domain => "Domínio",
            Self::Custom => "Outro endereço",
        }
    }

    /// A frase que explica **quando** usar este endereço. É ela que carrega o
    /// conceito na tela — sem ela a lista vira três IPs sem critério.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Lan => "Para equipamentos na mesma rede que este servidor",
            Self::Vpn => "Para equipamentos que chegam pelo túnel WireGuard",
            Self::Public => "Para equipamentos em outro local, que chegam pela internet",
            Self::Domain => {
                "Para quem chega pelo nome (DNS ou proxy HTTPS): agentes remotos, interface web e equipamentos que resolvem o domínio"
            }
            Self::Custom => "Endereço definido por você",
        }
    }
}

/// Uma entrada da lista, já resolvida.
#[derive(Debug, Clone)]
pub struct ServerAddress {
    pub id: String,
    pub kind: AddressKind,
    pub label: String,
    pub description: String,
    /// O que vale hoje: a correção do operador, ou o detectado.
    pub value: Option<String>,
    /// O que o servidor descobriu sozinho, para a tela poder oferecer
    /// "voltar ao detectado" depois de uma correção.
    pub detected: Option<String>,
    pub overridden: bool,
    /// De onde veio o valor. A tela mostra: palpite apresentado como certeza é
    /// pior do que campo vazio.
    pub source: String,
    /// Chega-se por HTTPS (hoje, só o domínio atrás de proxy).
    pub https: bool,
}

/// O documento guardado — só o que o operador acrescentou ou corrigiu.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredAddresses {
    /// Correções sobre os detectados, por tipo (`lan`, `vpn`, `public`).
    #[serde(default)]
    pub overrides: HashMap<String, String>,
    #[serde(default)]
    pub custom: Vec<CustomAddress>,
    /// Qual usar quando nada indicar outro. Opcional de propósito: sem escolha
    /// explícita, a sugestão vem da rota até o equipamento, que acerta mais.
    #[serde(default)]
    pub preferred_id: Option<String>,
    /// O domínio está atrás de um proxy HTTPS: os agentes conectam em
    /// `https://domínio`, sem a porta publicada da API.
    #[serde(default)]
    pub domain_https: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomAddress {
    pub id: String,
    pub label: String,
    pub value: String,
}

/// Lê o documento. JSON corrompido vira documento vazio: um valor ilegível não
/// pode impedir a tela de abrir nem apagar os detectados.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn stored<C: ConnectionTrait>(db: &C) -> AppResult<StoredAddresses> {
    Ok(system_settings::Model::get(db, STORAGE_KEY)
        .await?
        .and_then(|linha| linha.value)
        .and_then(|texto| serde_json::from_str(&texto).ok())
        .unwrap_or_default())
}

/// Grava o documento, validando antes.
///
/// # Errors
///
/// Endereço inutilizável, rótulo vazio, ou erro do banco.
pub async fn save<C: ConnectionTrait>(db: &C, mut documento: StoredAddresses) -> AppResult<()> {
    // Descartar os brancos **antes** de validar: correção em branco significa
    // "voltar ao detectado", e validá-la primeiro tornaria isso impossível —
    // string vazia não passa em nenhum crivo de endereço.
    documento
        .overrides
        .retain(|_, valor| !valor.trim().is_empty());

    if let Some(valor) = documento.overrides.get_mut(AddressKind::Domain.id()) {
        let dominio = valida_dominio(valor)?;
        *valor = dominio.host;
        if let Some(https) = dominio.https {
            documento.domain_https = https;
        }
    }
    for (tipo, valor) in &documento.overrides {
        if tipo == AddressKind::Domain.id() {
            continue;
        }
        valida_endereco(
            valor,
            &format!("o endereço de \"{}\"", rotulo_do_tipo(tipo)),
        )?;
    }
    for entrada in &mut documento.custom {
        if entrada.label.trim().is_empty() {
            return Err(AppError::validation(
                "Todo endereço personalizado precisa de um nome que diga quando usá-lo.",
            ));
        }
        entrada.label = entrada.label.trim().to_owned();
        valida_endereco(
            &entrada.value,
            &format!("o endereço de \"{}\"", entrada.label),
        )?;
        entrada.value = entrada.value.trim().to_owned();
        if entrada.id.trim().is_empty() {
            entrada.id = format!("custom:{}", uuid::Uuid::new_v4());
        }
    }
    // O padrão que apontava para um endereço removido volta ao automático: um
    // id órfão ficaria gravado sem nada na tela que o mostrasse.
    if documento.preferred_id.as_deref().is_some_and(|id| {
        AddressKind::from_id(id).is_none() && !documento.custom.iter().any(|item| item.id == id)
    }) {
        documento.preferred_id = None;
    }
    let texto = serde_json::to_string(&documento)
        .map_err(|error| AppError::Internal(anyhow::Error::new(error)))?;
    system_settings::Model::set(db, STORAGE_KEY, Some(texto)).await?;
    Ok(())
}

/// Apaga a correção de um tipo quando ela virou cópia do valor detectado.
///
/// Chamada quando a fonte do detectado muda — hoje, quando o servidor VPN grava
/// um `public_endpoint` novo. Sem isto a correção sobrevive como cópia inerte, e
/// **na mudança seguinte ela vence em silêncio**: os peers passariam a usar o
/// endpoint novo enquanto o syslog continuaria apontando para o antigo, sem
/// nada na tela indicando que as duas coisas se separaram.
///
/// Devolve se algo foi apagado.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn forget_override_if(
    db: &DatabaseConnection,
    tipo: &str,
    detectado: &str,
) -> AppResult<bool> {
    let detectado = detectado.trim();
    if detectado.is_empty() {
        return Ok(false);
    }
    let mut documento = stored(db).await?;
    let redundante = documento
        .overrides
        .get(tipo)
        .is_some_and(|valor| valor.trim() == detectado);
    if !redundante {
        return Ok(false);
    }
    documento.overrides.remove(tipo);
    save(db, documento).await?;
    Ok(true)
}

fn rotulo_do_tipo(tipo: &str) -> &'static str {
    AddressKind::from_id(tipo)
        .unwrap_or(AddressKind::Custom)
        .label()
}

/// Recusa o que não serve para ser gravado num equipamento.
///
/// `localhost` é o caso que motivou tudo isto: aceito por qualquer comando de
/// configuração, e faz o aparelho mandar o tráfego para si mesmo.
fn valida_endereco(valor: &str, campo: &str) -> AppResult<()> {
    if hints::sanitiza_endereco(Some(valor)).is_none() {
        if !hints::aponta_para_si_mesmo(valor) {
            return Err(AppError::validation(format!(
                "`{}` não serve como {campo}: não é um IP nem um nome válido. Use um IP \
                 (192.168.1.10), um nome (netmonitor.empresa.lan) ou um deles com a porta \
                 (192.168.1.10:3333), sem espaços nem símbolos.",
                valor.trim()
            )));
        }
        return Err(AppError::validation(format!(
            "`{}` não serve como {campo}: é um endereço que aponta o equipamento para ele mesmo. \
             Informe o IP ou o nome pelo qual ele alcança este servidor.",
            valor.trim()
        )));
    }
    Ok(())
}

/// Domínio já conferido: o host (com porta, se veio) e se a URL digitada
/// dizia `https://`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedDomain {
    pub host: String,
    pub https: Option<bool>,
}

/// Normaliza e confere o domínio: um nome DNS (`monitor.empresa.com.br`),
/// opcionalmente com porta, ou a URL (`https://monitor.empresa.com.br`) de
/// quem tem um proxy HTTPS na frente. Guarda-se só o host — o mesmo valor
/// serve de destino de syslog, onde uma URL não faria sentido; o esquema vira
/// o indicador [`StoredAddresses::domain_https`]. IP não é domínio: ele tem o
/// lugar dele em "Rede local" ou "Internet".
///
/// # Errors
///
/// Valor que não é um nome de domínio.
pub fn valida_dominio(valor: &str) -> AppResult<CheckedDomain> {
    let limpo = valor.trim().trim_end_matches('/');
    let (resto, https) = if let Some(resto) = limpo.strip_prefix("https://") {
        (resto, Some(true))
    } else if let Some(resto) = limpo.strip_prefix("http://") {
        (resto, Some(false))
    } else {
        (limpo, None)
    };
    let host = match resto.rsplit_once(':') {
        Some((host, porta)) if porta.parse::<u16>().is_ok_and(|porta| porta > 0) => host,
        _ => resto,
    };
    let rotulos: Vec<&str> = host.split('.').collect();
    let nome_valido = rotulos.len() >= 2
        && host.len() <= 253
        && rotulos.iter().all(|rotulo| {
            !rotulo.is_empty()
                && rotulo.len() <= 63
                && !rotulo.starts_with('-')
                && !rotulo.ends_with('-')
                && rotulo
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
        && rotulos
            .last()
            .is_some_and(|tld| tld.chars().any(|c| c.is_ascii_alphabetic()));
    if !nome_valido || host.parse::<IpAddr>().is_ok() {
        return Err(AppError::validation(format!(
            "`{limpo}` não é um domínio. Informe o nome, como monitor.empresa.com.br, ou a URL com proxy HTTPS, como https://monitor.empresa.com.br. Para IP use \"Rede local\" ou \"Internet\"."
        )));
    }
    valida_endereco(resto, "o domínio")?;
    Ok(CheckedDomain {
        host: resto.to_ascii_lowercase(),
        https,
    })
}

/// O endereço que os comandos de instalação usam quando ninguém escolheu
/// outro: o marcado como padrão pelo operador e, sem marcação, o domínio.
#[must_use]
pub fn default_address_id<'a>(
    lista: &'a [ServerAddress],
    preferido: Option<&str>,
) -> Option<&'a ServerAddress> {
    let com_valor = |id: &str| {
        lista
            .iter()
            .find(|item| item.id == id && item.value.is_some())
    };
    preferido
        .and_then(com_valor)
        .or_else(|| com_valor(AddressKind::Domain.id()))
}

/// Monta a lista completa: detectados, corrigidos e personalizados.
///
/// # Errors
///
/// Propaga erro do banco.
/// O detector do serviço de syslog quando ele existe; um recém-criado quando
/// não. A detecção é barata e o resultado é o mesmo — o que não pode acontecer
/// é a lista de endereços depender da ingestão estar ligada.
#[must_use]
pub fn nat_detector(ctx: &loco_rs::app::AppContext) -> NatDetector {
    crate::services::syslog::SyslogService::from_context(ctx)
        .map_or_else(NatDetector::detect, |servico| {
            servico.ingestor.resolver().nat().clone()
        })
}

pub async fn list(db: &DatabaseConnection, nat: &NatDetector) -> AppResult<Vec<ServerAddress>> {
    resolved_list(db, nat, da_rede_local(nat), false).await
}

/// Lista usada ao configurar um equipamento específico.
///
/// Em rede bridge a rota do processo termina no IP interno do container. Nesse
/// caso, para equipamentos da LAN, o endereço pelo qual a interface web foi
/// acessada é a observação do lado de fora da tradução do Docker. Ele só entra
/// quando a rota nativa não trouxe uma resposta e nunca vence uma correção do
/// operador.
pub async fn list_for_provision(
    db: &DatabaseConnection,
    nat: &NatDetector,
    device: &devices::Model,
    access: &access::ResolvedAccess,
    observed_address: Option<&str>,
) -> AppResult<Vec<ServerAddress>> {
    let routed = da_rede_local(nat);
    let observed = routed
        .is_none()
        .then(|| observed_lan_address(device, access, nat, observed_address))
        .flatten();
    let observed_used = observed.is_some();
    resolved_list(db, nat, routed.or(observed), observed_used).await
}

async fn resolved_list(
    db: &DatabaseConnection,
    nat: &NatDetector,
    lan_address: Option<String>,
    observed_lan: bool,
) -> AppResult<Vec<ServerAddress>> {
    let documento = stored(db).await?;
    let (vpn_address, public_endpoint) = do_servidor_vpn(db).await?;

    let mut lista = vec![
        monta(AddressKind::Lan, lan_address, &documento, nat),
        monta(AddressKind::Vpn, vpn_address, &documento, nat),
        monta(AddressKind::Public, public_endpoint, &documento, nat),
        monta(AddressKind::Domain, None, &documento, nat),
    ];
    if observed_lan && !lista[0].overridden {
        lista[0].source =
            "endereço externo observado antes da bridge do Docker nesta sessão".to_owned();
    }
    lista.extend(documento.custom.iter().map(|entrada| ServerAddress {
        id: entrada.id.clone(),
        kind: AddressKind::Custom,
        label: entrada.label.clone(),
        description: AddressKind::Custom.description().to_owned(),
        value: Some(entrada.value.clone()),
        detected: None,
        overridden: true,
        source: "definido por você".to_owned(),
        https: false,
    }));
    Ok(lista)
}

fn observed_lan_address(
    device: &devices::Model,
    access: &access::ResolvedAccess,
    nat: &NatDetector,
    raw: Option<&str>,
) -> Option<String> {
    if access.mode != access::AccessMode::Local {
        return None;
    }
    let clean = hints::sanitiza_endereco(raw)?;
    let normalized = clean
        .parse::<IpAddr>()
        .map_or_else(|_| clean.to_ascii_lowercase(), |ip| ip.to_string());
    if normalized
        .parse::<IpAddr>()
        .is_ok_and(|address| nat.is_masked(address))
    {
        return None;
    }
    let is_device_address = device.ip_address.as_deref().is_some_and(|device_address| {
        let device_address = device_address.trim();
        device_address.eq_ignore_ascii_case(&normalized)
            || device_address
                .parse::<IpAddr>()
                .ok()
                .zip(normalized.parse::<IpAddr>().ok())
                .is_some_and(|(left, right)| left == right)
    });
    (!is_device_address).then_some(normalized)
}

fn monta(
    kind: AddressKind,
    detectado: Option<String>,
    documento: &StoredAddresses,
    nat: &NatDetector,
) -> ServerAddress {
    let correcao = documento
        .overrides
        .get(kind.id())
        .map(|valor| valor.trim().to_owned())
        .filter(|valor| !valor.is_empty());
    let overridden = correcao.is_some();
    let source = if overridden && kind == AddressKind::Domain {
        "definido por você".to_owned()
    } else if overridden {
        "corrigido por você".to_owned()
    } else if detectado.is_some() {
        match kind {
            AddressKind::Lan => "detectado neste servidor".to_owned(),
            AddressKind::Vpn | AddressKind::Public => "do servidor WireGuard".to_owned(),
            AddressKind::Domain | AddressKind::Custom => "definido por você".to_owned(),
        }
    } else {
        motivo_de_nao_detectar(kind, nat)
    };

    ServerAddress {
        id: kind.id().to_owned(),
        kind,
        label: kind.label().to_owned(),
        description: kind.description().to_owned(),
        value: correcao.clone().or_else(|| detectado.clone()),
        detected: detectado,
        overridden,
        source,
        https: kind == AddressKind::Domain && documento.domain_https,
    }
}

/// Por que um endereço não foi descoberto.
///
/// Dizer só "não detectado" deixaria o operador procurando defeito. Cada caso
/// tem uma causa concreta, e a do container é a mais comum e a menos óbvia.
fn motivo_de_nao_detectar(kind: AddressKind, nat: &NatDetector) -> String {
    match kind {
        AddressKind::Lan if nat.bridged_container() => {
            "não detectado — em container de rede bridge o servidor enxerga só a ponte, não o IP \
             da máquina"
                .to_owned()
        }
        AddressKind::Lan => "não detectado — informe o IP deste servidor na rede".to_owned(),
        AddressKind::Vpn => "não detectado — nenhum servidor WireGuard configurado".to_owned(),
        AddressKind::Public => {
            "não detectado — o servidor WireGuard está sem endereço público".to_owned()
        }
        AddressKind::Domain => {
            "não definido — informe o domínio se este servidor tiver um (ex.: monitor.empresa.com.br)"
                .to_owned()
        }
        AddressKind::Custom => "definido por você".to_owned(),
    }
}

/// O endereço de saída deste servidor.
///
/// Num container em rede bridge a rota devolve o IP da ponte, que é correto
/// para o kernel e inútil para um roteador. Devolver `None` ali é mais honesto
/// do que oferecer `172.17.0.2` como "o endereço da rede local".
fn da_rede_local(nat: &NatDetector) -> Option<String> {
    if nat.bridged_container() {
        return None;
    }
    DESTINO_DE_SONDAGEM
        .parse::<IpAddr>()
        .ok()
        .and_then(hints::local_address_toward)
        .map(|endereco| endereco.to_string())
}

/// O endereço do servidor dentro do túnel e o endpoint público.
///
/// O endereço do túnel **não é uma coluna**: é o primeiro endereço útil da
/// faixa da rede vinculada, o mesmo cálculo que o `server_service` usa para
/// montar a interface. Duplicar a conta aqui divergiria dela na primeira
/// mudança — daí a chamada ao mesmo helper.
async fn do_servidor_vpn(db: &DatabaseConnection) -> AppResult<(Option<String>, Option<String>)> {
    let Some(servidor) = vpn_servers::Entity::find().one(db).await? else {
        return Ok((None, None));
    };
    let publico = servidor
        .public_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|valor| !valor.is_empty())
        .map(str::to_owned);

    let endereco = match networks::Entity::find_by_id(servidor.network_id)
        .one(db)
        .await?
    {
        Some(rede) => first_usable_address(&rede.cidr)
            .ok()
            .map(|endereco| endereco.to_string()),
        None => None,
    };
    Ok((endereco, publico))
}

/// Qual endereço oferecer para um equipamento específico, e por quê.
///
/// A ordem não é arbitrária:
///
/// 1. **a forma de acesso declarada no cadastro**, porque declaração não é
///    palpite — quem declarou sabe de algo que este servidor não observa;
/// 2. **a rota de saída**: se o sistema operacional sai por `10.8.0.1` para
///    falar com o equipamento, é por `10.8.0.1` que ele volta. Resolve LAN e
///    túnel de uma vez, sem classificar nada — com uma ressalva: rota que
///    aponta para o endereço do túnel só vale para equipamento da VPN;
/// 3. **a rede em comum**: se o inventário tem um CIDR que contém o IP do
///    equipamento **e** um dos endereços deste servidor, eles se alcançam
///    direto — sem NAT e sem túnel no caminho. É a resposta para o caso em
///    que a rota não resolve (num container de rede bridge ela devolve o IP
///    da ponte, não o da máquina);
/// 4. **a forma de acesso deduzida** — peer da VPN, faixa do túnel, endereço
///    privado ou público — para quando a rota não resolve;
/// 5. o marcado como padrão. Sem nenhum desses, a resposta é `None`, e não o
///    primeiro endereço com valor: oferecê-lo apresentaria como conclusão o
///    que é chute — e era assim que um equipamento de rede local herdava o
///    endereço do túnel quando o da LAN não estava detectado.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn suggest_for(
    db: &DatabaseConnection,
    dispositivo: &devices::Model,
    lista: &[ServerAddress],
) -> AppResult<Option<(String, String)>> {
    let contexto = access::AccessContext::load(db).await?;
    suggest_with(
        db,
        dispositivo,
        lista,
        &contexto,
        &contexto.resolve(dispositivo),
    )
    .await
}

/// Igual a [`suggest_for`], com a forma de acesso já resolvida.
///
/// Existe para quem já carregou o [`access::AccessContext`] — resolver de novo
/// custaria três consultas para chegar à mesma conclusão.
///
/// # Errors
///
/// Propaga erro do banco.
pub async fn suggest_with(
    db: &DatabaseConnection,
    dispositivo: &devices::Model,
    lista: &[ServerAddress],
    contexto: &access::AccessContext,
    acesso: &access::ResolvedAccess,
) -> AppResult<Option<(String, String)>> {
    if acesso.declared {
        if let Some(entrada) = com_valor(lista, acesso.mode.address_kind()) {
            return Ok(Some((
                entrada,
                format!(
                    "o cadastro diz que este equipamento acessa por {}",
                    acesso.mode.label().to_lowercase()
                ),
            )));
        }
    }

    let host = dispositivo
        .ip_address
        .as_deref()
        .map(str::trim)
        .filter(|valor| !valor.is_empty())
        .and_then(|texto| texto.parse::<IpAddr>().ok());

    if let Some(saida) = host.and_then(hints::local_address_toward) {
        let saida = saida.to_string();
        if let Some(entrada) = lista
            .iter()
            .find(|item| item.value.as_deref() == Some(&saida))
        {
            // A rota pelo túnel só comprova algo para equipamento da VPN.
            // Fora dela ela é artefato da configuração do WireGuard, não prova
            // de que o aparelho atravessa o túnel — e sugerir `10.8.0.1` para
            // quem não o alcança grava no roteador um destino que falha em
            // silêncio, exatamente o erro que este módulo existe para evitar.
            if entrada.kind != AddressKind::Vpn || acesso.mode == access::AccessMode::Vpn {
                return Ok(Some((
                    entrada.id.clone(),
                    format!("este servidor alcança o equipamento por {saida}"),
                )));
            }
        }
    }

    // Mesma rede cadastrada: o inventário dizendo que o equipamento e um dos
    // endereços deste servidor dividem um CIDR é a prova de que o syslog vai
    // direto, sem NAT nem túnel no caminho. Endereço que não é IP (o DDNS do
    // endpoint público) não participa — não há faixa onde colocá-lo.
    if let Some(ip) = host {
        for item in lista {
            let Some(endereco) = item
                .value
                .as_deref()
                .and_then(|valor| valor.parse::<IpAddr>().ok())
            else {
                continue;
            };
            if let Some((nome, cidr)) = contexto.rede_em_comum(ip, endereco) {
                return Ok(Some((
                    item.id.clone(),
                    format!("está na mesma rede do equipamento — \"{nome}\" ({cidr})"),
                )));
            }
        }
    }

    // A dedução entra quando a rota não resolveu: um peer de VPN que ainda não
    // fechou o túnel não tem rota, e o endereço do túnel continua sendo a
    // aposta certa — é por ele que o equipamento vai falar com este servidor.
    if let Some(entrada) = com_valor(lista, acesso.mode.address_kind()) {
        return Ok(Some((entrada, acesso.reason.clone())));
    }

    let documento = stored(db).await?;
    if let Some(preferido) = documento
        .preferred_id
        .as_deref()
        .and_then(|id| com_valor(lista, id))
    {
        return Ok(Some((preferido, "marcado como padrão".to_owned())));
    }

    // Sem evidência nenhuma, a resposta honesta é "não sei": a tela abre o
    // seletor em vez de fechar uma conclusão errada. O primeiro endereço com
    // valor costuma ser o do túnel, e sugeri-lo para um equipamento que não
    // está na VPN era exatamente o erro que este `None` elimina.
    Ok(None)
}

fn com_valor(lista: &[ServerAddress], id: &str) -> Option<String> {
    lista
        .iter()
        .find(|item| item.id == id && item.value.is_some())
        .map(|item| item.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_schema::{MigratorTrait, TestMigrator as Migrator};
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};

    async fn banco() -> DatabaseConnection {
        let db = sea_orm::Database::connect(
            sea_orm::ConnectOptions::new("sqlite::memory:".to_owned())
                .max_connections(1)
                .min_connections(1)
                .to_owned(),
        )
        .await
        .expect("banco");
        Migrator::up(&db, None).await.expect("migrations");
        db
    }

    fn documento_vazio() -> StoredAddresses {
        StoredAddresses::default()
    }

    #[tokio::test]
    async fn a_lista_traz_os_tres_tipos_conhecidos_mesmo_sem_nada_configurado() {
        // Tipo não detectado continua na lista, com o motivo: escondê-lo faria
        // o operador não descobrir que aquela situação existe.
        let db = banco().await;
        let lista = list(&db, &NatDetector::none()).await.expect("lista");

        assert_eq!(lista.len(), 4);
        assert_eq!(lista[3].kind, AddressKind::Domain);
        assert!(lista[3].value.is_none(), "domínio não é detectado");
        assert_eq!(lista[0].kind, AddressKind::Lan);
        assert_eq!(lista[1].kind, AddressKind::Vpn);
        assert_eq!(lista[2].kind, AddressKind::Public);
        assert!(lista[1].value.is_none(), "sem VPN configurada");
        assert!(
            lista[1].source.contains("nenhum servidor WireGuard"),
            "o motivo precisa ser concreto: {}",
            lista[1].source
        );
    }

    #[tokio::test]
    async fn o_endereco_do_tunel_sai_da_faixa_da_rede_vinculada() {
        // Não é coluna: é o primeiro endereço útil do CIDR, o mesmo cálculo que
        // o `server_service` usa para montar a interface.
        let db = banco().await;
        let rede = networks::ActiveModel {
            name: Set("VPN".to_owned()),
            cidr: Set("10.8.0.0/24".to_owned()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("rede");
        vpn_servers::ActiveModel {
            network_id: Set(rede.id),
            interface_name: Set("wg0".to_owned()),
            listen_port: Set(51820),
            public_endpoint: Set(Some("casa.ddns.net".to_owned())),
            public_key: Set("chave".to_owned()),
            private_key_encrypted: Set("cifrada".to_owned()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("servidor vpn");

        let lista = list(&db, &NatDetector::none()).await.expect("lista");
        assert_eq!(lista[1].value.as_deref(), Some("10.8.0.1"));
        assert_eq!(lista[1].source, "do servidor WireGuard");
        assert_eq!(lista[2].value.as_deref(), Some("casa.ddns.net"));
    }

    #[tokio::test]
    async fn a_correcao_do_operador_vence_o_detectado_e_pode_ser_desfeita() {
        let db = banco().await;
        let mut documento = documento_vazio();
        documento
            .overrides
            .insert("lan".to_owned(), "192.168.1.10".to_owned());
        save(&db, documento).await.expect("gravar");

        let lista = list(&db, &NatDetector::none()).await.expect("lista");
        assert_eq!(lista[0].value.as_deref(), Some("192.168.1.10"));
        assert!(lista[0].overridden);
        assert_eq!(lista[0].source, "corrigido por você");

        // Correção em branco significa "voltar ao detectado", não gravar vazio.
        let mut documento = stored(&db).await.expect("ler");
        documento
            .overrides
            .insert("lan".to_owned(), "  ".to_owned());
        save(&db, documento).await.expect("gravar");
        let lista = list(&db, &NatDetector::none()).await.expect("lista");
        assert!(!lista[0].overridden, "a correção precisava sumir");
    }

    #[tokio::test]
    async fn endereco_que_aponta_para_o_proprio_equipamento_e_recusado() {
        // O erro que motivou o módulo inteiro.
        let db = banco().await;
        for ruim in ["localhost", "127.0.0.1", "::1", "0.0.0.0"] {
            let mut documento = documento_vazio();
            documento
                .overrides
                .insert("lan".to_owned(), ruim.to_owned());
            let erro = save(&db, documento).await.expect_err("devia recusar");
            assert!(
                format!("{erro:?}").contains("aponta o equipamento para ele mesmo"),
                "aceitou {ruim}"
            );
        }
    }

    #[test]
    fn formato_invalido_tem_mensagem_propria() {
        for ruim in ["host$(id)", "10.0.0.1; id", "127.1", "espaco no meio"] {
            let erro = valida_endereco(ruim, "o endereço").expect_err("devia recusar");
            let texto = format!("{erro:?}");
            assert!(
                texto.contains("não é um IP nem um nome válido"),
                "{ruim}: {texto}"
            );
            assert!(!texto.contains("ele mesmo"), "{ruim}: {texto}");
        }
    }

    #[tokio::test]
    async fn o_personalizado_exige_nome_e_ganha_id_sozinho() {
        let db = banco().await;
        let mut documento = documento_vazio();
        documento.custom.push(CustomAddress {
            id: String::new(),
            label: "  ".to_owned(),
            value: "172.20.0.5".to_owned(),
        });
        // Sem nome, a lista viraria três IPs sem critério — que é justamente o
        // que este recurso existe para evitar.
        assert!(save(&db, documento.clone()).await.is_err());

        documento.custom[0].label = " Filial Norte ".to_owned();
        save(&db, documento).await.expect("gravar");

        let guardado = stored(&db).await.expect("ler");
        assert_eq!(guardado.custom[0].label, "Filial Norte");
        assert!(guardado.custom[0].id.starts_with("custom:"));

        let lista = list(&db, &NatDetector::none()).await.expect("lista");
        assert_eq!(lista.len(), 5);
        assert_eq!(lista[4].label, "Filial Norte");
        assert_eq!(lista[4].kind, AddressKind::Custom);
    }

    #[tokio::test]
    async fn json_corrompido_nao_apaga_a_lista() {
        let db = banco().await;
        system_settings::Model::set(&db, STORAGE_KEY, Some("{não é json".to_owned()))
            .await
            .expect("gravar lixo");
        let lista = list(&db, &NatDetector::none()).await.expect("lista");
        assert_eq!(lista.len(), 4, "os tipos conhecidos continuam de pé");
    }

    #[tokio::test]
    async fn o_endereco_observado_antes_do_docker_so_completa_a_rede_local() {
        let db = banco().await;
        let dispositivo = devices::ActiveModel {
            name: Set("roteador".to_owned()),
            r#type: Set("router".to_owned()),
            status: Set("online".to_owned()),
            ip_address: Set(Some("10.0.0.2".to_owned())),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("dispositivo");
        let local = access::ResolvedAccess {
            mode: access::AccessMode::Local,
            declared: false,
            reason: "IP privado".to_owned(),
        };
        let remoto = access::ResolvedAccess {
            mode: access::AccessMode::Remote,
            declared: false,
            reason: "IP público".to_owned(),
        };
        let nat = NatDetector::none();

        assert_eq!(
            observed_lan_address(&dispositivo, &local, &nat, Some(" 10.0.0.10 ")).as_deref(),
            Some("10.0.0.10")
        );
        assert!(observed_lan_address(&dispositivo, &local, &nat, Some("localhost")).is_none());
        assert!(observed_lan_address(&dispositivo, &local, &nat, Some("10.0.0.2")).is_none());
        assert!(
            observed_lan_address(&dispositivo, &local, &nat, Some("172.24.0.1")).is_none(),
            "gateway da bridge não pode ser gravado no roteador"
        );
        assert!(
            observed_lan_address(&dispositivo, &remoto, &nat, Some("10.0.0.10")).is_none(),
            "o host da interface web não substitui o endereço público"
        );
    }

    #[tokio::test]
    async fn a_sugestao_segue_a_rota_de_saida_ate_o_equipamento() {
        // A rota resolve LAN e túnel de uma vez: se o sistema sai por X para
        // falar com o equipamento, é por X que ele volta.
        let db = banco().await;
        let dispositivo = devices::ActiveModel {
            name: Set("rt".to_owned()),
            r#type: Set("router".to_owned()),
            status: Set("online".to_owned()),
            ip_address: Set(Some("192.0.2.9".to_owned())),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("dispositivo");

        let Some(saida) = hints::local_address_toward("192.0.2.9".parse().unwrap()) else {
            // Máquina sem rota padrão: não há o que exercitar.
            return;
        };
        let saida = saida.to_string();

        // Um personalizado com exatamente o endereço de saída. O que se afirma
        // é o **valor** sugerido, não qual entrada o carrega: se a rede local
        // detectada tiver o mesmo endereço, escolher qualquer uma das duas é
        // igualmente certo — e é isso que precisa continuar valendo.
        let mut documento = documento_vazio();
        documento.custom.push(CustomAddress {
            id: "custom:teste".to_owned(),
            label: "Saída".to_owned(),
            value: saida.clone(),
        });
        save(&db, documento).await.expect("gravar");

        let lista = list(&db, &NatDetector::none()).await.expect("lista");
        let (id, motivo) = suggest_for(&db, &dispositivo, &lista)
            .await
            .expect("sugestão")
            .expect("alguma");

        let escolhida = lista.iter().find(|item| item.id == id).expect("na lista");
        assert_eq!(
            escolhida.value.as_deref(),
            Some(saida.as_str()),
            "sugeriu um endereço por onde o servidor não sai para este equipamento"
        );
        assert!(motivo.contains("alcança o equipamento por"), "{motivo}");
    }

    #[tokio::test]
    async fn a_forma_de_acesso_declarada_escolhe_o_endereco_sozinha() {
        // O ponto do recurso: sem declaração, um equipamento sem rota resolvida
        // cairia no primeiro endereço da lista. Com ela, o cadastro decide — e a
        // tela de ativação de log deixa de perguntar.
        let db = banco().await;
        let mut documento = documento_vazio();
        documento
            .overrides
            .insert("public".to_owned(), "casa.ddns.net".to_owned());
        documento
            .overrides
            .insert("lan".to_owned(), "192.168.1.10".to_owned());
        save(&db, documento).await.expect("gravar");

        let mut dispositivo = devices::ActiveModel {
            name: Set("filial".to_owned()),
            r#type: Set("router".to_owned()),
            status: Set("online".to_owned()),
            // IP privado: a dedução diria "rede local", e estaria errada.
            ip_address: Set(Some("192.168.90.1".to_owned())),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("dispositivo");
        dispositivo.access_mode = Some("remote".to_owned());

        let lista = list(&db, &NatDetector::none()).await.expect("lista");
        let (id, motivo) = suggest_for(&db, &dispositivo, &lista)
            .await
            .expect("sugestão")
            .expect("alguma");
        assert_eq!(id, "public");
        assert!(motivo.contains("cadastro"), "{motivo}");
    }

    #[tokio::test]
    async fn equipamento_de_rede_local_nao_herda_o_endereco_do_tunel() {
        // O bug: em container de rede bridge a entrada "rede local" não tem
        // valor detectado, e o fallback cega no primeiro com valor — o túnel.
        // Um roteador de LAN recebia `10.8.0.1` como conclusão, e o syslog
        // ia para um endereço que ele não alcança. Sem evidência, a resposta
        // certa é nenhuma: a tela abre o seletor em vez de chutar.
        let db = banco().await;
        let dispositivo = devices::ActiveModel {
            name: Set("roteador".to_owned()),
            r#type: Set("router".to_owned()),
            status: Set("online".to_owned()),
            ip_address: Set(Some("10.0.0.2".to_owned())),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("dispositivo");

        let lista = vec![
            monta(
                AddressKind::Lan,
                None,
                &documento_vazio(),
                &NatDetector::none(),
            ),
            monta(
                AddressKind::Vpn,
                Some("10.8.0.1".to_owned()),
                &documento_vazio(),
                &NatDetector::none(),
            ),
        ];
        assert!(
            suggest_for(&db, &dispositivo, &lista)
                .await
                .expect("sugestão")
                .is_none(),
            "equipamento fora da VPN não pode receber o endereço do túnel"
        );
    }

    fn personalizado(id: &str, valor: &str) -> ServerAddress {
        ServerAddress {
            id: id.to_owned(),
            kind: AddressKind::Custom,
            label: id.to_owned(),
            description: AddressKind::Custom.description().to_owned(),
            value: Some(valor.to_owned()),
            detected: None,
            overridden: true,
            source: "definido por você".to_owned(),
            https: false,
        }
    }

    #[test]
    fn dominio_aceita_nome_porta_e_url_e_guarda_so_o_host() {
        assert_eq!(
            valida_dominio(" Monitor.Empresa.com.br/ ").unwrap(),
            CheckedDomain {
                host: "monitor.empresa.com.br".into(),
                https: None
            }
        );
        assert_eq!(
            valida_dominio("https://monitor.empresa.com.br").unwrap(),
            CheckedDomain {
                host: "monitor.empresa.com.br".into(),
                https: Some(true)
            }
        );
        assert_eq!(
            valida_dominio("http://casa.ddns.net:8080").unwrap(),
            CheckedDomain {
                host: "casa.ddns.net:8080".into(),
                https: Some(false)
            }
        );
    }

    #[test]
    fn dominio_recusa_ip_nome_sem_ponto_e_caminho() {
        for valor in [
            "192.168.0.10",
            "localhost",
            "servidor",
            "https://monitor.empresa.com/painel",
            "monitor..com",
            "-ruim.com",
            "monitor.empresa.123",
        ] {
            assert!(valida_dominio(valor).is_err(), "{valor}");
        }
    }

    #[tokio::test]
    async fn dominio_gravado_vira_o_padrao_e_o_esquema_liga_o_https() {
        let db = banco().await;
        let mut documento = documento_vazio();
        documento
            .overrides
            .insert("domain".into(), "https://Monitor.Empresa.com.br".into());
        save(&db, documento).await.expect("grava");

        let guardado = stored(&db).await.expect("lê");
        assert_eq!(
            guardado.overrides.get("domain").map(String::as_str),
            Some("monitor.empresa.com.br")
        );
        assert!(guardado.domain_https);

        let lista = list(&db, &NatDetector::none()).await.expect("lista");
        let dominio = &lista[3];
        assert_eq!(dominio.value.as_deref(), Some("monitor.empresa.com.br"));
        assert_eq!(dominio.source, "definido por você");
        assert!(dominio.https);

        assert_eq!(
            default_address_id(&lista, None).map(|item| item.id.as_str()),
            Some("domain"),
            "sem padrão marcado, o domínio é o padrão"
        );
        assert_eq!(
            default_address_id(&lista, Some("vpn")).map(|item| item.id.as_str()),
            Some("domain"),
            "padrão marcado sem valor não vence o domínio"
        );
    }

    #[tokio::test]
    async fn a_mesma_rede_cadastrada_recomenda_o_endereco_dela() {
        // O caso real: roteador em 10.0.0.2, rede 10.0.0.0/24 no inventário e
        // um endereço deste servidor dentro dela (10.0.0.170). Em container de
        // rede bridge a rota devolve o IP da ponte e a "rede local" não é
        // detectada — é a rede em comum que responde.
        let db = banco().await;
        networks::ActiveModel {
            name: Set("Matriz".to_owned()),
            cidr: Set("10.0.0.0/24".to_owned()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("rede");
        let dispositivo = devices::ActiveModel {
            name: Set("roteador".to_owned()),
            r#type: Set("router".to_owned()),
            status: Set("online".to_owned()),
            ip_address: Set(Some("10.0.0.2".to_owned())),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("dispositivo");

        let lista = vec![
            monta(
                AddressKind::Lan,
                None,
                &documento_vazio(),
                &NatDetector::none(),
            ),
            monta(
                AddressKind::Vpn,
                Some("10.8.0.1".to_owned()),
                &documento_vazio(),
                &NatDetector::none(),
            ),
            personalizado("custom:externo", "10.0.0.170"),
        ];
        let (id, motivo) = suggest_for(&db, &dispositivo, &lista)
            .await
            .expect("sugestão")
            .expect("alguma");
        assert_eq!(id, "custom:externo");
        // Num servidor que está de fato na 10.0.0.0/24 a rota decide antes da
        // rede em comum — o id sugerido é o mesmo, só o motivo muda, e os dois
        // estão certos.
        assert!(
            motivo.contains("Matriz") || motivo.contains("alcança o equipamento por"),
            "{motivo}"
        );
    }

    #[tokio::test]
    async fn endereco_em_outra_rede_nao_e_recomendado() {
        // Um endereço do servidor numa rede que NÃO é a do equipamento não
        // serve: o roteador mandaria o log para onde não alcança.
        let db = banco().await;
        for (nome, cidr) in [("Matriz", "10.0.0.0/24"), ("Filial", "198.51.100.0/24")] {
            networks::ActiveModel {
                name: Set(nome.to_owned()),
                cidr: Set(cidr.to_owned()),
                ..Default::default()
            }
            .insert(&db)
            .await
            .expect("rede");
        }
        let dispositivo = devices::ActiveModel {
            name: Set("roteador".to_owned()),
            r#type: Set("router".to_owned()),
            status: Set("online".to_owned()),
            ip_address: Set(Some("10.0.0.2".to_owned())),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("dispositivo");

        // 198.51.100.10 é da "Filial", não da rede do equipamento.
        let lista = vec![
            monta(
                AddressKind::Lan,
                None,
                &documento_vazio(),
                &NatDetector::none(),
            ),
            personalizado("custom:filial", "198.51.100.10"),
        ];
        assert!(
            suggest_for(&db, &dispositivo, &lista)
                .await
                .expect("sugestão")
                .is_none(),
            "endereço de outra rede não pode ser sugerido"
        );
    }

    #[tokio::test]
    async fn a_rede_do_tunel_nao_conta_como_rede_em_comum() {
        // O equipamento dentro da faixa do túnel é VPN pela dedução — não pela
        // rede em comum, que exclui a rede do túnel. Se ela não excluísse, o
        // motivo mostrado na tela diria "mesma rede" para um acesso que é VPN.
        let db = banco().await;
        let rede = networks::ActiveModel {
            name: Set("VPN".to_owned()),
            cidr: Set("10.8.0.0/24".to_owned()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("rede");
        vpn_servers::ActiveModel {
            network_id: Set(rede.id),
            interface_name: Set("wg0".to_owned()),
            listen_port: Set(51820),
            public_endpoint: Set(None),
            public_key: Set("chave".to_owned()),
            private_key_encrypted: Set("cifrada".to_owned()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("servidor vpn");
        let dispositivo = devices::ActiveModel {
            name: Set("filial".to_owned()),
            r#type: Set("router".to_owned()),
            status: Set("online".to_owned()),
            ip_address: Set(Some("10.8.0.9".to_owned())),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("dispositivo");

        let lista = vec![monta(
            AddressKind::Vpn,
            Some("10.8.0.1".to_owned()),
            &documento_vazio(),
            &NatDetector::none(),
        )];
        let (id, motivo) = suggest_for(&db, &dispositivo, &lista)
            .await
            .expect("sugestão")
            .expect("alguma");
        assert_eq!(id, "vpn");
        assert!(motivo.contains("faixa do túnel"), "{motivo}");
    }

    #[tokio::test]
    async fn a_rota_pelo_tunel_nao_vale_para_equipamento_fora_da_vpn() {
        // A rota mede o caminho de ida deste servidor; uma rota que sai pelo
        // túnel para um aparelho que não é da VPN é artefato de configuração,
        // não prova de que ele atravessa o túnel. A dedução decide.
        let db = banco().await;
        let dispositivo = devices::ActiveModel {
            name: Set("remoto".to_owned()),
            r#type: Set("router".to_owned()),
            status: Set("online".to_owned()),
            ip_address: Set(Some("192.0.2.9".to_owned())),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("dispositivo");

        let Some(saida) = hints::local_address_toward("192.0.2.9".parse().unwrap()) else {
            // Máquina sem rota padrão: não há o que exercitar.
            return;
        };

        // O endereço do túnel carrega exatamente o valor que a rota devolve:
        // sem o filtro, a sugestão seria "vpn" só porque os valores bateram.
        let lista = vec![
            monta(
                AddressKind::Lan,
                None,
                &documento_vazio(),
                &NatDetector::none(),
            ),
            monta(
                AddressKind::Vpn,
                Some(saida.to_string()),
                &documento_vazio(),
                &NatDetector::none(),
            ),
            monta(
                AddressKind::Public,
                Some("casa.ddns.net".to_owned()),
                &documento_vazio(),
                &NatDetector::none(),
            ),
        ];
        let (id, _) = suggest_for(&db, &dispositivo, &lista)
            .await
            .expect("sugestão")
            .expect("alguma");
        assert_eq!(
            id, "public",
            "IP público é acesso remoto — a rota pelo túnel não pode vencer"
        );
    }

    #[tokio::test]
    async fn a_rota_pelo_tunel_continua_valendo_para_equipamento_da_vpn() {
        // O filtro não pode quebrar o caso que a rota resolve de verdade: o
        // equipamento dentro da faixa do túnel.
        let db = banco().await;
        let rede = networks::ActiveModel {
            name: Set("VPN".to_owned()),
            cidr: Set("10.8.0.0/24".to_owned()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("rede");
        vpn_servers::ActiveModel {
            network_id: Set(rede.id),
            interface_name: Set("wg0".to_owned()),
            listen_port: Set(51820),
            public_endpoint: Set(None),
            public_key: Set("chave".to_owned()),
            private_key_encrypted: Set("cifrada".to_owned()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("servidor vpn");
        let dispositivo = devices::ActiveModel {
            name: Set("filial".to_owned()),
            r#type: Set("router".to_owned()),
            status: Set("online".to_owned()),
            ip_address: Set(Some("10.8.0.9".to_owned())),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("dispositivo");

        let Some(saida) = hints::local_address_toward("10.8.0.9".parse().unwrap()) else {
            return;
        };

        let lista = vec![
            monta(
                AddressKind::Lan,
                None,
                &documento_vazio(),
                &NatDetector::none(),
            ),
            monta(
                AddressKind::Vpn,
                Some(saida.to_string()),
                &documento_vazio(),
                &NatDetector::none(),
            ),
        ];
        let (id, motivo) = suggest_for(&db, &dispositivo, &lista)
            .await
            .expect("sugestão")
            .expect("alguma");
        assert_eq!(id, "vpn");
        assert!(
            motivo.contains("alcança o equipamento por"),
            "a rota devia decidir, não a dedução: {motivo}"
        );
    }

    #[tokio::test]
    async fn a_correcao_que_virou_copia_do_detectado_e_esquecida() {
        // Mantê-la seria guardar uma bomba-relógio: na próxima mudança do
        // endpoint da VPN ela venceria em silêncio, e o syslog passaria a
        // apontar para um endereço que os peers já não usam.
        let db = banco().await;
        let mut documento = documento_vazio();
        documento
            .overrides
            .insert("public".to_owned(), "casa.ddns.net".to_owned());
        save(&db, documento).await.expect("gravar");

        assert!(!forget_override_if(&db, "public", "outro.ddns.net")
            .await
            .expect("verificar"));
        assert!(stored(&db)
            .await
            .expect("ler")
            .overrides
            .contains_key("public"));

        assert!(forget_override_if(&db, "public", " casa.ddns.net ")
            .await
            .expect("verificar"));
        assert!(!stored(&db)
            .await
            .expect("ler")
            .overrides
            .contains_key("public"));
    }

    #[tokio::test]
    async fn sem_nenhum_endereco_a_sugestao_e_ausencia_e_nao_um_chute() {
        let db = banco().await;
        let dispositivo = devices::ActiveModel {
            name: Set("rt".to_owned()),
            r#type: Set("router".to_owned()),
            status: Set("online".to_owned()),
            ip_address: Set(None),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("dispositivo");

        let lista = vec![monta(
            AddressKind::Lan,
            None,
            &documento_vazio(),
            &NatDetector::none(),
        )];
        assert!(suggest_for(&db, &dispositivo, &lista)
            .await
            .expect("sugestão")
            .is_none());
    }
}
