//! Lista de endereços por onde os equipamentos alcançam este servidor.
//!
//! Controller extrai, valida, delega e serializa: o conceito, a detecção e a
//! validação vivem em [`crate::services::server_addresses`].

use axum::http::HeaderMap;
use loco_rs::prelude::*;

use crate::{
    controllers::auth_guard::require_admin,
    dtos::server_addresses::{
        SaveServerAddressesInput, ServerAddressEntry, ServerAddressesResponse,
    },
    services::{
        agents::install_address,
        audit::record_setting,
        server_addresses::{self, CustomAddress, ServerAddress, StoredAddresses},
        shared::errors::AppResult,
    },
};

/// `GET /api/server-addresses` — a lista resolvida.
async fn index(State(ctx): State<AppContext>) -> AppResult<Response> {
    let lista = server_addresses::list(&ctx.db, &server_addresses::nat_detector(&ctx)).await?;
    let documento = server_addresses::stored(&ctx.db).await?;
    let ports = install_address::ports(&ctx);
    Ok(format::json(ServerAddressesResponse {
        data: lista
            .into_iter()
            .map(|endereco| serializa(endereco, ports))
            .collect(),
        preferred_id: documento.preferred_id,
        domain_https: documento.domain_https,
    })?)
}

/// `PUT /api/server-addresses` — grava o documento. Só o administrador: o
/// endereço vai para os comandos que agentes, túneis e equipamentos obedecem.
async fn save(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Json(entrada): Json<SaveServerAddressesInput>,
) -> AppResult<Response> {
    require_admin(
        &ctx,
        &headers,
        "Só o administrador altera os endereços deste servidor.",
    )
    .await?;
    let antes = server_addresses::stored(&ctx.db).await?;
    server_addresses::save(
        &ctx.db,
        StoredAddresses {
            overrides: entrada.overrides,
            custom: entrada
                .custom
                .into_iter()
                .map(|item| CustomAddress {
                    id: item.id,
                    label: item.label,
                    value: item.value,
                })
                .collect(),
            preferred_id: entrada
                .preferred_id
                .map(|id| id.trim().to_owned())
                .filter(|id| !id.is_empty()),
            domain_https: entrada.domain_https,
        },
    )
    .await?;
    let depois = server_addresses::stored(&ctx.db).await?;
    record_setting(
        &ctx.db,
        &headers,
        "Endereços do servidor",
        "Endereços deste servidor alterados",
        &antes,
        &depois,
    )
    .await;

    // Devolve a lista já resolvida: a tela precisa dos ids que o servidor
    // sorteou para os itens novos, e de um segundo `GET` a menos.
    index(State(ctx)).await
}

fn serializa(endereco: ServerAddress, ports: (u16, u16)) -> ServerAddressEntry {
    let url = install_address::server_url_for(&endereco, ports);
    ServerAddressEntry {
        url,
        id: endereco.id,
        kind: endereco.kind.id().to_owned(),
        label: endereco.label,
        description: endereco.description,
        value: endereco.value,
        detected: endereco.detected,
        overridden: endereco.overridden,
        source: endereco.source,
        https: endereco.https,
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/server-addresses")
        .add("/", get(index).put(save))
}
