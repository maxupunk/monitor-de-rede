//! Inferência de enlaces por sub-rede, para quem não fala LLDP/CDP.
//!
//! Cada dispositivo final de uma rede ganha **um** enlace inferido até o
//! equipamento de infraestrutura mais provável daquela rede — não um enlace
//! para cada switch e roteador (o N×M antigo transformava o mapa num novelo).

use std::collections::{BTreeMap, BTreeSet};

use crate::topology::{fdb::FDB_METHOD, link_resolver::NetworkLink};
use netmonitor_core::models::devices;

/// Confiança de um enlace inferido: abaixo de qualquer observação (LLDP 95,
/// CDP 90, `mac_fdb` 80) e do manual (100), para que nunca sobrescreva nenhum deles.
pub const INFERRED_CONFIDENCE: i32 = 60;
pub const INFERRED_METHOD: &str = "subnet_inference";

/// Referência enxuta de um enlace existente para decidir se um dispositivo
/// já possui uplink observado — compartilhada entre [`infer_uplinks`] e a poda
/// de `subnet_inference` em [`crate::topology::fdb::store`].
#[derive(Debug, Clone, Copy)]
pub struct ExistingLinkRef<'a> {
    pub source_device_id: i64,
    pub target_device_id: i64,
    pub discovery_method: &'a str,
    pub confirmed: bool,
}

/// Prioridade do equipamento como uplink: o "gateway" (roteador/firewall)
/// antes do switch. `None` = não é infraestrutura.
#[must_use]
pub fn infra_rank(device_type: &str) -> Option<u8> {
    match device_type {
        "router" | "firewall" => Some(0),
        "switch" | "unmanaged_switch" => Some(1),
        _ => None,
    }
}

/// Indica se o tipo do equipamento pode prover uplink a dispositivos finais
/// (infraestrutura de rede ou ponto de acesso Wi-Fi).
#[must_use]
pub fn is_uplink_provider_type(device_type: &str) -> bool {
    infra_rank(device_type).is_some() || matches!(device_type, "ap" | "access_point")
}

/// Predicado canônico compartilhado: o enlace `link` fornece um uplink
/// observado para `device` através de `other`?
///
/// - Enlaces `subnet_inference` não confirmados nunca contam como uplink observado;
/// - Equipamentos de infraestrutura nunca recebem uplink inferido (retorna `false`);
/// - Um enlace real provê uplink quando o **outro lado** é infraestrutura ou
///   access point (`router`, `firewall`, `switch`, `unmanaged_switch`, `ap`,
///   `access_point`), **ou** quando o próprio método é `mac_fdb` e `other` é o
///   observador (`source_device_id`) que aprendeu o MAC de `device` (`target_device_id`)
///   numa porta física de bridge;
/// - Dois dispositivos finais (ex.: servidor ↔ NAS) ligados por enlace manual
///   ou LLDP **não** fornecem uplink um ao outro e ambos mantêm o uplink inferido.
#[must_use]
pub fn provides_uplink_for(
    device: &devices::Model,
    other: &devices::Model,
    link: ExistingLinkRef<'_>,
) -> bool {
    if infra_rank(&device.r#type).is_some() {
        return false;
    }
    if link.discovery_method == INFERRED_METHOD && !link.confirmed {
        return false;
    }
    if is_uplink_provider_type(&other.r#type) {
        return true;
    }
    link.discovery_method == FDB_METHOD
        && link.source_device_id == other.id
        && link.target_device_id == device.id
}

/// Conjunto de dispositivos não-infraestrutura que já possuem uplink observado
/// em `existing_links`, segundo [`provides_uplink_for`].
///
/// Fonte única para [`infer_uplinks`] e para a poda de `subnet_inference` em
/// `topology::fdb::store`, impedindo que os dois diverjam ou flapeiem enlaces.
#[must_use]
pub fn devices_with_observed_uplink<'a>(
    devices: &[devices::Model],
    existing_links: impl IntoIterator<Item = ExistingLinkRef<'a>>,
) -> BTreeSet<i64> {
    let device_by_id: BTreeMap<i64, &devices::Model> =
        devices.iter().map(|device| (device.id, device)).collect();
    let mut attached = BTreeSet::new();
    for link in existing_links {
        let (Some(src), Some(tgt)) = (
            device_by_id.get(&link.source_device_id).copied(),
            device_by_id.get(&link.target_device_id).copied(),
        ) else {
            continue;
        };
        if provides_uplink_for(src, tgt, link) {
            attached.insert(src.id);
        }
        if provides_uplink_for(tgt, src, link) {
            attached.insert(tgt.id);
        }
    }
    attached
}

/// Par sem orientação, para comparar enlaces gravados nos dois sentidos.
#[must_use]
pub const fn pair_key(a: i64, b: i64) -> (i64, i64) {
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

/// Enlaces inferidos para os dispositivos finais de cada rede.
///
/// Para cada dispositivo não-infraestrutura com `network_id`:
/// - se já possui um uplink observado em `existing_links` (segundo
///   [`devices_with_observed_uplink`]), não duplica um enlace inferido paralelo;
/// - se o `parent_id` aponta para uma infraestrutura da mesma rede, é ela;
/// - se o `parent_id` aponta para outro lugar, o operador já declarou o
///   uplink — nada é inferido;
/// - senão, a infraestrutura de melhor `infra_rank`, desempatando pelo menor id.
///
/// Pares já presentes em `existing_links` ficam de fora.
#[must_use]
pub fn infer_uplinks(
    devices: &[devices::Model],
    existing_links: &[ExistingLinkRef<'_>],
) -> Vec<NetworkLink> {
    let mut infra_by_network = BTreeMap::<i64, Vec<&devices::Model>>::new();
    for device in devices {
        if let (Some(network), Some(_)) = (device.network_id, infra_rank(&device.r#type)) {
            infra_by_network.entry(network).or_default().push(device);
        }
    }
    let taken: BTreeSet<(i64, i64)> = existing_links
        .iter()
        .map(|link| pair_key(link.source_device_id, link.target_device_id))
        .collect();
    let attached = devices_with_observed_uplink(devices, existing_links.iter().copied());
    let mut links = Vec::new();
    for device in devices {
        let Some(network) = device.network_id else {
            continue;
        };
        if infra_rank(&device.r#type).is_some() {
            continue;
        }
        if attached.contains(&device.id) {
            continue;
        }
        let mut candidates = infra_by_network
            .get(&network)
            .into_iter()
            .flatten()
            .copied();
        let uplink = match device.parent_id {
            Some(parent) => candidates.find(|candidate| candidate.id == parent),
            None => {
                candidates.min_by_key(|candidate| (infra_rank(&candidate.r#type), candidate.id))
            }
        };
        let Some(uplink) = uplink else {
            continue;
        };
        if taken.contains(&pair_key(uplink.id, device.id)) {
            continue;
        }
        links.push(NetworkLink {
            source_device_id: uplink.id,
            target_device_id: device.id,
            source_interface_id: None,
            target_interface_id: device.link_interface_id,
            link_type: "inferred".into(),
            discovery_method: INFERRED_METHOD.into(),
            confidence: INFERRED_CONFIDENCE,
            confirmed: false,
        });
    }
    links
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dispositivo(id: i64, tipo: &str, rede: Option<i64>, pai: Option<i64>) -> devices::Model {
        devices::Model {
            id,
            site_id: None,
            network_id: rede,
            parent_id: pai,
            ip_address: None,
            name: format!("dev-{id}"),
            r#type: tipo.into(),
            vendor: None,
            model: None,
            serial_number: None,
            description: None,
            is_monitored: true,
            snmp_enabled: false,
            snmp_profile_id: None,
            snmp_poll_interval_seconds: 60,
            access_mode: None,
            operating_system: None,
            syslog_server_address: None,
            system_key: None,
            link_interface_id: None,
            link_interface_name: None,
            firmware_version: None,
            observed_os: None,
            observed_os_source: None,
            observed_os_reason: None,
            status: "online".into(),
            last_seen_at: None,
            created_at: chrono::Utc::now().into(),
            updated_at: chrono::Utc::now().into(),
        }
    }

    fn pares(links: &[NetworkLink]) -> Vec<(i64, i64)> {
        links
            .iter()
            .map(|link| (link.source_device_id, link.target_device_id))
            .collect()
    }

    fn link_ref(source: i64, target: i64, method: &str) -> ExistingLinkRef<'_> {
        ExistingLinkRef {
            source_device_id: source,
            target_device_id: target,
            discovery_method: method,
            confirmed: false,
        }
    }

    #[test]
    fn cada_host_ganha_um_unico_uplink_preferindo_o_roteador() {
        let devices = vec![
            dispositivo(1, "switch", Some(10), None),
            dispositivo(2, "router", Some(10), None),
            dispositivo(3, "switch", Some(10), None),
            dispositivo(4, "server", Some(10), None),
            dispositivo(5, "workstation", Some(10), None),
        ];
        let links = infer_uplinks(&devices, &[]);
        // Antes: 3 infra × 2 hosts = 6 enlaces.
        assert_eq!(pares(&links), vec![(2, 4), (2, 5)]);
        assert!(links
            .iter()
            .all(|link| link.confidence == 60 && !link.confirmed));
    }

    #[test]
    fn sem_roteador_vence_o_switch_de_menor_id() {
        let devices = vec![
            dispositivo(8, "switch", Some(10), None),
            dispositivo(3, "unmanaged_switch", Some(10), None),
            dispositivo(4, "server", Some(10), None),
        ];
        assert_eq!(pares(&infer_uplinks(&devices, &[])), vec![(3, 4)]);
    }

    #[test]
    fn parent_id_da_mesma_rede_e_o_uplink_escolhido() {
        let devices = vec![
            dispositivo(1, "router", Some(10), None),
            dispositivo(2, "switch", Some(10), None),
            dispositivo(4, "server", Some(10), Some(2)),
        ];
        assert_eq!(pares(&infer_uplinks(&devices, &[])), vec![(2, 4)]);
    }

    #[test]
    fn parent_id_fora_da_rede_dispensa_a_inferencia() {
        let devices = vec![
            dispositivo(1, "router", Some(10), None),
            dispositivo(4, "server", Some(10), Some(99)),
        ];
        assert!(infer_uplinks(&devices, &[]).is_empty());
    }

    #[test]
    fn par_ja_ligado_nao_e_duplicado_em_nenhum_sentido() {
        let devices = vec![
            dispositivo(1, "router", Some(10), None),
            dispositivo(4, "server", Some(10), None),
        ];
        let ligados = vec![link_ref(4, 1, "lldp")];
        assert!(infer_uplinks(&devices, &ligados).is_empty());
    }

    #[test]
    fn redes_diferentes_nao_se_misturam_e_sem_rede_nao_infere() {
        let devices = vec![
            dispositivo(1, "router", Some(10), None),
            dispositivo(2, "router", Some(20), None),
            dispositivo(3, "server", Some(20), None),
            dispositivo(4, "server", None, None),
        ];
        assert_eq!(pares(&infer_uplinks(&devices, &[])), vec![(2, 3)]);
    }

    #[test]
    fn infraestrutura_nao_recebe_uplink_inferido() {
        let devices = vec![
            dispositivo(1, "router", Some(10), None),
            dispositivo(2, "switch", Some(10), None),
        ];
        assert!(infer_uplinks(&devices, &[]).is_empty());
    }

    #[test]
    fn host_ja_ligado_ao_switch_por_fdb_nao_ganha_enlace_inferido_para_o_roteador() {
        let devices = vec![
            dispositivo(1, "router", Some(10), None),
            dispositivo(2, "switch", Some(10), None),
            dispositivo(3, "server", Some(10), None),
            dispositivo(4, "workstation", Some(10), None),
        ];
        // Servidor (3) já está ligado ao Switch (2) via mac_fdb/LLDP: não pode
        // receber um segundo enlace inferido para o Roteador (1).
        let existing = vec![link_ref(2, 3, FDB_METHOD)];
        assert_eq!(pares(&infer_uplinks(&devices, &existing)), vec![(1, 4)]);
    }

    #[test]
    fn enlace_manual_ou_lldp_entre_servidor_e_nas_nao_suprime_uplink_inferido() {
        // Regressão M7: dois dispositivos finais ligados entre si (manual ou LLDP)
        // na mesma sub-rede NÃO fornecem uplink um ao outro e ambos continuam
        // recebendo uplink inferido até o roteador (sem virar ilha isolada).
        let devices = vec![
            dispositivo(1, "router", Some(10), None),
            dispositivo(2, "server", Some(10), None),
            dispositivo(3, "storage", Some(10), None),
        ];
        for method in ["user_defined", "lldp", "cdp"] {
            let existing = vec![ExistingLinkRef {
                source_device_id: 2,
                target_device_id: 3,
                discovery_method: method,
                confirmed: method == "user_defined",
            }];
            assert_eq!(
                pares(&infer_uplinks(&devices, &existing)),
                vec![(1, 2), (1, 3)],
                "método {method} entre dois hosts não pode suprir uplink"
            );
        }
    }

    #[test]
    fn ap_e_bridge_fdb_fornecem_uplink_para_o_destino_sem_isolar_o_observador() {
        let devices = vec![
            dispositivo(1, "router", Some(10), None),
            dispositivo(2, "ap", Some(10), None),
            dispositivo(3, "workstation", Some(10), None),
            dispositivo(4, "server", Some(10), None),
            dispositivo(5, "printer", Some(10), None),
        ];
        let existing = vec![
            // AP (2) vê Notebook (3) via mac_fdb: Notebook tem uplink no AP,
            // mas o AP continua precisando de uplink inferido para o Roteador (1).
            link_ref(2, 3, FDB_METHOD),
            // Servidor Linux com bridge (4) observa Impressora (5) via mac_fdb:
            // Impressora tem uplink no servidor, mas o servidor continua ligado ao roteador.
            link_ref(4, 5, FDB_METHOD),
        ];
        assert_eq!(
            pares(&infer_uplinks(&devices, &existing)),
            vec![(1, 2), (1, 4)]
        );
    }
}
