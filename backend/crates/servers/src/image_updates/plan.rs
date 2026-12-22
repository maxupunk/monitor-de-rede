//! Decisões puras da atualização de imagens (ADR 030 / ADR 028):
//! * precedência de política (`host` < `project` < `container`) + label soberana;
//! * próxima ação de um run (`Claim`, `Wait`, `Cancel` em falha de lote);
//! * gatilho automático (`should_auto`, com dedupe por digest);
//! * ordenação de lote por `com.docker.compose.depends_on`.
//!
//! Tudo aqui recebe `now` como parâmetro e é testado sem `sleep`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Local, Utc};

use agent_protocol::docker::updates::UPDATE_LABEL;
use netmonitor_core::models::{image_update_checks, image_update_policies, image_update_runs};

use crate::deploys::window::Window;

use super::{check_is_actionable, ModeSource, PolicyScope, RunStatus, RunTrigger, UpdateMode};

/// Política efetiva de um container após aplicar precedência e label soberana.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectivePolicy {
    pub mode: UpdateMode,
    pub source: ModeSource,
    /// Política de banco vencedora (traz janela, aprovação, credencial e repo CI).
    pub policy: Option<image_update_policies::Model>,
}

impl EffectivePolicy {
    /// Janela de manutenção configurada na política vencedora, se houver.
    #[must_use]
    pub fn window(&self) -> Option<Window> {
        let policy = self.policy.as_ref()?;
        Window::from_columns(policy.window_start.as_deref(), policy.window_end.as_deref())
            .ok()
            .flatten()
    }

    #[must_use]
    pub fn requires_approval(&self) -> bool {
        self.policy
            .as_ref()
            .is_some_and(|policy| policy.requires_approval)
    }

    #[must_use]
    pub fn credential_id(&self) -> Option<i64> {
        self.policy.as_ref().and_then(|policy| policy.credential_id)
    }
}

/// Resolve a política efetiva de um container.
///
/// Precedência: `container` > `project` > `host` > `default_mode`.
/// A label `com.netmonitor.update` no container é **soberana** e só restringe:
/// * `"disabled"` → `UpdateMode::Off` (`ModeSource::Label`)
/// * `"notify"` → rebaixa `Auto`/`AutoCi` para `UpdateMode::Notify` (`ModeSource::Label`).
#[must_use]
pub fn effective_policy(
    policies: &[image_update_policies::Model],
    container_name: &str,
    project: Option<&str>,
    labels: &HashMap<String, String>,
    default_mode: UpdateMode,
) -> EffectivePolicy {
    let matched = policies
        .iter()
        .find(|p| p.scope == PolicyScope::Container.as_str() && p.target == container_name)
        .map(|p| (p, ModeSource::Container))
        .or_else(|| {
            project.and_then(|proj| {
                policies
                    .iter()
                    .find(|p| p.scope == PolicyScope::Project.as_str() && p.target == proj)
                    .map(|p| (p, ModeSource::Project))
            })
        })
        .or_else(|| {
            policies
                .iter()
                .find(|p| p.scope == PolicyScope::Host.as_str())
                .map(|p| (p, ModeSource::Host))
        });

    let (mut mode, mut source, policy) = match matched {
        Some((row, src)) => (
            UpdateMode::parse(&row.mode).unwrap_or(default_mode),
            src,
            Some(row.clone()),
        ),
        None => (default_mode, ModeSource::Default, None),
    };

    if let Some(raw_label) = labels.get(UPDATE_LABEL) {
        match raw_label.trim().to_ascii_lowercase().as_str() {
            "disabled" | "false" | "off" => {
                mode = UpdateMode::Off;
                source = ModeSource::Label;
            }
            "notify" => {
                if matches!(mode, UpdateMode::Auto | UpdateMode::AutoCi) {
                    mode = UpdateMode::Notify;
                    source = ModeSource::Label;
                }
            }
            _ => {}
        }
    }

    EffectivePolicy {
        mode,
        source,
        policy,
    }
}

/// A label soberana gravada na última verificação de `check`.
#[must_use]
pub fn recorded_labels(check: &image_update_checks::Model) -> HashMap<String, String> {
    check
        .update_label
        .iter()
        .map(|value| (UPDATE_LABEL.to_string(), value.clone()))
        .collect()
}

/// Estado inicial de um run automático (CI, agenda ou push no registry próprio).
#[must_use]
pub fn initial_auto_status(
    requires_approval: bool,
    window: Option<Window>,
    local_now: DateTime<Local>,
) -> (RunStatus, Option<DateTime<Utc>>) {
    if requires_approval {
        return (RunStatus::AwaitingApproval, None);
    }
    if let Some(win) = window {
        if !win.contains(local_now.time()) {
            let next = win.next_opening(local_now).with_timezone(&Utc);
            return (RunStatus::Scheduled, Some(next));
        }
    }
    (RunStatus::Queued, None)
}

/// O que o despachante deve fazer com um run vivo neste ciclo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextAction {
    /// Pronto para reivindicação atômica (`queued` → `running`).
    Claim,
    /// Aguarda aprovação, predecessor no lote ou abertura da janela.
    Wait { until: Option<DateTime<Utc>> },
    /// Um predecessor do lote falhou: cancelar os seguintes.
    Cancel { reason: String },
}

/// Decide a próxima ação para `run` no instante `now` / `local_now`.
#[must_use]
pub fn next_action(
    run: &image_update_runs::Model,
    now: DateTime<Utc>,
    local_now: DateTime<Local>,
    window: Option<Window>,
    batch_runs: &[image_update_runs::Model],
) -> NextAction {
    let status = RunStatus::parse(&run.status).unwrap_or(RunStatus::Failed);
    if status == RunStatus::AwaitingApproval {
        return NextAction::Wait { until: None };
    }
    if !matches!(status, RunStatus::Queued | RunStatus::Scheduled) {
        return NextAction::Wait { until: None };
    }

    // Ordem do lote: todos os anteriores precisam ter terminado em
    // `succeeded` ou `unchanged`; qualquer falha cancela os seguintes.
    if run.batch_id.is_some() {
        for other in batch_runs {
            let is_before = other.position < run.position
                || (other.position == run.position && other.id < run.id);
            if !is_before {
                continue;
            }
            match RunStatus::parse(&other.status) {
                Ok(RunStatus::Succeeded | RunStatus::Unchanged) => {}
                Ok(
                    RunStatus::Failed
                    | RunStatus::RolledBack
                    | RunStatus::Cancelled
                    | RunStatus::Superseded,
                ) => {
                    return NextAction::Cancel {
                        reason: format!(
                            "Lote interrompido: '{}' não foi atualizado",
                            other.container_name
                        ),
                    };
                }
                _ => return NextAction::Wait { until: None },
            }
        }
    }

    // Manual e reversão rodam imediatamente (não respeitam janela automática).
    let trigger = RunTrigger::parse(&run.trigger).unwrap_or(RunTrigger::Manual);
    if matches!(trigger, RunTrigger::Manual | RunTrigger::Revert) {
        return NextAction::Claim;
    }

    if let Some(not_before) = run.not_before {
        let not_before_utc = not_before.with_timezone(&Utc);
        if not_before_utc > now {
            return NextAction::Wait {
                until: Some(not_before_utc),
            };
        }
    }

    if let Some(win) = window {
        if !win.contains(local_now.time()) {
            let next = win.next_opening(local_now).with_timezone(&Utc);
            return NextAction::Wait { until: Some(next) };
        }
    }

    NextAction::Claim
}

/// Deve agendar atualização automática para `check` (modo `auto`, com dedupe
/// pelo digest remoto)?
#[must_use]
pub fn should_auto(
    check: &image_update_checks::Model,
    policy: &EffectivePolicy,
    existing_runs: &[image_update_runs::Model],
) -> bool {
    if policy.mode != UpdateMode::Auto {
        return false;
    }
    if !check_is_actionable(check) {
        return false;
    }
    let Some(remote_digest) = check.remote_digest.as_deref() else {
        return false;
    };
    !has_active_or_same_digest_run(
        existing_runs,
        check.probe_id,
        &check.container_name,
        remote_digest,
    )
}

/// O que fazer com um pedido automático que chega de fora (aviso do CI, push
/// no registry próprio).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutomaticRequest {
    /// Não cria, com o motivo para quem pediu.
    Skip(&'static str),
    /// Cria e encerra as que esperavam por uma versão mais antiga.
    Create { superseded: Vec<i64> },
}

/// Decide um pedido automático diante das execuções do container, da mais
/// nova para a mais antiga. Uma falha anterior não impede: o aviso é um pedido
/// explícito, e quem reenvia quer tentar de novo.
#[must_use]
pub fn automatic_request(
    recent: &[image_update_runs::Model],
    expected_digest: Option<&str>,
) -> AutomaticRequest {
    let mut superseded = Vec::new();
    let mut last_applied = None;
    for run in recent {
        let trigger = RunTrigger::parse(&run.trigger).unwrap_or(RunTrigger::Manual);
        let same =
            trigger != RunTrigger::Revert && run.expected_digest.as_deref() == expected_digest;
        match RunStatus::parse(&run.status) {
            Ok(RunStatus::Running) if same && expected_digest.is_some() => {
                return AutomaticRequest::Skip("esta versão já está sendo aplicada");
            }
            Ok(RunStatus::Queued | RunStatus::Scheduled | RunStatus::AwaitingApproval) => {
                if same {
                    return AutomaticRequest::Skip(
                        "já há uma atualização para esta versão esperando a vez",
                    );
                }
                if !matches!(trigger, RunTrigger::Manual | RunTrigger::Revert) {
                    superseded.push(run.id);
                }
            }
            Ok(RunStatus::Succeeded | RunStatus::Unchanged) if last_applied.is_none() => {
                last_applied = Some(run);
            }
            _ => {}
        }
    }
    let already_applied = expected_digest.is_some()
        && last_applied.is_some_and(|run| {
            run.to_digest.as_deref().or(run.expected_digest.as_deref()) == expected_digest
        });
    if already_applied {
        return AutomaticRequest::Skip("esta versão já foi aplicada");
    }
    AutomaticRequest::Create { superseded }
}

/// Já existe um run ativo ou para o mesmo digest nesse container?
#[must_use]
pub fn has_active_or_same_digest_run(
    existing_runs: &[image_update_runs::Model],
    probe_id: i64,
    container_name: &str,
    target_digest: &str,
) -> bool {
    existing_runs.iter().any(|run| {
        if run.probe_id != probe_id || run.container_name != container_name {
            return false;
        }
        let status = RunStatus::parse(&run.status);
        if status.as_ref().is_ok_and(|status| status.is_live()) {
            return true;
        }
        // Substituída não foi tentada.
        if matches!(status, Ok(RunStatus::Superseded)) {
            return false;
        }
        run.expected_digest.as_deref() == Some(target_digest)
            || run.to_digest.as_deref() == Some(target_digest)
    })
}

/// Extrai os nomes de serviços de `com.docker.compose.depends_on`
/// (`"db:service_healthy:false,redis:service_started:false"`).
#[must_use]
pub fn parse_compose_depends_on(raw: &str) -> Vec<String> {
    raw.split(',')
        .filter_map(|entry| {
            let service = entry.split(':').next()?.trim();
            (!service.is_empty()).then(|| service.to_string())
        })
        .collect()
}

/// Ordena containers de um lote respeitando `depends_on` (topológico) e nome
/// como desempate determinístico (ADR 030 §2.6).
#[must_use]
pub fn order_batch(
    items: &[(String, Option<String>)],
    depends_on: &HashMap<String, Vec<String>>,
) -> Vec<String> {
    let mut service_to_container: HashMap<String, String> = HashMap::new();
    for (name, service) in items {
        if let Some(svc) = service {
            service_to_container.insert(svc.clone(), name.clone());
        }
    }
    let names: BTreeSet<String> = items.iter().map(|(n, _)| n.clone()).collect();
    let mut indegree: BTreeMap<String, usize> = names.iter().map(|n| (n.clone(), 0)).collect();
    let mut dependents: HashMap<String, Vec<String>> = HashMap::new();

    for (name, _) in items {
        if let Some(deps) = depends_on.get(name) {
            let mut seen = BTreeSet::new();
            for dep in deps {
                let target = service_to_container
                    .get(dep)
                    .cloned()
                    .unwrap_or_else(|| dep.clone());
                if target != *name && names.contains(&target) && seen.insert(target.clone()) {
                    *indegree.entry(name.clone()).or_default() += 1;
                    dependents.entry(target).or_default().push(name.clone());
                }
            }
        }
    }

    let mut ready: BTreeSet<String> = indegree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(name, _)| name.clone())
        .collect();
    let mut out = Vec::with_capacity(names.len());

    while let Some(next) = ready.pop_first() {
        out.push(next.clone());
        if let Some(children) = dependents.get(&next) {
            for child in children {
                if let Some(deg) = indegree.get_mut(child) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert(child.clone());
                    }
                }
            }
        }
    }

    // Em caso de ciclo, inclui os restantes em ordem alfabética.
    if out.len() < names.len() {
        for name in names {
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// Põe os containers de um lote na ordem de execução: por projeto e, em cada
/// um, as dependências primeiro.
#[must_use]
pub fn order_checks(checks: Vec<image_update_checks::Model>) -> Vec<image_update_checks::Model> {
    let mut projects: BTreeMap<Option<String>, Vec<image_update_checks::Model>> = BTreeMap::new();
    for check in checks {
        projects
            .entry(check.project.clone())
            .or_default()
            .push(check);
    }
    projects
        .into_values()
        .flat_map(|mut checks| {
            let items: Vec<(String, Option<String>)> = checks
                .iter()
                .map(|check| (check.container_name.clone(), check.service.clone()))
                .collect();
            let depends_on = checks
                .iter()
                .filter_map(|check| {
                    let raw = check.depends_on.as_deref()?;
                    Some((check.container_name.clone(), parse_compose_depends_on(raw)))
                })
                .collect();
            let order = order_batch(&items, &depends_on);
            checks.sort_by_key(|check| order.iter().position(|name| *name == check.container_name));
            checks
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::image_updates::CheckStatus;

    fn ts(hour: u32, min: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 7, hour, min, 0)
            .single()
            .expect("ts")
    }

    fn local_at(hour: u32, min: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 12, 7, hour, min, 0)
            .single()
            .expect("local")
    }

    fn policy(scope: PolicyScope, target: &str, mode: UpdateMode) -> image_update_policies::Model {
        let now = ts(0, 0).into();
        image_update_policies::Model {
            id: 1,
            probe_id: 10,
            scope: scope.as_str().into(),
            target: target.into(),
            mode: mode.as_str().into(),
            github_repository: None,
            github_ref: None,
            credential_id: None,
            window_start: None,
            window_end: None,
            requires_approval: false,
            created_by: None,
            created_at: now,
            updated_at: now,
        }
    }

    fn run(id: i64, pos: i32, status: RunStatus, trigger: RunTrigger) -> image_update_runs::Model {
        let now = ts(12, 0).into();
        image_update_runs::Model {
            id,
            probe_id: 10,
            container_name: format!("svc-{id}"),
            project: Some("portal".into()),
            image: "nginx:alpine".into(),
            trigger: trigger.as_str().into(),
            status: status.as_str().into(),
            batch_id: Some("batch-1".into()),
            position: pos,
            from_image_id: None,
            to_image_id: None,
            from_digest: None,
            to_digest: None,
            expected_digest: None,
            revert_to: None,
            requested_by: None,
            github_repository: None,
            github_ref: None,
            commit_sha: None,
            operation_id: None,
            not_before: None,
            approved_by: None,
            error: None,
            log: None,
            started_at: None,
            finished_at: None,
            created_at: now,
            updated_at: now,
        }
    }

    fn check(status: CheckStatus, remote_digest: Option<&str>) -> image_update_checks::Model {
        let now = ts(12, 0).into();
        image_update_checks::Model {
            id: 1,
            probe_id: 10,
            container_name: "web".into(),
            container_id: "cid".into(),
            project: Some("portal".into()),
            service: Some("web".into()),
            image: "nginx:alpine".into(),
            image_canonical: "docker.io/library/nginx:alpine".into(),
            registry: "docker.io".into(),
            local_image_id: "sha256:old".into(),
            local_digest: Some("sha256:old".into()),
            remote_digest: remote_digest.map(ToString::to_string),
            status: status.as_str().into(),
            error: None,
            remote_changed_at: None,
            notified_digest: None,
            checked_at: Some(now),
            update_label: None,
            depends_on: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn precedencia_de_politica_e_label_soberana() {
        let policies = vec![
            policy(PolicyScope::Host, "", UpdateMode::Notify),
            policy(PolicyScope::Project, "portal", UpdateMode::Auto),
            policy(PolicyScope::Container, "api", UpdateMode::AutoCi),
        ];
        let empty = HashMap::new();

        // Container vence project e host.
        let eff = effective_policy(&policies, "api", Some("portal"), &empty, UpdateMode::Off);
        assert_eq!(eff.mode, UpdateMode::AutoCi);
        assert_eq!(eff.source, ModeSource::Container);

        // Project vence host.
        let eff = effective_policy(&policies, "web", Some("portal"), &empty, UpdateMode::Off);
        assert_eq!(eff.mode, UpdateMode::Auto);
        assert_eq!(eff.source, ModeSource::Project);

        // Host vence default.
        let eff = effective_policy(&policies, "other", None, &empty, UpdateMode::Off);
        assert_eq!(eff.mode, UpdateMode::Notify);
        assert_eq!(eff.source, ModeSource::Host);

        // Label `disabled` é soberana sobre `auto`.
        let disabled = HashMap::from([(UPDATE_LABEL.to_string(), "disabled".to_string())]);
        let eff = effective_policy(
            &policies,
            "web",
            Some("portal"),
            &disabled,
            UpdateMode::Auto,
        );
        assert_eq!(eff.mode, UpdateMode::Off);
        assert_eq!(eff.source, ModeSource::Label);

        // Label `notify` limita `auto`/`auto_ci`, mas não amplia `off`.
        let notify = HashMap::from([(UPDATE_LABEL.to_string(), "notify".to_string())]);
        let eff = effective_policy(&policies, "web", Some("portal"), &notify, UpdateMode::Auto);
        assert_eq!(eff.mode, UpdateMode::Notify);
        assert_eq!(eff.source, ModeSource::Label);

        let eff_off = effective_policy(&[], "web", None, &notify, UpdateMode::Off);
        assert_eq!(eff_off.mode, UpdateMode::Off);
        assert_eq!(eff_off.source, ModeSource::Default);
    }

    #[test]
    fn next_action_respeita_aprovacao_janela_e_falha_no_lote() {
        let window = Window::from_columns(Some("23:00"), Some("05:00"))
            .expect("ok")
            .expect("win");

        // Aprovação pendente espera.
        let awaiting = run(1, 0, RunStatus::AwaitingApproval, RunTrigger::Ci);
        assert_eq!(
            next_action(&awaiting, ts(23, 30), local_at(23, 30), Some(window), &[]),
            NextAction::Wait { until: None }
        );

        // Fora da janela: agenda para abertura; dentro da janela: Claim.
        let auto_run = run(1, 0, RunStatus::Queued, RunTrigger::Schedule);
        assert!(matches!(
            next_action(&auto_run, ts(14, 0), local_at(14, 0), Some(window), &[]),
            NextAction::Wait { until: Some(_) }
        ));
        assert_eq!(
            next_action(&auto_run, ts(23, 30), local_at(23, 30), Some(window), &[]),
            NextAction::Claim
        );

        // Lote: predecessor rodando → Wait; predecessor falhou → Cancel; predecessor ok → Claim.
        let first_running = run(1, 0, RunStatus::Running, RunTrigger::Manual);
        let second = run(2, 1, RunStatus::Queued, RunTrigger::Manual);
        assert_eq!(
            next_action(
                &second,
                ts(12, 0),
                local_at(12, 0),
                None,
                &[first_running, second.clone()]
            ),
            NextAction::Wait { until: None }
        );

        let first_failed = run(1, 0, RunStatus::RolledBack, RunTrigger::Manual);
        assert!(matches!(
            next_action(
                &second,
                ts(12, 0),
                local_at(12, 0),
                None,
                &[first_failed, second.clone()]
            ),
            NextAction::Cancel { .. }
        ));

        let first_ok = run(1, 0, RunStatus::Succeeded, RunTrigger::Manual);
        assert_eq!(
            next_action(
                &second,
                ts(12, 0),
                local_at(12, 0),
                None,
                &[first_ok, second.clone()]
            ),
            NextAction::Claim
        );
    }

    #[test]
    fn should_auto_deduplica_por_digest() {
        let digest = format!("sha256:{}", "d".repeat(64));
        let eff = EffectivePolicy {
            mode: UpdateMode::Auto,
            source: ModeSource::Project,
            policy: None,
        };
        let chk = check(CheckStatus::UpdateAvailable, Some(&digest));
        assert!(should_auto(&chk, &eff, &[]));

        // Já houve tentativa com o mesmo digest → não repete.
        let mut prev = run(1, 0, RunStatus::Failed, RunTrigger::Schedule);
        prev.container_name = "web".into();
        prev.expected_digest = Some(digest.clone());
        assert!(!should_auto(&chk, &eff, &[prev]));

        // Digest novo → agenda novamente.
        let newer = check(
            CheckStatus::UpdateAvailable,
            Some(&format!("sha256:{}", "e".repeat(64))),
        );
        let mut prev2 = run(2, 0, RunStatus::Succeeded, RunTrigger::Schedule);
        prev2.container_name = "web".into();
        prev2.to_digest = Some(digest);
        assert!(should_auto(&newer, &eff, &[prev2]));
    }

    #[test]
    fn ordenacao_de_lote_respeita_depends_on() {
        let items = vec![
            ("portal-web".into(), Some("web".into())),
            ("portal-api".into(), Some("api".into())),
            ("portal-db".into(), Some("db".into())),
        ];
        let deps = HashMap::from([
            (
                "portal-web".into(),
                parse_compose_depends_on("api:service_started:false"),
            ),
            (
                "portal-api".into(),
                parse_compose_depends_on("db:service_healthy:false"),
            ),
        ]);
        assert_eq!(
            order_batch(&items, &deps),
            vec!["portal-db", "portal-api", "portal-web"]
        );
    }

    #[test]
    fn pedido_novo_do_ci_substitui_o_que_esperava_versao_antiga() {
        let digest = |c: &str| format!("sha256:{}", c.repeat(64));
        let (old, new) = (digest("a"), digest("b"));
        let waiting = |id, trigger, expected: &str| {
            let mut run = run(id, 0, RunStatus::AwaitingApproval, trigger);
            run.expected_digest = Some(expected.into());
            run
        };
        assert_eq!(
            automatic_request(
                &[
                    waiting(3, RunTrigger::Manual, &old),
                    waiting(2, RunTrigger::Ci, &old)
                ],
                Some(&new)
            ),
            AutomaticRequest::Create {
                superseded: vec![2]
            },
            "o pedido manual é do operador"
        );
        assert!(matches!(
            automatic_request(&[waiting(2, RunTrigger::Ci, &new)], Some(&new)),
            AutomaticRequest::Skip(_)
        ));
    }

    #[test]
    fn aviso_repetido_tenta_de_novo_depois_de_falha_mas_nao_de_sucesso() {
        let digest = format!("sha256:{}", "b".repeat(64));
        let ended = |status| {
            let mut run = run(1, 0, status, RunTrigger::Ci);
            run.expected_digest = Some(digest.clone());
            run
        };
        for status in [
            RunStatus::Failed,
            RunStatus::RolledBack,
            RunStatus::Superseded,
            RunStatus::Cancelled,
        ] {
            assert_eq!(
                automatic_request(&[ended(status)], Some(&digest)),
                AutomaticRequest::Create { superseded: vec![] },
                "{status:?}"
            );
        }
        for status in [RunStatus::Succeeded, RunStatus::Running] {
            assert!(
                matches!(
                    automatic_request(&[ended(status)], Some(&digest)),
                    AutomaticRequest::Skip(_)
                ),
                "{status:?}"
            );
        }
    }

    #[test]
    fn lote_sobe_as_dependencias_primeiro_em_cada_projeto() {
        let item = |project: &str, name: &str, service: &str, depends: Option<&str>| {
            let mut item = check(CheckStatus::UpdateAvailable, None);
            item.project = Some(project.into());
            item.container_name = name.into();
            item.service = Some(service.into());
            item.depends_on = depends.map(Into::into);
            item
        };
        let ordered = order_checks(vec![
            item("b", "b-api", "api", Some("db:service_healthy:false")),
            item("b", "b-db", "db", None),
            item("a", "a-api", "api", Some("db:service_healthy:false")),
            item("a", "a-db", "db", None),
        ]);
        let names: Vec<&str> = ordered.iter().map(|c| c.container_name.as_str()).collect();
        assert_eq!(names, ["a-db", "a-api", "b-db", "b-api"]);
    }
}
