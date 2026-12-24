//! Trocar o identificador de uma aplicação que já tem imagens no registry
//! (ADR 022): as imagens vão junto, o nome antigo continua servindo para
//! baixar e a coleta não apaga o que está no ar.

use backend::app::App;
use base64::Engine;
use loco_rs::{app::AppContext, testing::prelude::*};
use netmonitor_core::{
    models::{
        deploy_applications, deploy_runs, deploy_targets, image_update_checks, probes,
        registry_repositories,
    },
    roles::Role,
    shared::transaction::begin_write,
};
use netmonitor_servers::{
    deploys::images::ImageStore,
    image_updates::{checker, settings as image_settings},
};
use netmonitor_servers_registry::{
    auth, catalog, digest::Digest, manifest, namespace, retention, settings, tokens, Registry,
};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde_json::{json, Value};
use serial_test::serial;

use super::prepare_data::{auth_header, session_with_role};

const INTERNAL: &str = "10.8.0.5";
const HOST: &str = "10.8.0.1:3333";

fn body(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

fn commit(digit: char) -> String {
    digit.to_string().repeat(40)
}

/// Uma versão no repositório, com a tag do commit.
async fn version(ctx: &AppContext, repository_id: i64, tag: &str) -> String {
    let config = Digest::of(tag.as_bytes());
    catalog::link_blob(&ctx.db, repository_id, &config, 10)
        .await
        .expect("camada");
    let content = json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": config.to_string(), "size": 10},
        "layers": []
    })
    .to_string();
    let parsed = manifest::parse(content.as_bytes(), None).expect("manifest");
    catalog::put_manifest(
        &ctx.db,
        repository_id,
        &content,
        &parsed,
        &catalog::Push::default(),
    )
    .await
    .expect("versão");
    let digest = Digest::of(content.as_bytes());
    catalog::set_tag(&ctx.db, repository_id, tag, &digest)
        .await
        .expect("tag");
    digest.to_string()
}

/// A aplicação `loja`, com a versão `live` no ar num alvo.
async fn application(ctx: &AppContext, live: &str) -> deploy_applications::Model {
    let agent = probes::ActiveModel {
        name: Set("Servidor A".into()),
        token_hash: Set("hash-identificador".into()),
        status: Set("offline".into()),
        configuration: Set(Some(json!({ "role": "agent" }))),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("agente");
    let app = deploy_applications::ActiveModel {
        name: Set("Loja".into()),
        slug: Set("loja".into()),
        repository: Set("acme/loja".into()),
        compose_files: Set(json!(["docker-compose.yml"])),
        image_tag_variable: Set("IMAGE_TAG".into()),
        images: Set(json!([{ "name": "api", "dockerfile": "Dockerfile", "context": ".", "reference": "ghcr.io/acme/api" }])),
        rollout: Set("parallel".into()),
        builder: Set("netmonitor".into()),
        build_args: Set(json!([])),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("aplicação");
    let target = deploy_targets::ActiveModel {
        application_id: Set(app.id),
        name: Set("Produção".into()),
        probe_id: Set(Some(agent.id)),
        project: Set("loja".into()),
        reference: Set("main".into()),
        requires_approval: Set(false),
        wait_timeout_secs: Set(180),
        auto_rollback: Set(true),
        keep_images: Set(0),
        enabled: Set(true),
        position: Set(0),
        vulnerability_policy: Set("warn".into()),
        require_provenance: Set(false),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("alvo");
    deploy_runs::ActiveModel {
        application_id: Set(app.id),
        target_id: Set(target.id),
        trigger: Set("manual".into()),
        status: Set("succeeded".into()),
        commit_sha: Set(live.into()),
        image_tag: Set(live.into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("deploy no ar");
    image_update_checks::ActiveModel {
        probe_id: Set(agent.id),
        container_name: Set("loja-api".into()),
        container_id: Set("cid".into()),
        image: Set(format!("{HOST}/loja/api:main")),
        image_canonical: Set(format!("{HOST}/loja/api:main")),
        registry: Set(HOST.into()),
        local_image_id: Set("sha256:local".into()),
        status: Set("up_to_date".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .expect("container");
    app
}

#[tokio::test]
#[serial]
async fn trocar_o_identificador_leva_as_imagens_e_mantem_o_nome_antigo_para_baixar() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        image_settings::save(
            &ctx.db,
            &image_settings::ImageUpdateSettings {
                internal_registry_hosts: vec![HOST.into()],
                ..Default::default()
            },
        )
        .await
        .expect("endereço do registry");
        let live = commit('a');
        let app = application(&ctx, &live).await;
        let repo = catalog::ensure_repository(&ctx.db, "loja/api", Some(app.id))
            .await
            .expect("repositório");
        let running = version(&ctx, repo.id, &live).await;
        version(&ctx, repo.id, &commit('b')).await;
        let newest = version(&ctx, repo.id, &commit('c')).await;
        catalog::set_tag(&ctx.db, repo.id, "main", &newest.parse().unwrap())
            .await
            .expect("tag móvel");

        // Um token criado para o nome de hoje.
        let created = request
            .post("/api/registry/tokens")
            .json(&json!({
                "name": "notebook", "days": 30,
                "scope": { "repositories": ["loja/*"], "actions": ["pull", "push", "delete"] }
            }))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let secret = body(&created.text())["secret"].as_str().unwrap().to_owned();

        // A prévia diz o que muda e quem usa o nome antigo.
        let route = format!("/api/deploys/applications/{}/identifier", app.id);
        let preview = request.get(&format!("{route}?slug=mercado")).await;
        assert_eq!(preview.status_code(), 200, "{}", preview.text());
        let preview = body(&preview.text());
        assert_eq!(
            preview["repositories"],
            json!([{ "from": "loja/api", "to": "mercado/api" }])
        );
        assert_eq!(preview["containers"][0]["container"], "loja-api");
        assert_eq!(preview["containers"][0]["host"], "Servidor A");
        assert_eq!(preview["containersKnown"], true);

        // A edição comum não troca o identificador (deixaria as imagens para trás).
        let edited = request
            .put(&format!("/api/deploys/applications/{}", app.id))
            .json(&json!({
                "name": "Loja", "slug": "mercado", "repository": "acme/loja",
                "composeFiles": ["docker-compose.yml"], "imageTagVariable": "IMAGE_TAG", "rollout": "parallel", "buildArgs": [],
                "images": [], "credentialId": null, "githubConnectionId": null, "buildProbeId": null
            }))
            .await;
        assert_eq!(edited.status_code(), 409, "{}", edited.text());

        let changed = request.put(&route).json(&json!({ "slug": "mercado" })).await;
        assert_eq!(changed.status_code(), 200, "{}", changed.text());
        let moved = registry_repositories::Entity::find_by_id(repo.id)
            .one(&ctx.db)
            .await
            .expect("consulta")
            .expect("o mesmo repositório");
        assert_eq!(moved.name, "mercado/api");

        // Quem leu o identificador antes da troca (deploy, compilação) acha a
        // imagem pelos dois nomes; a verificação de atualização também.
        for name in ["loja/api", "mercado/api"] {
            let (digest, _) = Registry
                .find(&ctx, name, &live)
                .await
                .expect("consulta")
                .expect("imagem");
            assert_eq!(digest, running, "{name}");
            let remote = checker::resolve_internal_digest(&ctx, name, "main")
                .await
                .expect("digest");
            assert_eq!(remote.digest, newest, "{name}");
        }

        // A coleta poupa a versão no ar, agora protegida pelo nome novo.
        settings::save(
            &ctx.db,
            &settings::Settings {
                keep_versions: 1,
                ..Default::default()
            },
        )
        .await
        .expect("retenção");
        retention::collect(&ctx).await.expect("coleta");
        for (digit, kept) in [('a', true), ('b', false), ('c', true)] {
            let found = catalog::resolve(&ctx.db, repo.id, &commit(digit))
                .await
                .expect("consulta");
            assert_eq!(found.is_some(), kept, "{digit}");
        }

        // Pelo Docker, com o token de antes: baixa pelos dois nomes, envia e
        // apaga só pelo novo. A sessão do painel não vai junto (`clear_headers`).
        let basic = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("operator:{secret}"))
        );
        for (name, writable) in [("loja/api", false), ("mercado/api", true)] {
            let issued = request
                .get(&format!("/v2/token?scope=repository:{name}:pull,push,delete"))
                .clear_headers()
                .add_header("Authorization", basic.clone())
                .add_header("x-forwarded-for", INTERNAL)
                .await;
            let bearer = body(&issued.text())["token"].as_str().unwrap().to_owned();
            let (header, bearer) = auth_header(&bearer);
            let pulled = request
                .get(&format!("/v2/{name}/manifests/{live}"))
                .clear_headers()
                .add_header(header.clone(), bearer.clone())
                .add_header("x-forwarded-for", INTERNAL)
                .await;
            assert_eq!(pulled.status_code(), 200, "{name}: {}", pulled.text());
            let push = request
                .post(&format!("/v2/{name}/blobs/uploads/"))
                .clear_headers()
                .add_header(header.clone(), bearer.clone())
                .add_header("x-forwarded-for", INTERNAL)
                .await;
            assert_eq!(push.status_code(), if writable { 202 } else { 409 }, "{name}");
            let removed = request
                .delete(&format!("/v2/{name}/manifests/{running}"))
                .clear_headers()
                .add_header(header, bearer)
                .add_header("x-forwarded-for", INTERNAL)
                .await;
            // Pelo novo também não: a versão está no ar.
            assert_eq!(removed.status_code(), 409, "{name}: {}", removed.text());
            assert_eq!(removed.text().contains("agora se chama"), !writable);
        }

        // O nome antigo aparece com quem o usa; liberado, deixa de baixar.
        let overview = body(&request.get("/api/registry").await.text());
        let aliases = &overview["aliases"];
        assert_eq!(aliases[0]["namespace"], "loja");
        assert_eq!(aliases[0]["target"], "mercado");
        assert_eq!(aliases[0]["containers"][0]["container"], "loja-api");
        let alias = format!("/api/registry/aliases/{}", aliases[0]["id"]);
        let affected = request.get(&format!("{alias}/tokens")).await;
        assert_eq!(affected.status_code(), 200, "{}", affected.text());
        let affected = body(&affected.text());
        assert_eq!(affected[0]["name"], "notebook");
        assert_eq!(affected[0]["from"], json!(["loja/*"]));
        assert_eq!(affected[0]["to"], json!(["mercado/*"]));
        let released = request.delete(&alias).await;
        assert_eq!(released.status_code(), 204, "{}", released.text());
        // O token segue nas mesmas imagens, e não nas de quem adotar `loja`.
        let token = tokens::list(&ctx.db, None).await.expect("tokens").remove(0);
        assert_eq!(tokens::scope_of(&token).repositories, ["mercado/*"]);
        catalog::ensure_repository(&ctx.db, "loja/api", None)
            .await
            .expect("outro projeto adota o nome");
        let foreign = request
            .get("/v2/token?scope=repository:loja/api:pull,push")
            .clear_headers()
            .add_header("Authorization", basic)
            .add_header("x-forwarded-for", INTERNAL)
            .await;
        let claims = auth::verify(body(&foreign.text())["token"].as_str().unwrap()).unwrap();
        assert!(claims.access.is_empty(), "{:?}", claims.access);
        assert!(Registry
            // O `loja/api` de agora é o outro projeto, ainda sem imagem.
            .find(&ctx, "loja/api", &live)
            .await
            .expect("consulta")
            .is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn operador_ve_a_previa_mas_nao_troca_nem_libera() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Operator).await;
        let app = application(&ctx, &commit('a')).await;
        let route = format!("/api/deploys/applications/{}/identifier", app.id);
        let preview = request.get(&format!("{route}?slug=mercado")).await;
        assert_eq!(preview.status_code(), 200, "{}", preview.text());
        assert_eq!(body(&preview.text())["containersKnown"], false);
        let changed = request
            .put(&route)
            .json(&json!({ "slug": "mercado" }))
            .await;
        assert_eq!(changed.status_code(), 403);
        let affected = request.get("/api/registry/aliases/1/tokens").await;
        assert_eq!(affected.status_code(), 403);
        let released = request.delete("/api/registry/aliases/1").await;
        assert_eq!(released.status_code(), 403);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn namespace_ocupado_e_recusado_e_a_sobra_de_um_envio_e_recolhida() {
    request_with_config::<App, _, _>(RequestConfig::default(), |mut request, ctx| async move {
        session_with_role(&mut request, &ctx, Role::Admin).await;
        let app = application(&ctx, &commit('a')).await;
        for name in ["loja/api", "ferramentas/cli"] {
            catalog::ensure_repository(&ctx.db, name, None)
                .await
                .expect("repositório");
        }
        let route = format!("/api/deploys/applications/{}/identifier", app.id);
        let refused = request
            .put(&route)
            .json(&json!({ "slug": "ferramentas" }))
            .await;
        assert_eq!(refused.status_code(), 409, "{}", refused.text());
        // Nada mudou pela metade.
        assert!(registry_repositories::by_name(&ctx.db, "loja/api")
            .await
            .expect("consulta")
            .is_some());

        // Um envio que criou `loja/web` enquanto a troca era confirmada.
        let txn = begin_write(&ctx.db).await.expect("troca");
        namespace::rename(&txn, "loja", "mercado")
            .await
            .expect("nomes");
        txn.commit().await.expect("troca confirmada");
        catalog::ensure_repository(&ctx.db, "loja/web", None)
            .await
            .expect("envio em andamento");
        namespace::sweep(&ctx.db, "loja", "mercado")
            .await
            .expect("sobra recolhida");
        for (name, exists) in [
            ("loja/web", false),
            ("mercado/web", true),
            ("mercado/api", true),
        ] {
            assert_eq!(
                registry_repositories::by_name(&ctx.db, name)
                    .await
                    .expect("consulta")
                    .is_some(),
                exists,
                "{name}"
            );
        }
    })
    .await;
}
