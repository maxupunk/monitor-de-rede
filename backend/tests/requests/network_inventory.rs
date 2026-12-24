//! Cadastro de dispositivos, redes e sessão de descoberta: o que a edição não
//! pode desfazer nem gravar errado.

use backend::app::App;
use chrono::{Duration, Utc};
use loco_rs::{app::AppContext, testing::prelude::*};
use netmonitor_core::models::_entities::{
    device_interfaces, device_links, devices, discovery_results, discovery_runs, metrics, monitors,
    networks, probes,
};
use netmonitor_network::discovery::{
    queue::process_pending_runs,
    service::{cancel_scan, start_scan, ScanSessionService},
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde_json::{json, Value};
use serial_test::serial;

use super::prepare_data;

async fn autenticado(request: &mut loco_rs::TestServer, ctx: &AppContext) {
    let session = prepare_data::init_user_login(request, ctx).await;
    let (header, value) = prepare_data::auth_header(&session.token);
    request.add_header(header, value);
}

async fn cria_dispositivo(request: &loco_rs::TestServer, corpo: Value) -> i64 {
    let resposta = request.post("/api/devices").json(&corpo).await;
    assert_eq!(resposta.status_code(), 201, "{}", resposta.text());
    serde_json::from_str::<Value>(&resposta.text()).unwrap()["id"]
        .as_i64()
        .unwrap()
}

async fn rede(ctx: &AppContext, cidr: &str, probe_id: Option<i64>) -> networks::Model {
    networks::ActiveModel {
        name: Set(cidr.into()),
        cidr: Set(cidr.into()),
        probe_id: Set(probe_id),
        scan_enabled: Set(true),
        scan_interval: Set(3600),
        active: Set(true),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
}

async fn probe(ctx: &AppContext) -> i64 {
    probes::ActiveModel {
        name: Set("Filial".into()),
        token_hash: Set("hash".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
    .id
}

async fn monitores(ctx: &AppContext, device_id: i64) -> Vec<monitors::Model> {
    monitors::Entity::find()
        .filter(monitors::Column::DeviceId.eq(device_id))
        .all(&ctx.db)
        .await
        .unwrap()
}

/// Editar a descrição religava o ping que o operador desligou, renomeava o
/// monitor e apagava a configuração dele.
#[tokio::test]
#[serial]
async fn editar_o_dispositivo_nao_desfaz_o_que_foi_escolhido_no_ping() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let id = cria_dispositivo(
            &request,
            json!({"name":"Borda","type":"router","ipAddress":"192.0.2.1","isMonitored":true}),
        )
        .await;
        let ping = monitores(&ctx, id).await.remove(0);
        monitors::ActiveModel {
            id: Set(ping.id),
            name: Set("Latência da borda".into()),
            enabled: Set(false),
            configuration: Set(json!({"host":"192.0.2.1","packetCount":10})),
            ..Default::default()
        }
        .update(&ctx.db)
        .await
        .unwrap();

        let resposta = request
            .put(&format!("/api/devices/{id}"))
            .json(&json!({"description":"rack 2","isMonitored":true}))
            .await;
        assert_eq!(resposta.status_code(), 200, "{}", resposta.text());
        let ping = monitores(&ctx, id).await.remove(0);
        assert!(!ping.enabled, "o ping desligado pelo operador voltou");
        assert_eq!(ping.name, "Latência da borda");
        assert_eq!(ping.configuration["packetCount"], 10);

        // Desligar e religar o monitoramento do equipamento continua valendo.
        for (ligado, esperado) in [(false, false), (true, true)] {
            request
                .put(&format!("/api/devices/{id}"))
                .json(&json!({"isMonitored": ligado}))
                .await;
            assert_eq!(monitores(&ctx, id).await[0].enabled, esperado);
        }
        assert_eq!(
            monitores(&ctx, id).await[0].configuration["packetCount"],
            10
        );
    })
    .await;
}

/// O ping excluído não volta, e o de um dispositivo sem IP (alvo digitado pelo
/// operador) não para, por salvar uma descrição.
#[tokio::test]
#[serial]
async fn salvar_a_descricao_nao_recria_nem_desliga_o_ping() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let servidor = &request;
        let editar = |id: i64, corpo: Value| async move {
            let resposta = servidor
                .put(&format!("/api/devices/{id}"))
                .json(&corpo)
                .await;
            assert_eq!(resposta.status_code(), 200, "{}", resposta.text());
        };
        let id = cria_dispositivo(
            &request,
            json!({"name":"Borda","type":"router","ipAddress":"192.0.2.1","isMonitored":true}),
        )
        .await;
        let ping = monitores(&ctx, id).await.remove(0);
        monitors::Entity::delete_by_id(ping.id)
            .exec(&ctx.db)
            .await
            .unwrap();
        editar(id, json!({"description":"rack 2","isMonitored":true})).await;
        assert!(
            monitores(&ctx, id).await.is_empty(),
            "o ping excluído voltou"
        );
        for ligado in [false, true] {
            editar(id, json!({"isMonitored": ligado})).await;
        }
        assert_eq!(monitores(&ctx, id).await.len(), 1, "religar cria o ping");

        let site = cria_dispositivo(
            &request,
            json!({"name":"Site","type":"server","isMonitored":true}),
        )
        .await;
        monitors::ActiveModel {
            device_id: Set(Some(site)),
            r#type: Set("ping".into()),
            name: Set("Ping do site".into()),
            configuration: Set(json!({"host": "exemplo.test"})),
            interval_seconds: Set(60),
            timeout_seconds: Set(10),
            retry_count: Set(3),
            enabled: Set(true),
            status: Set("up".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        editar(site, json!({"description":"hospedado fora"})).await;
        assert!(monitores(&ctx, site).await[0].enabled);
        editar(site, json!({"ipAddress":"192.0.2.50"})).await;
        let ping = monitores(&ctx, site).await.remove(0);
        assert_eq!(ping.configuration["host"], "exemplo.test");
        editar(site, json!({"ipAddress":""})).await;
        assert!(monitores(&ctx, site).await[0].enabled);
        editar(site, json!({"isMonitored": false})).await;
        assert!(!monitores(&ctx, site).await[0].enabled);
    })
    .await;
}

/// O IP novo vale para todo monitor que apontava para o antigo — e só ele.
#[tokio::test]
#[serial]
async fn trocar_o_ip_leva_os_monitores_junto() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let id = cria_dispositivo(
            &request,
            json!({"name":"NAS","type":"server","ipAddress":"192.0.2.10","isMonitored":true}),
        )
        .await;
        for (nome, host) in [("SSH", "192.0.2.10"), ("Outro alvo", "192.0.2.99")] {
            monitors::ActiveModel {
                device_id: Set(Some(id)),
                r#type: Set("tcp".into()),
                name: Set(nome.into()),
                configuration: Set(json!({"host": host, "port": 22})),
                interval_seconds: Set(60),
                timeout_seconds: Set(10),
                retry_count: Set(3),
                enabled: Set(true),
                status: Set("up".into()),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
        }
        monitors::ActiveModel {
            device_id: Set(Some(id)),
            r#type: Set("http".into()),
            name: Set("Painel".into()),
            configuration: Set(json!({"url": "http://192.0.2.10:8080/status?ip=192.0.2.10"})),
            interval_seconds: Set(60),
            timeout_seconds: Set(10),
            retry_count: Set(3),
            enabled: Set(true),
            status: Set("up".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let resposta = request
            .put(&format!("/api/devices/{id}"))
            .json(&json!({"ipAddress":"192.0.2.20"}))
            .await;
        assert_eq!(resposta.status_code(), 200, "{}", resposta.text());
        for monitor in monitores(&ctx, id).await {
            if monitor.r#type == "http" {
                assert_eq!(
                    monitor.configuration["url"],
                    "http://192.0.2.20:8080/status?ip=192.0.2.10"
                );
                continue;
            }
            let esperado = if monitor.name == "Outro alvo" {
                "192.0.2.99"
            } else {
                "192.0.2.20"
            };
            assert_eq!(monitor.configuration["host"], esperado, "{}", monitor.name);
            if monitor.r#type == "tcp" {
                assert_eq!(monitor.configuration["port"], 22);
            }
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn ip_repetido_na_rede_diz_quem_o_usa_e_ip_vazio_limpa() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let lan = rede(&ctx, "192.0.2.0/24", None).await;
        let id = cria_dispositivo(
            &request,
            json!({"name":"Impressora","type":"printer","ipAddress":" 192.0.2.30 ","networkId":lan.id}),
        )
        .await;
        let gravado = devices::Entity::find_by_id(id).one(&ctx.db).await.unwrap().unwrap();
        assert_eq!(gravado.ip_address.as_deref(), Some("192.0.2.30"));

        let repetido = request
            .post("/api/devices")
            .json(&json!({"name":"Outra","type":"printer","ipAddress":"192.0.2.30","networkId":lan.id}))
            .await;
        assert_eq!(repetido.status_code(), 409, "{}", repetido.text());
        assert!(repetido.text().contains("Impressora"), "{}", repetido.text());

        let outra = cria_dispositivo(
            &request,
            json!({"name":"Outra","type":"printer","ipAddress":"192.0.2.31","networkId":lan.id}),
        )
        .await;
        let troca = request
            .put(&format!("/api/devices/{outra}"))
            .json(&json!({"ipAddress":"192.0.2.30"}))
            .await;
        assert_eq!(troca.status_code(), 409, "{}", troca.text());

        // Vazio limpa, e dois sem IP na mesma rede não colidem.
        for device in [id, outra] {
            let limpa = request
                .put(&format!("/api/devices/{device}"))
                .json(&json!({"ipAddress":""}))
                .await;
            assert_eq!(limpa.status_code(), 200, "{}", limpa.text());
            let gravado = devices::Entity::find_by_id(device).one(&ctx.db).await.unwrap().unwrap();
            assert_eq!(gravado.ip_address, None);
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn edicao_recusa_ciclo_na_hierarquia() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let pai = cria_dispositivo(&request, json!({"name":"Core","type":"switch"})).await;
        let filho = cria_dispositivo(
            &request,
            json!({"name":"Acesso","type":"switch","parentId":pai}),
        )
        .await;
        for parent in [pai, filho] {
            let resposta = request
                .put(&format!("/api/devices/{pai}"))
                .json(&json!({"parentId": parent}))
                .await;
            assert_eq!(resposta.status_code(), 422, "{}", resposta.text());
        }
        // Reenviar o pai de sempre não é ciclo.
        let resposta = request
            .put(&format!("/api/devices/{filho}"))
            .json(&json!({"parentId": pai}))
            .await;
        assert_eq!(resposta.status_code(), 200, "{}", resposta.text());
    })
    .await;
}

async fn visto(ctx: &AppContext, network_id: i64, ip: &str, mac: &str) {
    let run = discovery_runs::ActiveModel {
        network_id: Set(network_id),
        status: Set("completed".into()),
        started_at: Set(Utc::now().into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    discovery_results::ActiveModel {
        discovery_run_id: Set(run.id),
        ip_address: Set(ip.into()),
        mac_address: Set(Some(mac.into())),
        confidence: Set(50),
        first_seen_at: Set(Utc::now().into()),
        last_seen_at: Set(Utc::now().into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
}

/// O MAC gravado decide para onde o IP do equipamento é "corrigido" depois:
/// precisa ser o da varredura mais nova, e da rede dele.
#[tokio::test]
#[serial]
async fn cadastro_aprende_o_mac_mais_recente_da_propria_rede() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let matriz = rede(&ctx, "192.0.2.0/24", None).await;
        let agente = probe(&ctx).await;
        let filial = rede(&ctx, "192.0.2.0/24", Some(agente)).await;
        visto(&ctx, matriz.id, "192.0.2.40", "aa:aa:aa:aa:aa:01").await;
        visto(&ctx, matriz.id, "192.0.2.40", "aa:aa:aa:aa:aa:02").await;
        visto(&ctx, filial.id, "192.0.2.40", "aa:aa:aa:aa:aa:03").await;

        let id = cria_dispositivo(
            &request,
            json!({"name":"Câmera","type":"camera","ipAddress":"192.0.2.40","networkId":matriz.id}),
        )
        .await;
        let macs: Vec<_> = device_interfaces::Entity::find()
            .filter(device_interfaces::Column::DeviceId.eq(id))
            .all(&ctx.db)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|interface| interface.mac_address)
            .collect();
        assert_eq!(macs, ["aa:aa:aa:aa:aa:02"]);
        // O aparelho de mesmo IP na outra filial continua por adotar.
        let restantes = discovery_results::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(restantes.len(), 1);
        assert_eq!(
            restantes[0].mac_address.as_deref(),
            Some("aa:aa:aa:aa:aa:03")
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn rede_do_dispositivo_e_a_faixa_mais_especifica() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        rede(&ctx, "192.0.0.0/16", None).await;
        let especifica = rede(&ctx, "192.0.2.0/24", None).await;
        let id = cria_dispositivo(
            &request,
            json!({"name":"PC","type":"workstation","ipAddress":"192.0.2.50"}),
        )
        .await;
        let gravado = devices::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(gravado.network_id, Some(especifica.id));
    })
    .await;
}

/// De semanal para horária: a próxima não pode esperar a semana antiga.
#[tokio::test]
#[serial]
async fn mudar_o_intervalo_recalcula_a_proxima_varredura() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let lan = rede(&ctx, "192.0.2.0/24", None).await;
        let ultima = Utc::now() - Duration::minutes(10);
        networks::ActiveModel {
            id: Set(lan.id),
            scan_interval: Set(7 * 24 * 3600),
            last_scan_at: Set(Some(ultima.into())),
            next_scan_at: Set(Some((ultima + Duration::days(7)).into())),
            ..Default::default()
        }
        .update(&ctx.db)
        .await
        .unwrap();
        let resposta = request
            .put(&format!("/api/networks/{}", lan.id))
            .json(&json!({"name":"LAN","cidr":"192.0.2.0/24","scanInterval":3600}))
            .await;
        assert_eq!(resposta.status_code(), 200, "{}", resposta.text());
        let proxima = networks::Entity::find_by_id(lan.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .next_scan_at
            .unwrap();
        assert!(proxima.with_timezone(&Utc) < Utc::now() + Duration::hours(1));
    })
    .await;
}

/// O agente da filial está desligado: a varredura pedida para ele fica à
/// espera, mas não pode parar as varreduras da central.
#[tokio::test]
#[serial]
async fn varredura_a_espera_de_agente_offline_nao_trava_as_da_central() {
    request_with_config::<App, _, _>(RequestConfig::default(), |_request, ctx| async move {
        let agente = probe(&ctx).await;
        let filial = rede(&ctx, "192.0.2.0/24", Some(agente)).await;
        let remota = start_scan(&ctx, filial.id).await.unwrap();
        // O pedido já tem alguns minutos.
        discovery_runs::ActiveModel {
            id: Set(remota.run_id),
            started_at: Set((Utc::now() - Duration::minutes(10)).into()),
            ..Default::default()
        }
        .update(&ctx.db)
        .await
        .unwrap();

        let local = rede(&ctx, "127.0.0.1/32", None).await;
        let run = discovery_runs::ActiveModel {
            network_id: Set(local.id),
            status: Set("pending".into()),
            started_at: Set(Utc::now().into()),
            configuration: Set(Some(json!({"cidr": "127.0.0.1/32", "usableHosts": 1}))),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        process_pending_runs(&ctx).await.unwrap();
        let run = discovery_runs::Entity::find_by_id(run.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(
            run.status, "pending",
            "a varredura da central ficou na fila"
        );
        // A da filial continua esperando o agente voltar.
        let remota = discovery_runs::Entity::find_by_id(remota.run_id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(remota.status, "pending");
        cancel_scan(&ctx).await.unwrap();
        assert_ne!(
            ScanSessionService::from_context(&ctx)
                .unwrap()
                .state()
                .await
                .status,
            "pending"
        );
    })
    .await;
}

/// A PPPoE caiu e saiu da tabela: a linha dela não pode seguir "up".
#[tokio::test]
#[serial]
async fn interface_que_saiu_da_tabela_deixa_de_constar_no_ar() {
    use netmonitor_network::snmp::{
        collectors::{SnmpInterface, SnmpSystemInfo},
        service::{apply_reading, SnmpScanResult},
    };
    fn leitura(nomes: &[&str]) -> SnmpScanResult {
        SnmpScanResult {
            snmp_responded: true,
            system_info: SnmpSystemInfo::default(),
            interfaces: nomes
                .iter()
                .zip(1..)
                .map(|(nome, if_index)| SnmpInterface {
                    if_index,
                    if_name: (*nome).into(),
                    if_descr: None,
                    if_alias: None,
                    if_type: Some(6),
                    if_speed: None,
                    if_admin_status: Some(1),
                    if_oper_status: Some(1),
                    mac_address: None,
                    is_monitored: false,
                })
                .collect(),
            ..Default::default()
        }
    }
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let id = cria_dispositivo(&request, json!({"name":"Borda","type":"router"})).await;
        let device = devices::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let estado = || async {
            device_interfaces::Entity::find()
                .filter(device_interfaces::Column::Name.eq("pppoe-wan"))
                .one(&ctx.db)
                .await
                .unwrap()
                .unwrap()
                .oper_status
        };
        apply_reading(&ctx, &device, leitura(&["ether1", "pppoe-wan"]), None)
            .await
            .unwrap();
        // Coleta sem tabela é falha de leitura: não derruba porta nenhuma.
        apply_reading(&ctx, &device, leitura(&[]), None)
            .await
            .unwrap();
        assert_eq!(estado().await.as_deref(), Some("up"));
        apply_reading(&ctx, &device, leitura(&["ether1"]), None)
            .await
            .unwrap();
        assert_eq!(estado().await.as_deref(), Some("down"));
    })
    .await;
}

/// O SSID extra saiu do AP e a porta foi desligada: ninguém mais observa a
/// volta, e o alerta não pode ficar aberto para sempre.
#[tokio::test]
#[serial]
async fn alerta_de_interface_que_ninguem_mais_observa_fecha() {
    use netmonitor_core::models::_entities::alert_events;
    use netmonitor_network::snmp::{
        collectors::SnmpInterface,
        service::{apply_reading, SnmpScanResult},
    };
    fn leitura(portas: &[(&str, u64)]) -> SnmpScanResult {
        SnmpScanResult {
            snmp_responded: true,
            interfaces: portas
                .iter()
                .zip(1..)
                .map(|((nome, admin), if_index)| SnmpInterface {
                    if_index,
                    if_name: (*nome).into(),
                    if_descr: None,
                    if_alias: None,
                    if_type: Some(6),
                    if_speed: None,
                    if_admin_status: Some(*admin),
                    if_oper_status: Some(1),
                    mac_address: None,
                    is_monitored: false,
                })
                .collect(),
            ..Default::default()
        }
    }
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let id = cria_dispositivo(&request, json!({"name":"AP","type":"access_point"})).await;
        let device = devices::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let todas = [
            ("lan", 1),
            ("desligada", 1),
            ("sumida", 1),
            ("pppoe-wan", 1),
        ];
        apply_reading(&ctx, &device, leitura(&todas), None)
            .await
            .unwrap();
        for (nome, dias) in [
            ("lan", 30),
            ("desligada", 0),
            ("sumida", 8),
            ("pppoe-wan", 1),
        ] {
            let porta = device_interfaces::Entity::find()
                .filter(device_interfaces::Column::Name.eq(nome))
                .one(&ctx.db)
                .await
                .unwrap()
                .unwrap();
            alert_events::ActiveModel {
                device_id: Set(Some(id)),
                scope_key: Set(Some(format!("interface:{}", porta.id))),
                status: Set("active".into()),
                severity: Set("warning".into()),
                started_at: Set((chrono::Utc::now() - chrono::Duration::days(dias)).into()),
                message: Set(Some(nome.into())),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
        }
        apply_reading(
            &ctx,
            &device,
            leitura(&[("lan", 1), ("desligada", 2)]),
            None,
        )
        .await
        .unwrap();
        let mut abertos: Vec<_> = alert_events::Entity::find()
            .filter(alert_events::Column::ResolvedAt.is_null())
            .all(&ctx.db)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|event| event.message)
            .collect();
        abertos.sort();
        assert_eq!(abertos, ["lan", "pppoe-wan"]);
    })
    .await;
}

/// Desligada no equipamento não é queda: não alerta ao desligar, nem ao voltar
/// ligada sem cabo. O link que sobe e cai depois disso alerta normalmente.
#[tokio::test]
#[serial]
async fn porta_desligada_no_equipamento_nao_alerta_e_a_queda_depois_dela_sim() {
    use netmonitor_core::models::_entities::alert_events;
    use netmonitor_network::snmp::{
        collectors::SnmpInterface,
        service::{apply_reading, list_interfaces, SnmpScanResult},
    };
    fn leitura(admin: Option<u64>, oper: u64) -> SnmpScanResult {
        SnmpScanResult {
            snmp_responded: true,
            interfaces: vec![SnmpInterface {
                if_index: 1,
                if_name: "ether1".into(),
                if_descr: None,
                if_alias: None,
                if_type: Some(6),
                if_speed: None,
                if_admin_status: admin,
                if_oper_status: Some(oper),
                mac_address: None,
                is_monitored: false,
            }],
            ..Default::default()
        }
    }
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let id = cria_dispositivo(&request, json!({"name":"Switch","type":"switch"})).await;
        let device = devices::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        // A regra "Interface de rede caiu" vem no conjunto recomendado.
        let passo = |admin: Option<u64>, oper: u64| {
            let (ctx, device) = (&ctx, &device);
            async move {
                apply_reading(ctx, device, leitura(admin, oper), None)
                    .await
                    .unwrap();
                let porta = list_interfaces(ctx, device.id).await.unwrap().remove(0);
                let abertos = alert_events::Entity::find()
                    .filter(alert_events::Column::ResolvedAt.is_null())
                    .filter(alert_events::Column::ScopeKey.eq(format!("interface:{}", porta.id)))
                    .all(&ctx.db)
                    .await
                    .unwrap()
                    .len();
                (porta.device_admin_status, abertos)
            }
        };
        let estado = |texto: &str| Some(texto.to_owned());
        // Nasce desligada, e é acompanhada mesmo assim depois de religada.
        assert_eq!(passo(Some(2), 2).await, (estado("down"), 0));
        assert_eq!(passo(Some(1), 1).await, (estado("up"), 0));
        assert_eq!(passo(Some(2), 2).await, (estado("down"), 0), "desligar");
        assert_eq!(passo(Some(1), 2).await, (estado("up"), 0), "sem cabo");
        assert_eq!(passo(Some(1), 1).await, (estado("up"), 0));
        assert_eq!(passo(Some(1), 2).await, (estado("up"), 1), "caiu");
        // Desligar a porta caída fecha o alerta.
        assert_eq!(passo(Some(2), 2).await, (estado("down"), 0));
        // Quem não informa fica desconhecido e alerta como sempre.
        assert_eq!(passo(None, 1).await, (None, 0));
        assert_eq!(passo(None, 2).await, (None, 1));
    })
    .await;
}

/// Equipamento que parou de responder há dias: o mapa não mostra o tráfego
/// daquela época como se fosse o de agora.
#[tokio::test]
#[serial]
async fn trafego_antigo_nao_aparece_no_enlace() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let a = cria_dispositivo(&request, json!({"name":"A","type":"switch"})).await;
        let b = cria_dispositivo(&request, json!({"name":"B","type":"switch"})).await;
        let porta = device_interfaces::ActiveModel {
            device_id: Set(a),
            name: Set("ether1".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap()
        .id;
        device_links::ActiveModel {
            source_device_id: Set(a),
            target_device_id: Set(b),
            source_interface_id: Set(Some(porta)),
            link_type: Set("lldp".into()),
            discovery_method: Set("lldp".into()),
            confidence: Set(95),
            confirmed: Set(false),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        // Quem é lido a cada 30 min não some do mapa entre uma coleta e outra.
        for (idade, intervalo, esperado) in [
            (Duration::days(2), 1_800, Value::Null),
            (Duration::minutes(20), 60, Value::Null),
            (Duration::minutes(20), 1_800, json!(500.0)),
            (Duration::minutes(1), 60, json!(500.0)),
        ] {
            devices::ActiveModel {
                id: Set(a),
                snmp_poll_interval_seconds: Set(intervalo),
                ..Default::default()
            }
            .update(&ctx.db)
            .await
            .unwrap();
            metrics::ActiveModel {
                device_id: Set(a),
                interface_id: Set(Some(porta)),
                name: Set("inBps".into()),
                value: Set(500.0),
                unit: Set("bps".into()),
                recorded_at: Set((Utc::now() - idade).into()),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
            let resposta = request.get("/api/topology").await;
            let grafo: Value = serde_json::from_str(&resposta.text()).unwrap();
            assert_eq!(grafo["edges"][0]["inBps"], esperado);
        }
    })
    .await;
}

fn corpo_json(texto: &str) -> Value {
    serde_json::from_str(texto).unwrap_or_else(|_| panic!("{texto}"))
}

/// Com muitas interfaces, as taxas tomavam as 1000 linhas e o gráfico de CPU
/// ficava com poucos pontos.
#[tokio::test]
#[serial]
async fn metricas_filtram_por_nome_antes_do_limite() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let id = cria_dispositivo(&request, json!({"name":"Core","type":"switch"})).await;
        let agora = Utc::now();
        let amostra = |nome: &str, segundos: i64| metrics::ActiveModel {
            device_id: Set(id),
            name: Set(nome.into()),
            value: Set(1.0),
            unit: Set("x".into()),
            recorded_at: Set((agora - Duration::seconds(segundos)).into()),
            ..Default::default()
        };
        let mut linhas: Vec<_> = (0..1000).map(|i| amostra("inBps", i)).collect();
        linhas.extend([amostra("cpu_usage", 5_000), amostra("memory_usage", 5_000)]);
        for lote in linhas.chunks(100) {
            metrics::Entity::insert_many(lote.to_vec())
                .exec(&ctx.db)
                .await
                .unwrap();
        }
        let rota = format!("/api/devices/{id}/metrics");
        for (nome, esperado) in [
            ("cpu_usage", 1),
            ("cpu_usage,%20memory_usage", 2),
            ("nada", 0),
        ] {
            let lista = corpo_json(&request.get(&format!("{rota}?name={nome}")).await.text());
            assert_eq!(lista.as_array().unwrap().len(), esperado, "{nome}");
        }
        let pagina = corpo_json(
            &request
                .get(&format!("{rota}?name=cpu_usage&page=1"))
                .await
                .text(),
        );
        assert_eq!(pagina["data"].as_array().unwrap().len(), 1, "{pagina}");
        let instante = pagina["data"][0]["recordedAt"]
            .as_str()
            .expect("recordedAt");
        assert!(chrono::DateTime::parse_from_rfc3339(instante).is_ok());
        // Sem filtro, o de sempre.
        let lista = corpo_json(&request.get(&rota).await.text());
        assert_eq!(lista.as_array().unwrap().len(), 1000);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn mac_do_cadastro_aparece_troca_e_pode_ser_apagado() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let lan = rede(&ctx, "192.0.2.0/24", None).await;
        let id = cria_dispositivo(
            &request,
            json!({"name":"TV","type":"other","networkId":lan.id,"macAddress":"AA-AA-AA-AA-AA-01"}),
        )
        .await;
        let rota = format!("/api/devices/{id}");
        let visto = corpo_json(&request.get(&rota).await.text());
        assert_eq!(visto["macAddress"], "aa:aa:aa:aa:aa:01");
        assert_eq!(visto["network"], json!({"id": lan.id, "name": "192.0.2.0/24"}));

        let mac = |corpo: Value| {
            let request = &request;
            let rota = &rota;
            async move { corpo_json(&request.put(rota).json(&corpo).await.text())["macAddress"].clone() }
        };
        assert_eq!(mac(json!({"description":"sala"})).await, "aa:aa:aa:aa:aa:01");
        assert_eq!(mac(json!({"macAddress":"aa:aa:aa:aa:aa:02"})).await, "aa:aa:aa:aa:aa:02");
        let gravados = device_interfaces::Entity::find()
            .filter(device_interfaces::Column::DeviceId.eq(id))
            .filter(device_interfaces::Column::MacAddress.is_not_null())
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(gravados.len(), 1, "o MAC antigo continuou no cadastro");
        assert_eq!(mac(json!({"macAddress":""})).await, Value::Null);

        let invalido = request.put(&rota).json(&json!({"macAddress":"sem mac"})).await;
        assert_eq!(invalido.status_code(), 422, "{}", invalido.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn trocar_so_o_nome_do_uplink_troca_a_porta() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        autenticado(&mut request, &ctx).await;
        let id = cria_dispositivo(
            &request,
            json!({"name":"Borda","type":"router","snmpEnabled":true}),
        )
        .await;
        let mut portas = Vec::new();
        for nome in ["ether1", "ether2"] {
            portas.push(
                device_interfaces::ActiveModel {
                    device_id: Set(id),
                    name: Set(nome.into()),
                    ..Default::default()
                }
                .insert(&ctx.db)
                .await
                .unwrap()
                .id,
            );
        }
        for (corpo, esperado) in [
            (
                json!({"linkInterfaceId": portas[0], "linkInterfaceName": "ether1"}),
                json!(portas[0]),
            ),
            (json!({"description": "x"}), json!(portas[0])),
            (json!({"linkInterfaceName": "Ether2"}), json!(portas[1])),
            (json!({"linkInterfaceName": "ainda-nao-vista"}), Value::Null),
            (
                json!({"linkInterfaceId": portas[0], "linkInterfaceName": "ether1"}),
                json!(portas[0]),
            ),
            (json!({"linkInterfaceName": ""}), Value::Null),
        ] {
            let visto = corpo_json(
                &request
                    .put(&format!("/api/devices/{id}"))
                    .json(&corpo)
                    .await
                    .text(),
            );
            assert_eq!(visto["linkInterfaceId"], esperado, "{corpo}");
        }
    })
    .await;
}
