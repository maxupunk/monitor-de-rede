//! O que o container herdou da imagem antiga, separado do que o operador
//! pediu.
//!
//! O `Config` do `inspect` já é a fusão dos dois. Recriar com ele por inteiro
//! prenderia o container novo ao `CMD`, ao `ENV` e ao healthcheck da versão
//! antiga.

use agent_protocol::docker::DockerError;
use serde_json::{Map, Value};

use super::transfers::synthesis::{differs, own_environment};

/// Campos simples que a Engine preenche com os da imagem quando faltam.
const INHERITED_FIELDS: [&str; 7] = [
    "Healthcheck",
    "OnBuild",
    "Shell",
    "StopSignal",
    "User",
    "WorkingDir",
    "ArgsEscaped",
];
/// Mapas que a Engine soma aos da imagem, chave a chave.
const INHERITED_MAPS: [&str; 3] = ["ExposedPorts", "Labels", "Volumes"];

/// Tira de `Config` (dentro de `inspect`) o que veio da `image` antiga.
///
/// # Errors
///
/// `Engine` quando o `inspect` vem sem `Config`.
pub(super) fn own_config(
    inspect: &Value,
    image: &Value,
) -> Result<Map<String, Value>, DockerError> {
    let mut config = inspect
        .get("Config")
        .and_then(Value::as_object)
        .cloned()
        .ok_or(DockerError::Engine)?;
    let inherited =
        |field: &str| differs(inspect, Some(image), &format!("/Config/{field}")).is_none();

    // Com `Entrypoint` próprio a Engine ignora o `Cmd` da imagem: o `Cmd`
    // igual ao dela foi pedido assim e precisa ir junto.
    if inherited("Entrypoint") {
        if inherited("Cmd") {
            config.remove("Cmd");
        }
        config.remove("Entrypoint");
    }
    for field in INHERITED_FIELDS {
        if inherited(field) {
            config.remove(field);
        }
    }

    let env = own_environment(inspect, Some(image))
        .into_iter()
        .map(|(key, value)| Value::String(format!("{key}={value}")))
        .collect();
    config.insert("Env".into(), Value::Array(env));

    for field in INHERITED_MAPS {
        let defaults = image
            .pointer(&format!("/Config/{field}"))
            .and_then(Value::as_object);
        if let (Some(own), Some(defaults)) = (
            config.get_mut(field).and_then(Value::as_object_mut),
            defaults,
        ) {
            own.retain(|key, value| {
                defaults.get(key) != Some(value)
                    || (field == "ExposedPorts" && is_published(inspect, key))
            });
        }
    }
    Ok(config)
}

/// A porta publicada pelo operador continua exposta mesmo que a imagem nova
/// deixe de declará-la.
fn is_published(inspect: &Value, port: &str) -> bool {
    inspect
        .pointer("/HostConfig/PortBindings")
        .and_then(Value::as_object)
        .is_some_and(|bindings| bindings.contains_key(port))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn image() -> Value {
        json!({ "Config": {
            "Env": ["PATH=/usr/bin", "NGINX_VERSION=1.26"],
            "Cmd": ["nginx"],
            "Entrypoint": ["/entrypoint.sh"],
            "Healthcheck": { "Test": ["CMD", "velho"] },
            "ExposedPorts": { "80/tcp": {}, "443/tcp": {} },
            "Labels": { "org.opencontainers.image.version": "1.26" },
            "WorkingDir": "/app"
        }})
    }

    #[test]
    fn o_que_e_da_imagem_antiga_sai_e_o_do_operador_fica() {
        let mut inspect = image();
        inspect["Config"]["Env"] = json!([
            "PATH=/usr/bin",
            "NGINX_VERSION=1.26",
            "TZ=America/Sao_Paulo"
        ]);
        inspect["Config"]["Labels"]["com.docker.compose.project"] = json!("portal");
        inspect["Config"]["WorkingDir"] = json!("/outra");
        inspect["HostConfig"] = json!({ "PortBindings": { "80/tcp": [{ "HostPort": "8080" }] } });

        let config = own_config(&inspect, &image()).expect("config");
        assert_eq!(config["Env"], json!(["TZ=America/Sao_Paulo"]));
        for field in ["Cmd", "Entrypoint", "Healthcheck"] {
            assert!(!config.contains_key(field), "{field} é da imagem");
        }
        assert_eq!(config["WorkingDir"], "/outra");
        assert_eq!(
            config["Labels"],
            json!({ "com.docker.compose.project": "portal" })
        );
        assert_eq!(config["ExposedPorts"], json!({ "80/tcp": {} }));
    }

    #[test]
    fn comando_proprio_nao_leva_o_entrypoint_antigo() {
        let mut inspect = image();
        inspect["Config"]["Cmd"] = json!(["nginx-debug"]);
        let config = own_config(&inspect, &image()).expect("config");
        assert_eq!(config["Cmd"], json!(["nginx-debug"]));
        assert!(!config.contains_key("Entrypoint"));
    }

    #[test]
    fn entrypoint_proprio_mantem_o_cmd_mesmo_igual_ao_da_imagem() {
        let mut inspect = image();
        inspect["Config"]["Entrypoint"] = json!(["/meu.sh"]);
        let config = own_config(&inspect, &image()).expect("config");
        assert_eq!(config["Entrypoint"], json!(["/meu.sh"]));
        assert_eq!(config["Cmd"], json!(["nginx"]));
    }
}
