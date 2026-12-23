//! O endereço de um dispositivo que é peer da VPN.
//!
//! Para ele, `devices.ip_address` não é só cadastro: é o endereço que o
//! WireGuard aceita daquele peer (`AllowedIPs`). Trocado por um de fora da
//! faixa, o dispositivo perde o túnel na aplicação seguinte do arquivo.

use std::{collections::HashMap, net::Ipv4Addr};

use netmonitor_core::shared::{
    cidr::parse_vpn_cidr,
    errors::{AppError, AppResult},
};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter, QuerySelect, QueryTrait,
};

use crate::models::_entities::{devices, networks, vpn_peers, vpn_servers};

/// O dispositivo chega por um túnel da VPN?
///
/// # Errors
///
/// Erro do banco.
pub async fn is_vpn_peer<C: ConnectionTrait>(db: &C, device_id: i64) -> AppResult<bool> {
    Ok(vpn_peers::Entity::find()
        .filter(vpn_peers::Column::DeviceId.eq(device_id))
        .count(db)
        .await?
        > 0)
}

/// A faixa de cada servidor VPN, para a tela saber se o IP do cadastro é o do
/// túnel.
///
/// # Errors
///
/// Erro do banco.
pub async fn server_ranges<C: ConnectionTrait>(db: &C) -> AppResult<HashMap<i64, String>> {
    let servers = vpn_servers::Entity::find().all(db).await?;
    let cidrs: HashMap<i64, String> = networks::Entity::find()
        .filter(networks::Column::Id.is_in(servers.iter().map(|server| server.network_id)))
        .all(db)
        .await?
        .into_iter()
        .map(|network| (network.id, network.cidr))
        .collect();
    Ok(servers
        .into_iter()
        .filter_map(|server| Some((server.id, cidrs.get(&server.network_id)?.clone())))
        .collect())
}

/// Recusa um endereço **novo** que tiraria o dispositivo do túnel dele. Quem
/// não é peer da VPN passa direto; quem ficou com um IP de fora pode voltar
/// para dentro da faixa por aqui.
///
/// # Errors
///
/// 422 para endereço ausente, fora da faixa ou reservado; 409 quando já é de
/// outro peer; erro do banco.
pub async fn ensure_new_address_fits<C: ConnectionTrait>(
    db: &C,
    device_id: i64,
    ip: Option<&str>,
) -> AppResult<()> {
    let Some(peer) = vpn_peers::Entity::find()
        .filter(vpn_peers::Column::DeviceId.eq(device_id))
        .one(db)
        .await?
    else {
        return Ok(());
    };
    let Some(server) = vpn_servers::Entity::find_by_id(peer.vpn_server_id)
        .one(db)
        .await?
    else {
        return Ok(());
    };
    let Some(network) = networks::Entity::find_by_id(server.network_id)
        .one(db)
        .await?
    else {
        return Ok(());
    };

    let Some(ip) = ip else {
        return Err(AppError::validation(
            "Este dispositivo está na VPN e precisa do IP dele no túnel. Para tirá-lo da VPN, \
             revogue o acesso em VPN › Dispositivos.",
        ));
    };
    let range = parse_vpn_cidr(&network.cidr)?;
    let address = ip.parse::<Ipv4Addr>().ok().filter(|address| {
        range.contains(*address)
            && *address != range.network_address
            && *address != range.broadcast_address
    });
    let Some(address) = address else {
        return Err(AppError::validation(format!(
            "Este dispositivo está na VPN: o IP precisa ficar na faixa {}. Com {ip} ele perderia \
             o túnel.",
            network.cidr
        )));
    };
    if address == range.first_usable_address() {
        return Err(AppError::validation(format!(
            "O IP {ip} é o desta central na VPN. Escolha outro da faixa {}.",
            network.cidr
        )));
    }

    let owner = devices::Entity::find()
        .filter(devices::Column::IpAddress.eq(ip))
        .filter(devices::Column::Id.ne(device_id))
        .filter(
            devices::Column::Id.in_subquery(
                vpn_peers::Entity::find()
                    .select_only()
                    .column(vpn_peers::Column::DeviceId)
                    .into_query(),
            ),
        )
        .one(db)
        .await?;
    match owner {
        Some(owner) => Err(AppError::conflict(format!(
            "O IP {ip} já é do dispositivo VPN '{}'",
            owner.name
        ))),
        None => Ok(()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::test_schema::{MigratorTrait, TestMigrator as Migrator};
    use axum::http::StatusCode;
    use sea_orm::{ActiveModelTrait, DatabaseConnection, Set};

    pub(crate) async fn banco() -> DatabaseConnection {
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

    pub(crate) async fn dispositivo(db: &DatabaseConnection, nome: &str, ip: &str) -> i64 {
        devices::ActiveModel {
            name: Set(nome.to_owned()),
            r#type: Set("router".to_owned()),
            status: Set("unknown".to_owned()),
            ip_address: Set(Some(ip.to_owned())),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("dispositivo")
        .id
    }

    pub(crate) async fn servidor(db: &DatabaseConnection) -> i64 {
        let rede = networks::ActiveModel {
            name: Set("VPN".to_owned()),
            cidr: Set("10.8.0.0/24".to_owned()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("rede");
        vpn_servers::ActiveModel {
            network_id: Set(rede.id),
            interface_name: Set("wg0".to_owned()),
            listen_port: Set(51_820),
            public_key: Set("chave".to_owned()),
            private_key_encrypted: Set("cifrada".to_owned()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("servidor")
        .id
    }

    pub(crate) async fn vincula(db: &DatabaseConnection, server_id: i64, device_id: i64) {
        vpn_peers::ActiveModel {
            vpn_server_id: Set(server_id),
            device_id: Set(device_id),
            public_key: Set(format!("PUB-{device_id}")),
            device_profile: Set("mikrotik".to_owned()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("peer");
    }

    #[tokio::test]
    async fn o_ip_novo_de_um_peer_precisa_caber_no_tunel() {
        let db = banco().await;
        let server_id = servidor(&db).await;
        // O cadastro já está fora da faixa: a volta para dentro tem de passar.
        let id = dispositivo(&db, "Filial", "192.168.1.50").await;
        let outro = dispositivo(&db, "Matriz", "10.8.0.9").await;
        vincula(&db, server_id, id).await;
        vincula(&db, server_id, outro).await;

        assert!(ensure_new_address_fits(&db, id, Some("10.8.0.5"))
            .await
            .is_ok());
        for recusado in [
            None,
            Some("192.168.1.51"),
            Some("fd00::5"),
            Some("10.8.0.0"),
            Some("10.8.0.255"),
            Some("10.8.0.1"),
        ] {
            let erro = ensure_new_address_fits(&db, id, recusado)
                .await
                .expect_err("tiraria o dispositivo do túnel");
            assert_eq!(
                erro.status(),
                StatusCode::UNPROCESSABLE_ENTITY,
                "{recusado:?}"
            );
        }
        let ocupado = ensure_new_address_fits(&db, id, Some("10.8.0.9"))
            .await
            .expect_err("é de outro peer");
        assert_eq!(ocupado.status(), StatusCode::CONFLICT);
        assert!(ocupado.to_string().contains("Matriz"));
    }

    #[tokio::test]
    async fn quem_nao_e_peer_muda_de_ip_a_vontade() {
        let db = banco().await;
        let id = dispositivo(&db, "Switch", "192.168.1.2").await;
        assert!(ensure_new_address_fits(&db, id, None).await.is_ok());
        assert!(ensure_new_address_fits(&db, id, Some("172.16.0.9"))
            .await
            .is_ok());
    }
}
