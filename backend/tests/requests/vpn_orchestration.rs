//! Requisições do domínio VPN WireGuard (Fase 8).
//!
//! Os testes escrevem o `wg0.conf` num diretório temporário: `WG_CONFIG_DIR` é
//! apontado para o `temp_dir` do processo antes de qualquer chamada, senão o
//! serviço tentaria gravar em `/config`.

use backend::app::App;

use netmonitor_core::alerts::fields::vpn_status_transition::DISCONNECTED;
use netmonitor_core::models::{_entities::alert_events, vpn_peers, vpn_servers};

use loco_rs::testing::prelude::*;
use netmonitor_vpn::{
    alerts::watcher, config_writer::FileConfigSink, key_generator, peer_access, secret_store,
    server_service,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serial_test::serial;

use super::prepare_data;

fn json_of(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("resposta JSON")
}

/// Isola a escrita do `wg0.conf` e devolve o diretório usado.
fn isolar_volume_wireguard(nome: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("wg-{nome}-{}", std::process::id()));
    std::env::set_var("WG_CONFIG_DIR", &dir);
    dir
}

#[tokio::test]
#[serial]
async fn o_painel_reporta_a_vpn_nao_configurada_antes_do_primeiro_put() {
    let _dir = isolar_volume_wireguard("painel");
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);

        let painel = json_of(&request.get("/api/vpn/server").await.text());
        assert_eq!(painel["configured"], false);
        assert!(painel["server"].is_null());
        assert_eq!(painel["peersTotal"], 0);
        assert_eq!(painel["persistentKeepalive"], 25);
        // Os cinco cards do wizard vêm mesmo sem servidor: é o que a tela
        // precisa para desenhar a escolha de perfil.
        assert_eq!(painel["profiles"].as_array().unwrap().len(), 5);

        // Sem servidor não há IP a sugerir — 400 com mensagem, não 500.
        let sem_servidor = request.get("/api/vpn/peers/next-ip").await;
        assert_eq!(sem_servidor.status_code(), 400);
        assert!(json_of(&sem_servidor.text())["message"]
            .as_str()
            .unwrap()
            .contains("ainda não foi configurado"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn configurar_o_servidor_gera_chaves_e_escreve_o_wg0_conf() {
    let dir = isolar_volume_wireguard("servidor");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);

        let salvo = request
            .put("/api/vpn/server")
            .json(&serde_json::json!({
                "cidr": "10.9.0.0/24",
                "listenPort": 51821,
                "publicEndpoint": "vpn.exemplo.com.br",
                "mtu": 1380
            }))
            .await;
        assert_eq!(salvo.status_code(), 200);
        let corpo = json_of(&salvo.text());
        assert_eq!(corpo["cidr"], "10.9.0.0/24");
        assert_eq!(corpo["serverAddress"], "10.9.0.1");
        assert_eq!(corpo["server"]["listenPort"], 51_821);
        assert_eq!(corpo["server"]["mtu"], 1_380);
        assert!(corpo["message"].as_str().unwrap().contains("sem derrubar"));

        // A chave pública é uma chave WireGuard de verdade, e a privada não sai.
        let public_key = corpo["server"]["publicKey"].as_str().unwrap();
        assert!(key_generator::is_valid_key(public_key));
        assert!(!salvo.text().contains("privateKey"));

        // A privada foi cifrada em repouso e decifra de volta.
        let servidor = vpn_servers::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let private_key = servidor.private_key().expect("chave decifra");
        assert_ne!(private_key, servidor.private_key_encrypted);
        assert_eq!(
            key_generator::derive_public_key(&private_key).unwrap(),
            public_key
        );
    })
    .await;

    // O arquivo foi escrito no volume, com a chave privada dentro.
    let conf = std::fs::read_to_string(dir.join("wg0.conf")).expect("wg0.conf escrito");
    assert!(conf.contains("[Interface]"));
    assert!(conf.contains("Address = 10.9.0.1/24"));
    assert!(conf.contains("ListenPort = 51821"));
    assert!(conf.contains("MTU = 1380"));
    // Isolamento entre peers é o padrão (matriz #36).
    assert!(conf.contains("-o wg0 -j DROP"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[serial]
async fn cidr_invalido_e_recusado_antes_de_qualquer_escrita() {
    let _dir = isolar_volume_wireguard("cidr");
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);

        let recusado = request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "cidr": "10.8.0.0/99" }))
            .await;
        assert_eq!(recusado.status_code(), 422);
        assert!(json_of(&recusado.text())["message"]
            .as_str()
            .unwrap()
            .contains("CIDR inválido"));
        // Nada foi criado.
        assert!(vpn_servers::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn o_wizard_cria_o_peer_com_device_monitores_e_artefato() {
    let dir = isolar_volume_wireguard("peer");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({
                "cidr": "10.8.0.0/24", "publicEndpoint": "vpn.exemplo.com.br"
            }))
            .await;

        // O primeiro IP livre pula o endereço do servidor.
        let sugestao = json_of(&request.get("/api/vpn/peers/next-ip").await.text());
        assert_eq!(sugestao["ipAddress"], "10.8.0.2");
        assert_eq!(sugestao["cidr"], "10.8.0.0/24");

        let criado = request
            .post("/api/vpn/peers")
            .json(&serde_json::json!({
                "name": "Filial 01", "profile": "mikrotik", "snmpEnabled": true
            }))
            .await;
        assert_eq!(criado.status_code(), 201);
        let corpo = json_of(&criado.text());
        let peer_id = corpo["peer"]["id"].as_i64().unwrap();

        assert_eq!(corpo["peer"]["deviceProfile"], "mikrotik");
        assert_eq!(corpo["peer"]["connectionStatus"], "awaiting");
        assert_eq!(corpo["peer"]["persistentKeepalive"], 25);
        // O dispositivo nasceu como roteador, no IP alocado.
        assert_eq!(corpo["device"]["ipAddress"], "10.8.0.2");
        assert_eq!(corpo["device"]["type"], "router");
        assert_eq!(corpo["device"]["snmpEnabled"], true);

        // O artefato traz a chave privada **uma vez** e o resumo sem ela.
        let artefato = &corpo["artifact"];
        assert_eq!(artefato["profile"], "mikrotik");
        assert_eq!(artefato["delivery"], "copy");
        assert!(artefato["qrSvg"].is_null(), "MikroTik não usa QR Code");
        assert!(!artefato["content"]
            .as_str()
            .unwrap()
            .contains("INDISPONIVEL"));
        assert!(!serde_json::to_string(&artefato["summary"])
            .unwrap()
            .contains("private-key"));

        // Ping e SNMP foram provisionados para o dispositivo.
        let monitores = json_of(&request.get("/api/monitors").await.text());
        let nomes: Vec<String> = monitores
            .as_array()
            .unwrap()
            .iter()
            .map(|monitor| monitor["name"].as_str().unwrap_or_default().to_string())
            .collect();
        assert!(nomes.contains(&"Ping Filial 01".to_string()));
        assert!(nomes.contains(&"SNMP Filial 01".to_string()));

        // Matriz #33: a criação guarda a chave no cofre, a primeira leitura a
        // consome e a segunda já vem com o placeholder.
        let primeira = json_of(
            &request
                .get(&format!("/api/vpn/peers/{peer_id}/config"))
                .await
                .text(),
        );
        assert!(!primeira["content"]
            .as_str()
            .unwrap()
            .contains("CHAVE-PRIVADA-INDISPONIVEL"));

        let segunda = json_of(
            &request
                .get(&format!("/api/vpn/peers/{peer_id}/config"))
                .await
                .text(),
        );
        assert!(segunda["content"]
            .as_str()
            .unwrap()
            .contains("CHAVE-PRIVADA-INDISPONIVEL"));
        // E o script avisa o operador em vez de falhar no equipamento.
        assert!(segunda["content"].as_str().unwrap().contains("ATENCAO"));

        // A chave pré-compartilhada nunca aparece na listagem.
        let listagem = request.get("/api/vpn/peers").await;
        assert_eq!(listagem.status_code(), 200);
        let peers = json_of(&listagem.text());
        assert_eq!(peers.as_array().unwrap().len(), 1);
        assert!(!listagem.text().contains("presharedKey"));
        assert_eq!(peers[0]["needsFirewallHint"], false);
        assert_eq!(peers[0]["device"]["name"], "Filial 01");
        // O `device` de dentro do peer **não** carrega o peer de volta: seria a
        // mesma informação duas vezes em profundidades diferentes, e o
        // `VpnPeerDeviceView` dos bindings nunca declarou este campo.
        assert!(
            peers[0]["device"].get("vpnPeer").is_none(),
            "o vínculo voltou aninhado dentro dele mesmo"
        );

        // E o caminho inverso funciona: o dispositivo sabe do próprio túnel, que
        // é o que liga a aba VPN da tela de detalhe.
        let device_id = corpo["device"]["id"].as_i64().unwrap();
        let dispositivo = json_of(
            &request
                .get(&format!("/api/devices/{device_id}"))
                .await
                .text(),
        );
        assert_eq!(dispositivo["vpnPeer"]["id"], peer_id);
        assert_eq!(dispositivo["vpnPeer"]["deviceProfile"], "mikrotik");
        assert_eq!(dispositivo["vpnPeer"]["connectionStatus"], "awaiting");
        assert!(dispositivo["vpnPeer"]["publicKey"].is_string());
        assert!(
            !request
                .get(&format!("/api/devices/{device_id}"))
                .await
                .text()
                .contains("presharedKey"),
            "a chave pré-compartilhada não pode vazar pelo dispositivo"
        );

        // Dispositivo sem túnel continua com o campo nulo — a aba VPN da tela
        // depende disso para não aparecer onde não faz sentido.
        let avulso = request
            .post("/api/devices")
            .json(&serde_json::json!({ "name": "sem tunel", "type": "server" }))
            .await;
        assert!(json_of(&avulso.text())["vpnPeer"].is_null());

        // E a listagem traz o vínculo junto, sem uma consulta por linha.
        let lista = json_of(&request.get("/api/devices").await.text());
        let na_lista = lista
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"].as_i64() == Some(device_id))
            .expect("o dispositivo do peer está na lista");
        assert_eq!(na_lista["vpnPeer"]["id"], peer_id);

        let psk = vpn_peers::Entity::find_by_id(peer_id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert!(psk.preshared_key().unwrap().is_some(), "a PSK foi gerada");
    })
    .await;

    // O peer entrou no `wg0.conf` com `/32`.
    let conf = std::fs::read_to_string(dir.join("wg0.conf")).expect("wg0.conf");
    assert!(conf.contains("# Filial 01"));
    assert!(conf.contains("AllowedIPs = 10.8.0.2/32"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[serial]
async fn rotacionar_entrega_chave_nova_e_qrcode_so_no_perfil_movel() {
    let dir = isolar_volume_wireguard("rotacao");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        secret_store::client_key_store().clear();
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;

        let criado = json_of(
            &request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({ "name": "Celular", "profile": "mobile" }))
                .await
                .text(),
        );
        let peer_id = criado["peer"]["id"].as_i64().unwrap();
        let chave_original = criado["peer"]["publicKey"].as_str().unwrap().to_string();
        // Perfil móvel já vem com o QR Code renderizado na mesma resposta.
        assert!(criado["artifact"]["qrSvg"]
            .as_str()
            .unwrap()
            .contains("<svg"));

        // A criação guarda a chave no cofre sem consumi-la: a primeira leitura
        // ainda entrega o QR Code de verdade.
        let primeira = request
            .get(&format!("/api/vpn/peers/{peer_id}/qrcode"))
            .await;
        assert_eq!(primeira.status_code(), 200);
        assert!(json_of(&primeira.text())["svg"]
            .as_str()
            .unwrap()
            .contains("<svg"));

        // Consumida a chave, o QR Code vira 409 (matriz #34).
        let conflito = request
            .get(&format!("/api/vpn/peers/{peer_id}/qrcode"))
            .await;
        assert_eq!(conflito.status_code(), 409);
        assert!(json_of(&conflito.text())["message"]
            .as_str()
            .unwrap()
            .contains("Rotacione as chaves"));

        let rotacionado = json_of(
            &request
                .post(&format!("/api/vpn/peers/{peer_id}/rotate"))
                .await
                .text(),
        );
        let chave_nova = rotacionado["peer"]["publicKey"].as_str().unwrap();
        assert_ne!(
            chave_nova, chave_original,
            "a chave anterior foi invalidada"
        );
        assert!(rotacionado["artifact"]["qrSvg"]
            .as_str()
            .unwrap()
            .contains("<svg"));

        // Rotacionar repõe a chave no cofre: o QR Code volta a ser entregue.
        let qr = request
            .get(&format!("/api/vpn/peers/{peer_id}/qrcode"))
            .await;
        assert_eq!(qr.status_code(), 200);
        assert_eq!(json_of(&qr.text())["profile"], "mobile");
        // E só uma vez, de novo.
        assert_eq!(
            request
                .get(&format!("/api/vpn/peers/{peer_id}/qrcode"))
                .await
                .status_code(),
            409
        );
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[serial]
async fn revogar_libera_o_ip_e_tira_o_peer_do_wg0_conf() {
    let dir = isolar_volume_wireguard("revogacao");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;

        let criado = json_of(
            &request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({ "name": "Filial 01", "profile": "linux" }))
                .await
                .text(),
        );
        let peer_id = criado["peer"]["id"].as_i64().unwrap();
        assert_eq!(criado["device"]["ipAddress"], "10.8.0.2");

        // Segundo peer pega o IP seguinte.
        let segundo = json_of(
            &request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({ "name": "Filial 02", "profile": "linux" }))
                .await
                .text(),
        );
        assert_eq!(segundo["device"]["ipAddress"], "10.8.0.3");

        // O túnel estava em alerta: as telas abertas precisam saber que fechou.
        let alerta = alert_events::ActiveModel {
            device_id: Set(criado["device"]["id"].as_i64()),
            scope_key: Set(Some(format!("vpn_peer:{peer_id}"))),
            status: Set("active".into()),
            severity: Set("critical".into()),
            started_at: Set(chrono::Utc::now().into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let mut avisos = netmonitor_core::events::EventBus::from_context(&ctx)
            .unwrap()
            .subscribe();

        let revogado = request.delete(&format!("/api/vpn/peers/{peer_id}")).await;
        let fechado = std::iter::from_fn(|| avisos.try_recv().ok())
            .find(|aviso| aviso.event_type == "alert:resolved")
            .expect("alert:resolved do alerta do túnel");
        assert_eq!(fechado.payload["id"], alerta.id);
        assert_eq!(revogado.status_code(), 200);
        assert!(json_of(&revogado.text())["message"]
            .as_str()
            .unwrap()
            .contains("cortado imediatamente"));

        // Matriz #41: o IP volta a ficar livre porque o device foi removido.
        assert_eq!(
            json_of(&request.get("/api/vpn/peers/next-ip").await.text())["ipAddress"],
            "10.8.0.2"
        );
        assert!(vpn_peers::Entity::find_by_id(peer_id)
            .one(&ctx.db)
            .await
            .unwrap()
            .is_none());
    })
    .await;

    let conf = std::fs::read_to_string(dir.join("wg0.conf")).expect("wg0.conf");
    assert!(!conf.contains("# Filial 01"), "o revogado saiu do arquivo");
    assert!(conf.contains("# Filial 02"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[serial]
async fn renomear_acompanha_os_monitores_gerados_e_nao_os_editados_a_mao() {
    let dir = isolar_volume_wireguard("rename");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;

        let criado = json_of(
            &request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({
                    "name": "Filial 01", "profile": "linux", "snmpEnabled": true
                }))
                .await
                .text(),
        );
        let peer_id = criado["peer"]["id"].as_i64().unwrap();

        // Um monitor renomeado à mão não pode ser arrastado pelo rename.
        let monitores = json_of(&request.get("/api/monitors").await.text());
        let snmp_id = monitores
            .as_array()
            .unwrap()
            .iter()
            .find(|monitor| monitor["name"] == "SNMP Filial 01")
            .expect("monitor SNMP provisionado")["id"]
            .as_i64()
            .unwrap();
        request
            .put(&format!("/api/monitors/{snmp_id}"))
            .json(&serde_json::json!({ "name": "SNMP do uplink", "type": "snmp" }))
            .await;

        let renomeado = request
            .patch(&format!("/api/vpn/peers/{peer_id}"))
            .json(&serde_json::json!({ "name": "Filial Centro" }))
            .await;
        assert_eq!(renomeado.status_code(), 200);
        assert_eq!(
            json_of(&renomeado.text())["device"]["name"],
            "Filial Centro"
        );

        let nomes: Vec<String> = json_of(&request.get("/api/monitors").await.text())
            .as_array()
            .unwrap()
            .iter()
            .map(|monitor| monitor["name"].as_str().unwrap_or_default().to_string())
            .collect();
        assert!(nomes.contains(&"Ping Filial Centro".to_string()));
        assert!(nomes.contains(&"SNMP do uplink".to_string()), "{nomes:?}");

        // Nome vazio é recusado.
        assert_eq!(
            request
                .patch(&format!("/api/vpn/peers/{peer_id}"))
                .json(&serde_json::json!({ "name": "   " }))
                .await
                .status_code(),
            400
        );
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[serial]
async fn as_dicas_de_firewall_saem_no_dialeto_do_equipamento() {
    let dir = isolar_volume_wireguard("hints");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;

        let criado = json_of(
            &request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({ "name": "Roteador", "profile": "openwrt" }))
                .await
                .text(),
        );
        let peer_id = criado["peer"]["id"].as_i64().unwrap();

        let hints = json_of(
            &request
                .post(&format!("/api/vpn/peers/{peer_id}/firewall-hints"))
                .await
                .text(),
        );
        assert_eq!(hints["profile"], "openwrt");
        assert_eq!(hints["label"], "OpenWrt");
        // Zona com nome fixo: repetir as regras não duplica a zona.
        assert!(hints["content"]
            .as_str()
            .unwrap()
            .contains("uci set firewall.vpn_netmonitor=zone"));

        // O OpenWrt entrega as duas variantes de gerenciador de pacotes.
        let variantes = criado["artifact"]["variants"].as_array().unwrap();
        assert_eq!(variantes.len(), 2);
        assert_eq!(variantes[0]["id"], "opkg");
        assert_eq!(variantes[1]["id"], "apk");
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[serial]
async fn perfil_desconhecido_e_ip_fora_da_faixa_sao_recusados() {
    let dir = isolar_volume_wireguard("validacao");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;

        let perfil = request
            .post("/api/vpn/peers")
            .json(&serde_json::json!({ "name": "X", "profile": "cisco" }))
            .await;
        assert_eq!(perfil.status_code(), 400);
        assert!(json_of(&perfil.text())["message"]
            .as_str()
            .unwrap()
            .contains("não suportado"));

        // Sem nome ou sem perfil: 400 com a mensagem do wizard.
        assert_eq!(
            request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({ "profile": "linux" }))
                .await
                .status_code(),
            400
        );

        let fora = request
            .post("/api/vpn/peers")
            .json(&serde_json::json!({
                "name": "X", "profile": "linux", "ipAddress": "192.168.0.5"
            }))
            .await;
        assert_eq!(fora.status_code(), 400);
        assert!(json_of(&fora.text())["message"]
            .as_str()
            .unwrap()
            .contains("não pertence à faixa"));

        // O endereço do servidor é reservado.
        let reservado = request
            .post("/api/vpn/peers")
            .json(&serde_json::json!({
                "name": "X", "profile": "linux", "ipAddress": "10.8.0.1"
            }))
            .await;
        assert_eq!(reservado.status_code(), 400);
        assert!(json_of(&reservado.text())["message"]
            .as_str()
            .unwrap()
            .contains("reservado para o servidor"));
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[serial]
async fn nome_de_peer_com_controle_e_rejeitado_na_criacao_e_no_rename() {
    let dir = isolar_volume_wireguard("nome-malicioso");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;

        for nome in ["filial\n01", "filial\r01", "filial\t01", "filial\x0001"] {
            let recusado = request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({ "name": nome, "profile": "linux" }))
                .await;
            assert_eq!(
                recusado.status_code(),
                422,
                "nome com controle deve ser rejeitado: {nome:?}"
            );
            assert!(json_of(&recusado.text())["message"]
                .as_str()
                .unwrap()
                .contains("caracteres de controle"));
        }

        let criado = json_of(
            &request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({ "name": "Filial 01", "profile": "linux" }))
                .await
                .text(),
        );
        let peer_id = criado["peer"]["id"].as_i64().unwrap();

        let renomeado = request
            .patch(&format!("/api/vpn/peers/{peer_id}"))
            .json(&serde_json::json!({ "name": "Filial\nCentro" }))
            .await;
        assert_eq!(renomeado.status_code(), 422);
        assert!(json_of(&renomeado.text())["message"]
            .as_str()
            .unwrap()
            .contains("caracteres de controle"));
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[serial]
async fn configuracao_do_servidor_vpn_valida_porta_mtu_dns_e_endpoint() {
    let dir = isolar_volume_wireguard("valida-servidor");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);

        // Porta inválida
        let porta_invalida = request
            .put("/api/vpn/server")
            .json(&serde_json::json!({
                "cidr": "10.8.0.0/24",
                "listenPort": 70000,
            }))
            .await;
        assert_eq!(porta_invalida.status_code(), 422);

        // MTU inválido
        let mtu_invalido = request
            .put("/api/vpn/server")
            .json(&serde_json::json!({
                "cidr": "10.8.0.0/24",
                "mtu": 100,
            }))
            .await;
        assert_eq!(mtu_invalido.status_code(), 422);

        // Endpoint com quebra de linha
        let endpoint_invalido = request
            .put("/api/vpn/server")
            .json(&serde_json::json!({
                "cidr": "10.8.0.0/24",
                "publicEndpoint": "vpn.exemplo.com\nmalicioso",
            }))
            .await;
        assert_eq!(endpoint_invalido.status_code(), 422);

        // DNS com IP inválido
        let dns_invalido = request
            .put("/api/vpn/server")
            .json(&serde_json::json!({
                "cidr": "10.8.0.0/24",
                "dnsServers": "1.1.1.1, ip_falso",
            }))
            .await;
        assert_eq!(dns_invalido.status_code(), 422);
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// O dataset `vpn_peer` mora na área e chega ao motor de alertas pelo
/// `CentralServices` registrado pelo ponto de montagem: a queda do túnel vira
/// alerta com o `eventType`, a chave de escopo e a mensagem de sempre.
#[tokio::test]
#[serial]
async fn queda_do_tunel_chega_ao_motor_pelo_dataset_da_area() {
    let dir = isolar_volume_wireguard("alerta");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;
        let criado = json_of(
            &request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({ "name": "Filial 01", "profile": "linux" }))
                .await
                .text(),
        );
        let peer_id = criado["peer"]["id"].as_i64().unwrap();
        // A regra "Túnel VPN caiu" (`vpn_peer_disconnected`) vem no conjunto
        // recomendado da instalação.

        // Estava conectado no ciclo anterior; o último handshake é de 2 h atrás.
        let peer = vpn_peers::Entity::find_by_id(peer_id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let server_id = peer.vpn_server_id;
        let mut active: vpn_peers::ActiveModel = peer.into();
        active.last_connection_status = Set(Some("connected".into()));
        active.last_handshake_at = Set(Some(
            (chrono::Utc::now() - chrono::Duration::hours(2)).into(),
        ));
        active.last_seen_at = Set(None);
        active.update(&ctx.db).await.unwrap();

        assert_eq!(
            watcher::evaluate_server_peers(&ctx, server_id)
                .await
                .unwrap(),
            1
        );

        let eventos = alert_events::Entity::find()
            .filter(alert_events::Column::ScopeKey.eq(format!("vpn_peer:{peer_id}")))
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(eventos.len(), 1);
        assert_eq!(eventos[0].severity, "critical");
        let mensagem = eventos[0].message.clone().unwrap_or_default();
        assert!(
            mensagem.starts_with("Túnel VPN de Filial 01 caiu. Sem sinal há 2h"),
            "{mensagem}"
        );
        let data = eventos[0].data.clone().unwrap();
        assert_eq!(data["eventType"], "vpn_peer_state");
        assert_eq!(data["vpnPeerId"], peer_id);
        assert_eq!(data["vpnServerId"], server_id);
        assert_eq!(data["vpnStatusTransition"], DISCONNECTED);
        assert_eq!(data["vpnPreviousStatus"], "connected");

        let gravado = vpn_peers::Entity::find_by_id(peer_id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            gravado.last_connection_status.as_deref(),
            Some("disconnected")
        );

        // O ciclo seguinte não repete a transição.
        assert_eq!(
            watcher::evaluate_server_peers(&ctx, server_id)
                .await
                .unwrap(),
            0
        );
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[serial]
async fn politica_do_agente_vpn_e_ajustavel_no_visualizador_e_preservada_na_rotacao_e_reemissao() {
    let dir = isolar_volume_wireguard("agent-policy");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);

        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;
        // Mesmo com domínio público cadastrado, agente preso ao túnel VPN deve
        // sugerir o IP do túnel (10.8.0.1) ao reemitir código de instalação.
        request
            .put("/api/server-addresses")
            .json(&serde_json::json!({
                "overrides": { "domain": "https://monitor.exemplo.com.br" },
                "custom": [],
                "preferredId": "domain"
            }))
            .await;

        let criado = json_of(
            &request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({
                    "name": "srv-filial",
                    "profile": "linux",
                    "installAgent": true,
                    "agentPolicy": {
                        "allow": ["read", "lifecycle"],
                        "databaseTargets": ""
                    }
                }))
                .await
                .text(),
        );
        let peer_id = criado["peer"]["id"].as_i64().unwrap();
        assert_eq!(criado["artifact"]["peerId"], peer_id);
        assert_eq!(
            criado["artifact"]["agentInstall"]["policy"]["allow"],
            serde_json::json!(["read", "lifecycle"])
        );
        let conf_original = criado["artifact"]["content"].as_str().unwrap().to_string();
        let enroll_code = criado["artifact"]["agentInstall"]["enrollCode"]
            .as_str()
            .unwrap()
            .to_string();
        let bash_inicial = criado["artifact"]["variants"][0]["content"]
            .as_str()
            .unwrap();
        assert!(bash_inicial.contains("AGENT_ALLOW='read,lifecycle'"));

        // Reestampar no visualizador mantém a chave privada e o código, mas grava a nova política.
        let atualizado = request
            .post(&format!("/api/vpn/peers/{peer_id}/agent-policy"))
            .json(&serde_json::json!({
                "enrollCode": enroll_code,
                "confContent": conf_original,
                "policy": {
                    "allow": ["read", "compose", "database"],
                    "databaseTargets": "10.0.0.5:5432"
                }
            }))
            .await;
        assert_eq!(atualizado.status_code(), 200, "{}", atualizado.text());
        let atualizado = json_of(&atualizado.text());
        let bash_atualizado = atualizado["variants"][0]["content"].as_str().unwrap();
        assert!(bash_atualizado.contains(conf_original.trim()));
        assert!(bash_atualizado.contains(&format!("AGENT_ENROLL_CODE='{enroll_code}'")));
        assert!(bash_atualizado.contains(
            "AGENT_ALLOW='read,compose,database' AGENT_DATABASE_TARGETS='10.0.0.5:5432'"
        ));

        // Rotacionar chaves preserva a última política escolhida.
        let rotacionado = json_of(
            &request
                .post(&format!("/api/vpn/peers/{peer_id}/rotate"))
                .await
                .text(),
        );
        assert_eq!(
            rotacionado["artifact"]["agentInstall"]["policy"]["allow"],
            serde_json::json!(["read", "compose", "database"])
        );
        assert!(rotacionado["artifact"]["variants"][0]["content"]
            .as_str()
            .unwrap()
            .contains(
                "AGENT_ALLOW='read,compose,database' AGENT_DATABASE_TARGETS='10.0.0.5:5432'"
            ));

        // Reemitir "Código de instalação" em Servidores remotos usa 10.8.0.1 e mantém a política.
        let agents = json_of(&request.get("/api/agents").await.text());
        let agent_id = agents
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == "srv-filial")
            .and_then(|item| item["id"].as_i64())
            .expect("agente criado pelo peer");
        let reemitido = json_of(
            &request
                .post(&format!("/api/agents/{agent_id}/enrollment"))
                .await
                .text(),
        );
        assert!(
            reemitido["commands"]["serverUrl"]
                .as_str()
                .unwrap()
                .starts_with("http://10.8.0.1:"),
            "esperava endereço da VPN, veio: {}",
            reemitido["commands"]["serverUrl"]
        );
        assert_eq!(
            reemitido["commands"]["policy"]["allow"],
            serde_json::json!(["read", "compose", "database"])
        );
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// O formulário "Adicionar dispositivo VPN" com o perfil Linux, SNMP
/// desligado e o agente com todas as permissões: o JSON que o
/// `CreateVpnPeerPayload.toJson()` do Flutter monta.
#[tokio::test]
#[serial]
async fn o_formulario_linux_com_agente_e_todas_as_permissoes_cria_o_peer() {
    let dir = isolar_volume_wireguard("agent-all-perms");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;

        // A tela parte da sugestão da central.
        let sugerida = request.get("/api/agents/install-policy").await;
        assert_eq!(sugerida.status_code(), 200, "{}", sugerida.text());
        let sugerida = json_of(&sugerida.text());
        let todas = sugerida["allow"].clone();
        assert!(todas.as_array().unwrap().contains(&"database".into()));
        let destinos = sugerida["databaseTargets"].as_str().unwrap().to_string();

        let formulario = |allow: serde_json::Value, targets: &str| {
            serde_json::json!({
                "name": "srv-app",
                "profile": "linux",
                "ipAddress": "10.8.0.2",
                "snmpEnabled": false,
                "installAgent": true,
                "agentPolicy": { "allow": allow, "databaseTargets": targets }
            })
        };

        // Permissão que o agente não conhece: 422 dizendo qual, não um
        // "Bad Request" mudo.
        let desconhecida = request
            .post("/api/vpn/peers")
            .json(&formulario(serde_json::json!(["read", "metrics"]), ""))
            .await;
        assert_eq!(desconhecida.status_code(), 422, "{}", desconhecida.text());
        let mensagem = json_of(&desconhecida.text())["message"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            mensagem.starts_with("Dados inválidos na requisição") && mensagem.contains("metrics"),
            "{mensagem}"
        );

        // Ponte de banco sem destino: a lista é obrigatória no agente.
        let sem_destino = request
            .post("/api/vpn/peers")
            .json(&formulario(todas.clone(), ""))
            .await;
        assert_eq!(sem_destino.status_code(), 422, "{}", sem_destino.text());
        assert_eq!(
            json_of(&sem_destino.text())["message"],
            netmonitor_core::agents::install_policy::MISSING_DATABASE_TARGETS
        );

        let criado = request
            .post("/api/vpn/peers")
            .json(&formulario(todas.clone(), &destinos))
            .await;
        assert_eq!(criado.status_code(), 201, "{}", criado.text());
        let criado = json_of(&criado.text());
        assert_eq!(criado["artifact"]["agentInstall"]["policy"]["allow"], todas);
        assert!(criado["artifact"]["variants"][0]["content"]
            .as_str()
            .unwrap()
            .contains(&format!("AGENT_DATABASE_TARGETS='{destinos}'")));
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// O que muda fora da área (dispositivo excluído pela tela de Dispositivos,
/// IP apagado, todos os itens apagados) também precisa valer no `wg0.conf`:
/// sem isso o excluído continuava entrando na VPN.
#[tokio::test]
#[serial]
async fn o_wg0_conf_acompanha_o_que_muda_fora_da_area() {
    let dir = isolar_volume_wireguard("reconciliacao");
    let _ = std::fs::remove_dir_all(&dir);
    let conf_path = dir.join("wg0.conf");
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;
        let mut device_ids = Vec::new();
        for nome in ["Filial 01", "Filial 02", "Filial 03"] {
            let criado = json_of(
                &request
                    .post("/api/vpn/peers")
                    .json(&serde_json::json!({ "name": nome, "profile": "linux" }))
                    .await
                    .text(),
            );
            device_ids.push(criado["device"]["id"].as_i64().unwrap());
        }
        let sink = FileConfigSink::default();
        let conf = || std::fs::read_to_string(&conf_path).expect("wg0.conf");

        assert!(
            !server_service::reconcile_configuration(&ctx.db, &sink, chrono::Utc::now())
                .await
                .unwrap(),
            "sem divergência nada é regravado"
        );

        assert_eq!(
            request
                .delete(&format!("/api/devices/{}", device_ids[0]))
                .await
                .status_code(),
            204
        );
        assert!(
            server_service::reconcile_configuration(&ctx.db, &sink, chrono::Utc::now())
                .await
                .unwrap()
        );
        assert!(!conf().contains("Filial 01"), "o excluído perde o acesso");
        assert!(conf().contains("Filial 02"));

        // IP fora da faixa: segue no arquivo e a lista aponta o que corrigir.
        let com_ip = |ip: Option<&str>| netmonitor_core::models::devices::ActiveModel {
            id: Set(device_ids[1]),
            ip_address: Set(ip.map(ToOwned::to_owned)),
            ..Default::default()
        };
        com_ip(Some("192.168.1.50")).update(&ctx.db).await.unwrap();
        assert!(
            server_service::reconcile_configuration(&ctx.db, &sink, chrono::Utc::now())
                .await
                .unwrap()
        );
        assert!(conf().contains("AllowedIPs = 192.168.1.50/32"));
        let lista = json_of(&request.get("/api/vpn/peers").await.text());
        let apontados: Vec<bool> = lista
            .as_array()
            .unwrap()
            .iter()
            .map(|peer| peer["addressMisplaced"].as_bool().unwrap())
            .collect();
        assert_eq!(apontados, [true, false]);

        // Dispositivo sem IP: some do arquivo, em vez de invalidá-lo.
        com_ip(None).update(&ctx.db).await.unwrap();
        assert!(
            server_service::reconcile_configuration(&ctx.db, &sink, chrono::Utc::now())
                .await
                .unwrap()
        );
        assert!(!conf().contains("AllowedIPs = /32"));
        assert!(conf().contains("Filial 03"));

        // Volume novo (backup restaurado noutra máquina): o arquivo renasce.
        std::fs::remove_file(&conf_path).unwrap();
        assert!(
            server_service::reconcile_configuration(&ctx.db, &sink, chrono::Utc::now())
                .await
                .unwrap()
        );
        assert!(conf().contains("Filial 03"));

        // Todos os itens apagados: ninguém mais entra.
        vpn_peers::Entity::delete_many()
            .exec(&ctx.db)
            .await
            .unwrap();
        vpn_servers::Entity::delete_many()
            .exec(&ctx.db)
            .await
            .unwrap();
        assert!(
            server_service::reconcile_configuration(&ctx.db, &sink, chrono::Utc::now())
                .await
                .unwrap()
        );
        assert!(!conf().contains("[Peer]"));
        assert!(conf().contains("[Interface]"));
        assert!(
            !server_service::reconcile_configuration(&ctx.db, &sink, chrono::Utc::now())
                .await
                .unwrap()
        );
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// "Desative-o em VPN › Servidor" é o que a central pede antes de desligar a
/// área: desativar precisa cortar o acesso, e reativar devolvê-lo.
#[tokio::test]
#[serial]
async fn desativar_o_servidor_corta_os_tuneis_e_reativar_devolve() {
    let dir = isolar_volume_wireguard("desativar");
    let _ = std::fs::remove_dir_all(&dir);
    let conf_path = dir.join("wg0.conf");
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;
        request
            .post("/api/vpn/peers")
            .json(&serde_json::json!({ "name": "Filial 01", "profile": "linux" }))
            .await;

        let desativado = request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "active": false }))
            .await;
        assert_eq!(desativado.status_code(), 200, "{}", desativado.text());
        let conf = std::fs::read_to_string(&conf_path).unwrap();
        assert!(!conf.contains("[Peer]"), "desativado não aceita ninguém");

        let painel = json_of(&request.get("/api/vpn/server").await.text());
        assert_eq!(painel["server"]["active"], false);
        assert_eq!(painel["server"]["publicEndpoint"], "vpn.exemplo.com.br");
        assert!(painel["interfaceUp"].is_null());
        assert_eq!(painel["peersTotal"], 1, "o cadastro fica");

        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "active": true }))
            .await;
        let conf = std::fs::read_to_string(&conf_path).unwrap();
        assert!(conf.contains("# Filial 01"));
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[serial]
async fn o_put_do_servidor_apaga_campo_em_branco_e_protege_a_faixa_em_uso() {
    let dir = isolar_volume_wireguard("campos");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({
                "publicEndpoint": "vpn.exemplo.com.br", "dnsServers": "1.1.1.1"
            }))
            .await;

        let limpo = json_of(
            &request
                .put("/api/vpn/server")
                .json(&serde_json::json!({ "dnsServers": "" }))
                .await
                .text(),
        );
        assert!(limpo["server"]["dnsServers"].is_null());
        assert_eq!(limpo["server"]["publicEndpoint"], "vpn.exemplo.com.br");

        // Porta repetida no endereço geraria `host:51820:51820` nos clientes.
        let com_porta = request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br:51820" }))
            .await;
        assert_eq!(com_porta.status_code(), 422);
        assert!(json_of(&com_porta.text())["message"]
            .as_str()
            .unwrap()
            .contains("Porta UDP"));

        request
            .post("/api/vpn/peers")
            .json(&serde_json::json!({ "name": "Filial 01", "profile": "linux" }))
            .await;
        let faixa = request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "cidr": "10.9.0.0/24" }))
            .await;
        assert_eq!(faixa.status_code(), 409, "{}", faixa.text());
        // A tela reenvia a faixa atual a cada gravação: isso não é troca.
        let mesma = request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "cidr": "10.8.0.0/24", "mtu": 1400 }))
            .await;
        assert_eq!(mesma.status_code(), 200, "{}", mesma.text());
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[serial]
async fn rotacionar_zera_a_telemetria_da_chave_anterior() {
    let dir = isolar_volume_wireguard("rotacao-telemetria");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;
        let criado = json_of(
            &request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({ "name": "Filial 01", "profile": "linux" }))
                .await
                .text(),
        );
        let peer_id = criado["peer"]["id"].as_i64().unwrap();
        let agora = chrono::Utc::now();
        vpn_peers::ActiveModel {
            id: Set(peer_id),
            last_handshake_at: Set(Some(agora.into())),
            last_seen_at: Set(Some(agora.into())),
            bytes_rx: Set(1_000),
            bytes_tx: Set(2_000),
            ..Default::default()
        }
        .update(&ctx.db)
        .await
        .unwrap();

        let rotacionado = json_of(
            &request
                .post(&format!("/api/vpn/peers/{peer_id}/rotate"))
                .await
                .text(),
        );
        // O túnel antigo morreu com a chave: "conectado" aqui seria mentira.
        assert_eq!(rotacionado["peer"]["connectionStatus"], "awaiting");
        assert_eq!(rotacionado["peer"]["bytesRx"], 0);
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// A tela de Dispositivos não pode tirar um peer do túnel sem querer: o IP
/// cadastrado é o que o WireGuard aceita dele.
#[tokio::test]
#[serial]
async fn editar_o_dispositivo_nao_tira_o_peer_da_faixa_da_vpn() {
    let dir = isolar_volume_wireguard("ip-do-dispositivo");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;
        let criado = json_of(
            &request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({ "name": "Filial 01", "profile": "linux" }))
                .await
                .text(),
        );
        let device_id = criado["device"]["id"].as_i64().unwrap();
        let rota = format!("/api/devices/{device_id}");
        // A tela decide por esta faixa se o IP do cadastro é o do túnel.
        let detalhe = json_of(&request.get(&rota).await.text());
        assert_eq!(
            detalhe["vpnPeer"]["networkCidr"], "10.8.0.0/24",
            "{detalhe}"
        );

        for ip in ["192.168.1.50", ""] {
            let recusado = request
                .put(&rota)
                .json(&serde_json::json!({ "ipAddress": ip }))
                .await;
            assert_eq!(recusado.status_code(), 422, "{ip:?}: {}", recusado.text());
            assert!(json_of(&recusado.text())["message"]
                .as_str()
                .unwrap()
                .contains("está na VPN"));
        }

        // Quem já ficou com um IP de fora edita o resto e volta para dentro.
        netmonitor_core::models::devices::ActiveModel {
            id: Set(device_id),
            ip_address: Set(Some("192.168.1.50".into())),
            ..Default::default()
        }
        .update(&ctx.db)
        .await
        .unwrap();
        for corpo in [
            serde_json::json!({ "ipAddress": "192.168.1.50", "description": "Bancada" }),
            serde_json::json!({ "ipAddress": "10.8.0.2" }),
        ] {
            let aceito = request.put(&rota).json(&corpo).await;
            assert_eq!(aceito.status_code(), 200, "{corpo}: {}", aceito.text());
        }
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// Desativar tira o dispositivo da VPN sem perder nada dele, e o que foi
/// desligado de propósito não vira queda: os monitores do túnel pausam, o
/// alerta fecha, e a volta religa só o que o corte tinha pausado.
#[tokio::test]
#[serial]
async fn desativar_e_vencer_cortam_o_peer_sem_alertar_e_a_volta_devolve_tudo() {
    use netmonitor_core::{
        models::{audit_logs, monitors},
        roles::Role,
    };
    let dir = isolar_volume_wireguard("acesso");
    let _ = std::fs::remove_dir_all(&dir);
    let conf_path = dir.join("wg0.conf");
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        prepare_data::session_with_role(&mut request, &ctx, Role::Operator).await;
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;
        let criado = json_of(
            &request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({
                    "name": "Filial 01", "profile": "linux", "snmpEnabled": true
                }))
                .await
                .text(),
        );
        let peer_id = criado["peer"]["id"].as_i64().expect("peer criado");
        let device_id = criado["device"]["id"].as_i64().unwrap();
        let chave = criado["peer"]["publicKey"].clone();
        let ip = criado["device"]["ipAddress"].clone();
        assert_eq!(criado["peer"]["access"], "active");
        let conf = || std::fs::read_to_string(&conf_path).expect("wg0.conf");
        let conf_ativo = conf();
        assert!(conf_ativo.contains("# Filial 01"));

        let ligados = || async {
            let mut nomes: Vec<String> = monitors::Entity::find_enabled_for_device(device_id)
                .all(&ctx.db)
                .await
                .unwrap()
                .into_iter()
                .map(|monitor| monitor.name)
                .collect();
            nomes.sort();
            nomes
        };
        // Um site público do mesmo servidor não depende do túnel; e o SNMP o
        // operador já tinha pausado por conta própria.
        monitors::ActiveModel {
            device_id: Set(Some(device_id)),
            r#type: Set("http".into()),
            name: Set("Site".into()),
            configuration: Set(serde_json::json!({ "url": "https://exemplo.com.br" })),
            interval_seconds: Set(60),
            timeout_seconds: Set(5),
            retry_count: Set(0),
            enabled: Set(true),
            status: Set("up".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        monitors::Entity::update_many()
            .col_expr(
                monitors::Column::Enabled,
                sea_orm::sea_query::Expr::value(false),
            )
            .filter(monitors::Column::Name.eq("SNMP Filial 01"))
            .exec(&ctx.db)
            .await
            .unwrap();
        assert_eq!(ligados().await, ["Ping Filial 01", "Site"]);

        // O túnel tinha caído e o alerta estava aberto.
        let carrega = || async {
            vpn_peers::Entity::find_by_id(peer_id)
                .one(&ctx.db)
                .await
                .unwrap()
                .unwrap()
        };
        let server_id = carrega().await.vpn_server_id;
        let caiu = || async {
            let mut active: vpn_peers::ActiveModel = carrega().await.into();
            active.last_connection_status = Set(Some("connected".into()));
            active.last_handshake_at = Set(Some(
                (chrono::Utc::now() - chrono::Duration::hours(2)).into(),
            ));
            active.update(&ctx.db).await.unwrap();
            watcher::evaluate_server_peers(&ctx, server_id)
                .await
                .unwrap()
        };
        let abertos = || async {
            alert_events::Entity::find()
                .filter(alert_events::Column::ResolvedAt.is_null())
                .all(&ctx.db)
                .await
                .unwrap()
                .len()
        };
        assert_eq!(caiu().await, 1);
        assert_eq!(abertos().await, 1);

        let rota = format!("/api/vpn/peers/{peer_id}/access");
        let desativado = request
            .patch(&rota)
            .json(&serde_json::json!({ "enabled": false }))
            .await;
        assert_eq!(desativado.status_code(), 200, "{}", desativado.text());
        let corpo = json_of(&desativado.text());
        assert_eq!(corpo["access"], "disabled");
        assert!(corpo["suspendedAt"].is_string());
        assert_eq!(corpo["publicKey"], chave);
        assert_eq!(corpo["device"]["ipAddress"], ip);
        assert!(!conf().contains("[Peer]"), "fora do arquivo na hora");
        assert_eq!(ligados().await, ["Site"]);
        assert_eq!(abertos().await, 0, "desligado de propósito não é queda");
        assert_eq!(caiu().await, 0, "e não volta a ser avaliado");
        assert_eq!(abertos().await, 0);

        let reativado = request
            .patch(&rota)
            .json(&serde_json::json!({ "enabled": true }))
            .await;
        assert_eq!(json_of(&reativado.text())["access"], "active");
        assert_eq!(conf(), conf_ativo, "a mesma configuração de antes");
        assert!(carrega().await.last_connection_status.is_none());
        // Medir antes de o equipamento discar abriria um alerta pela volta.
        let volta = carrega().await.resumed_at.expect("volta anotada").to_utc();
        let em = |segundos| volta + chrono::Duration::seconds(segundos);
        assert_eq!(peer_access::settle_all(&ctx, em(179)).await.unwrap(), 0);
        assert_eq!(ligados().await, ["Site"]);
        assert_eq!(json_of(&reativado.text())["connectionStatus"], "awaiting");
        assert_eq!(peer_access::settle_all(&ctx, em(180)).await.unwrap(), 1);
        assert_eq!(ligados().await, ["Ping Filial 01", "Site"]);

        // Prazo: vence sozinho na conferência periódica.
        let agora = chrono::Utc::now();
        let passado = request
            .patch(&rota)
            .json(&serde_json::json!({ "expiresAt": agora - chrono::Duration::hours(1) }))
            .await;
        assert_eq!(passado.status_code(), 422);
        let com_prazo = request
            .patch(&rota)
            .json(&serde_json::json!({ "expiresAt": agora + chrono::Duration::hours(1) }))
            .await;
        assert_eq!(json_of(&com_prazo.text())["access"], "active");
        let sink = FileConfigSink::default();
        assert!(
            !server_service::reconcile_configuration(&ctx.db, &sink, agora)
                .await
                .unwrap()
        );
        assert_eq!(peer_access::settle_all(&ctx, agora).await.unwrap(), 0);

        let depois = agora + chrono::Duration::hours(2);
        assert!(
            server_service::reconcile_configuration(&ctx.db, &sink, depois)
                .await
                .unwrap()
        );
        assert!(!conf().contains("[Peer]"));
        assert_eq!(peer_access::settle_all(&ctx, depois).await.unwrap(), 1);
        assert_eq!(peer_access::settle_all(&ctx, depois).await.unwrap(), 0);
        assert_eq!(ligados().await, ["Site"]);
        assert!(carrega().await.enabled, "vencido não é desativado");
        let do_sistema = audit_logs::Entity::find()
            .filter(audit_logs::Column::ResourceType.eq("vpn_peer"))
            .filter(audit_logs::Column::UserId.is_null())
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(do_sistema.len(), 1);
        assert!(do_sistema[0]
            .description
            .as_deref()
            .unwrap_or_default()
            .contains("venceu"));

        // Sem prazo de novo: volta.
        let renovado = request
            .patch(&rota)
            .json(&serde_json::json!({ "expiresAt": null }))
            .await;
        let corpo = json_of(&renovado.text());
        assert_eq!(corpo["access"], "active");
        assert!(corpo["expiresAt"].is_null());
        assert_eq!(conf(), conf_ativo);
        // O handshake novo libera os monitores sem esperar a carência.
        let volta = carrega().await.resumed_at.unwrap().to_utc();
        let mut active: vpn_peers::ActiveModel = carrega().await.into();
        active.last_handshake_at = Set(Some((volta + chrono::Duration::seconds(8)).into()));
        active.update(&ctx.db).await.unwrap();
        peer_access::settle_all(&ctx, volta + chrono::Duration::seconds(10))
            .await
            .unwrap();
        assert_eq!(ligados().await, ["Ping Filial 01", "Site"]);

        assert_eq!(
            request
                .patch(&rota)
                .json(&serde_json::json!({}))
                .await
                .status_code(),
            422
        );
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// Mexer nos monitores com o peer cortado vale nos dois sentidos: o que é
/// ligado ou criado espera o túnel, e o que é desligado não volta sozinho.
#[tokio::test]
#[serial]
async fn com_o_peer_cortado_ligar_espera_o_tunel_e_desligar_fica_desligado() {
    use netmonitor_core::models::{devices, monitors};
    use netmonitor_network::routines::due_unmonitored_snmp_devices;

    let dir = isolar_volume_wireguard("escolhas");
    let _ = std::fs::remove_dir_all(&dir);
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        let session = prepare_data::init_user_login(&request, &ctx).await;
        let (header, value) = prepare_data::auth_header(&session.token);
        request.add_header(header, value);
        request
            .put("/api/vpn/server")
            .json(&serde_json::json!({ "publicEndpoint": "vpn.exemplo.com.br" }))
            .await;
        let criado = json_of(
            &request
                .post("/api/vpn/peers")
                .json(&serde_json::json!({
                    "name": "Filial 01", "profile": "linux", "snmpEnabled": true
                }))
                .await
                .text(),
        );
        let peer_id = criado["peer"]["id"].as_i64().unwrap();
        let device_id = criado["device"]["id"].as_i64().unwrap();
        let ip = criado["device"]["ipAddress"].as_str().unwrap().to_owned();
        let rota = format!("/api/vpn/peers/{peer_id}/access");
        let device_rota = format!("/api/devices/{device_id}");
        let ligados = || async {
            let mut nomes: Vec<String> = monitors::Entity::find_enabled_for_device(device_id)
                .all(&ctx.db)
                .await
                .unwrap()
                .into_iter()
                .map(|monitor| monitor.name)
                .collect();
            nomes.sort();
            nomes
        };
        let acesso = |enabled: bool| {
            let (request, rota) = (&request, &rota);
            async move {
                let resposta = request
                    .patch(rota)
                    .json(&serde_json::json!({ "enabled": enabled }))
                    .await;
                assert_eq!(resposta.status_code(), 200, "{}", resposta.text());
            }
        };
        let monitorar = |ligado: bool| {
            let (request, device_rota) = (&request, &device_rota);
            async move {
                let resposta = request
                    .put(device_rota)
                    .json(&serde_json::json!({ "isMonitored": ligado }))
                    .await;
                assert_eq!(resposta.status_code(), 200, "{}", resposta.text());
            }
        };
        let agora = chrono::Utc::now();
        let depois = agora + chrono::Duration::hours(1);

        // Sem monitor SNMP ligado, a coleta avulsa cuidaria deste dispositivo.
        acesso(false).await;
        assert!(ligados().await.is_empty());
        assert!(due_unmonitored_snmp_devices(&ctx, agora)
            .await
            .unwrap()
            .is_empty());

        // Religar o monitoramento e criar um monitor do túnel: os dois param.
        monitorar(false).await;
        monitorar(true).await;
        monitors::ActiveModel {
            device_id: Set(Some(device_id)),
            r#type: Set("tcp".into()),
            name: Set("Porta".into()),
            configuration: Set(serde_json::json!({ "host": ip, "port": 443 })),
            interval_seconds: Set(60),
            timeout_seconds: Set(5),
            retry_count: Set(0),
            enabled: Set(true),
            status: Set("unknown".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        assert_eq!(ligados().await, ["Ping Filial 01", "Porta"]);
        assert_eq!(peer_access::hold_monitors(&ctx, agora).await.unwrap(), 2);
        assert!(ligados().await.is_empty());
        assert_eq!(peer_access::hold_monitors(&ctx, agora).await.unwrap(), 0);

        // A volta religa todos, os da lista e os que chegaram no meio.
        acesso(true).await;
        assert!(ligados().await.is_empty());
        peer_access::settle_all(&ctx, depois).await.unwrap();
        assert_eq!(
            ligados().await,
            ["Ping Filial 01", "Porta", "SNMP Filial 01"]
        );

        // Desligar durante o corte é escolha: não volta.
        acesso(false).await;
        monitorar(false).await;
        let snmp = monitors::Entity::find()
            .filter(monitors::Column::Name.eq("SNMP Filial 01"))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let desligado = request
            .post(&format!("/api/monitors/{}/disable", snmp.id))
            .await;
        assert_eq!(desligado.status_code(), 200, "{}", desligado.text());
        acesso(true).await;
        peer_access::settle_all(&ctx, depois).await.unwrap();
        assert_eq!(ligados().await, ["Porta"]);

        // Com o acesso valendo, a coleta avulsa volta a incluí-lo.
        devices::ActiveModel {
            id: Set(device_id),
            is_monitored: Set(true),
            ..Default::default()
        }
        .update(&ctx.db)
        .await
        .unwrap();
        assert_eq!(
            due_unmonitored_snmp_devices(&ctx, depois)
                .await
                .unwrap()
                .len(),
            1
        );
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}
