//! Guarda da convenção §5.1: **todo** struct que atravessa a fronteira HTTP
//! leva `#[serde(rename_all = "camelCase")]`.
//!
//! Por que um teste que lê o código-fonte em vez de um teste de runtime: o
//! esquecimento acontece na declaração de um DTO novo, e não há como enumerar
//! em runtime tipos que ninguém instanciou. Um `grep` estruturado pega o erro
//! no momento em que o DTO nasce — que é quando custa barato — em vez de na
//! tela, quando o Vue lê `undefined` de `perPage`.
//!
//! Escopo: `crates/nucleo/src/{dtos,views}` (o núcleo), os mesmos diretórios no crate de cada
//! área (`crates/servers/src/{dtos,views}`, `crates/network/src/dtos`,
//! `crates/vpn/src/views.rs`,
//! `crates/assistant/src/dtos.rs`), os contratos do núcleo
//! (paginação, áreas, agentes, histórico de métricas) e os DTOs Docker do
//! contrato de fio. Structs de request/response do Loco que
//! o frontend não consome (fixtures, seeds) ficam de fora por não serem
//! contrato.

use std::path::{Path, PathBuf};

const CAMEL_CASE_ATTR: &str = r#"rename_all = "camelCase""#;

/// Arquivos que definem contrato HTTP.
fn arquivos_de_contrato() -> Vec<PathBuf> {
    let raiz = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut arquivos = Vec::new();
    for dir in [
        "crates/nucleo/src/dtos",
        "crates/nucleo/src/views",
        "crates/servers/src/dtos",
        "crates/servers/src/views",
        "crates/network/src/dtos",
    ] {
        colete_rs(&raiz.join(dir), &mut arquivos);
    }
    // Os contratos do núcleo (paginação, áreas, agentes, métricas) moram em
    // `crates/core`; os DTOs Docker, no contrato de fio.
    arquivos.push(raiz.join("crates/core/src/shared/pagination.rs"));
    for contrato in ["policy.rs", "state.rs"] {
        arquivos.push(raiz.join("crates/core/src/areas").join(contrato));
    }
    arquivos.push(raiz.join("crates/core/src/agents/views.rs"));
    // O que cruza a fronteira do acesso ao equipamento e o peer de VPN que a
    // lista de dispositivos embute (Fase 10).
    arquivos.push(raiz.join("crates/core/src/devices/access.rs"));
    arquivos.push(raiz.join("crates/core/src/devices/vpn_peer.rs"));
    arquivos.push(raiz.join("crates/core/src/telemetry/views.rs"));
    arquivos.push(raiz.join("crates/agent-protocol/src/docker/views.rs"));
    // A área VPN serializa num arquivo só.
    arquivos.push(raiz.join("crates/vpn/src/views.rs"));
    // O assistente (Fase 8): os DTOs dele e o gráfico das ferramentas, que
    // mora no núcleo.
    arquivos.push(raiz.join("crates/assistant/src/dtos.rs"));
    arquivos.push(raiz.join("crates/mcp/src/dtos.rs"));
    arquivos.push(raiz.join("crates/core/src/ai/chart.rs"));
    arquivos
}

fn colete_rs(dir: &Path, saida: &mut Vec<PathBuf>) {
    // Diretório que sumiu (movido de crate) falha aqui, em vez de tirar os
    // contratos dele do escopo sem ninguém notar.
    let entradas = std::fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("{} ilegível: {error}", dir.display()));
    for entrada in entradas.flatten() {
        let caminho = entrada.path();
        if caminho.is_dir() {
            colete_rs(&caminho, saida);
        } else if caminho.extension().is_some_and(|e| e == "rs") {
            saida.push(caminho);
        }
    }
}

/// Um struct declarado no fonte, com os atributos que o precedem.
struct StructDeclarado {
    nome: String,
    arquivo: String,
    linha: usize,
    atributos: Vec<String>,
}

/// Varre um arquivo juntando cada `struct` aos atributos imediatamente acima.
///
/// O parser é deliberadamente burro (linha a linha): a convenção só precisa
/// enxergar `#[derive(...)]` e `#[serde(...)]`, que por estilo do projeto ficam
/// coladas na declaração. Um `rustfmt` já garante esse formato.
fn structs_de(caminho: &Path) -> Vec<StructDeclarado> {
    let conteudo = std::fs::read_to_string(caminho).expect("ler arquivo de contrato");
    let arquivo = caminho
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    let mut encontrados = Vec::new();
    let mut atributos: Vec<String> = Vec::new();
    let mut dentro_de_teste = false;

    for (indice, linha_bruta) in conteudo.lines().enumerate() {
        let linha = linha_bruta.trim();

        // Structs auxiliares de `mod tests` não são contrato.
        if linha.starts_with("mod tests") || linha.starts_with("#[cfg(test)]") {
            dentro_de_teste = true;
        }
        if dentro_de_teste {
            continue;
        }

        if linha.starts_with("#[") {
            atributos.push(linha.to_string());
            continue;
        }

        if let Some(resto) = linha
            .strip_prefix("pub struct ")
            .or_else(|| linha.strip_prefix("struct "))
        {
            let nome = resto
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .next()
                .unwrap_or_default()
                .to_string();
            encontrados.push(StructDeclarado {
                nome,
                arquivo: arquivo.clone(),
                linha: indice + 1,
                atributos: std::mem::take(&mut atributos),
            });
            continue;
        }

        // Qualquer outra linha quebra a sequência de atributos.
        if !linha.is_empty() && !linha.starts_with("///") && !linha.starts_with("//") {
            atributos.clear();
        }
    }

    encontrados
}

fn e_serializavel(s: &StructDeclarado) -> bool {
    s.atributos.iter().any(|attr| {
        attr.contains("derive") && (attr.contains("Serialize") || attr.contains("Deserialize"))
    })
}

fn tem_camel_case(s: &StructDeclarado) -> bool {
    s.atributos
        .iter()
        .any(|attr| attr.contains(CAMEL_CASE_ATTR))
}

/// Exceções deliberadas. Qualquer struct acrescentado aqui precisa vir com a
/// justificativa escrita. Hoje não há nenhuma: os DTOs de topologia, que eram
/// a exceção, passaram a camelCase como o frontend já enviava.
const EXCECOES_SNAKE_CASE: &[&str] = &[];

#[test]
fn todo_dto_serializavel_declara_camel_case() {
    let mut faltando = Vec::new();
    let mut inspecionados = 0;

    for arquivo in arquivos_de_contrato() {
        for s in structs_de(&arquivo) {
            if !e_serializavel(&s) || EXCECOES_SNAKE_CASE.contains(&s.nome.as_str()) {
                continue;
            }
            inspecionados += 1;
            if !tem_camel_case(&s) {
                faltando.push(format!("{}:{} — {}", s.arquivo, s.linha, s.nome));
            }
        }
    }

    assert!(
        inspecionados > 0,
        "nenhum DTO foi inspecionado — a varredura quebrou e o teste virou decoração"
    );
    assert!(
        faltando.is_empty(),
        "DTO(s) sem `#[serde(rename_all = \"camelCase\")]` (§5.1). O frontend leria \
         `undefined` nesses campos:\n  {}",
        faltando.join("\n  ")
    );
}

#[test]
fn a_varredura_realmente_detecta_a_ausencia() {
    // Sem este teste, um bug no parser faria o anterior passar sempre.
    // Com o pid: duas suítes ao mesmo tempo não apagam o arquivo uma da outra.
    let temp = std::env::temp_dir().join(format!(
        "netmonitor_convencao_camel_case_{}.rs",
        std::process::id()
    ));
    std::fs::write(
        &temp,
        "#[derive(Serialize)]\npub struct Esquecido {\n    pub per_page: u64,\n}\n",
    )
    .unwrap();

    let structs = structs_de(&temp);
    std::fs::remove_file(&temp).ok();

    assert_eq!(structs.len(), 1);
    assert_eq!(structs[0].nome, "Esquecido");
    assert!(e_serializavel(&structs[0]));
    assert!(!tem_camel_case(&structs[0]));
}
