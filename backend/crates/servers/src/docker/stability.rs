//! O container novo ficou de pé? Decisão pura, sem relógio nem Engine.

use std::time::Duration;

use serde_json::Value;

/// Sem healthcheck, o tempo de observação: a Engine diz `Running` logo depois
/// do start mesmo quando o processo cai em seguida.
const SETTLE: Duration = Duration::from_secs(10);
/// Prazo do healthcheck (ADR 030).
const HEALTH_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    Ready,
    Wait,
    Failed(&'static str),
}

/// O veredito para o `inspect` lido `elapsed` depois do start.
#[must_use]
pub(super) fn judge(inspect: &Value, elapsed: Duration) -> Verdict {
    let flag = |pointer: &str| {
        inspect
            .pointer(pointer)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    // `Running` continua verdadeiro entre dois reinícios.
    let running = flag("/State/Running");
    let restarted = flag("/State/Restarting")
        || inspect
            .get("RestartCount")
            .and_then(Value::as_i64)
            .is_some_and(|count| count > 0);
    let health = inspect
        .pointer("/State/Health/Status")
        .and_then(Value::as_str)
        .filter(|status| !matches!(*status, "" | "none"));
    match (running, health) {
        (false, _) => Verdict::Failed("O novo container parou logo após iniciar"),
        (true, Some("healthy")) => Verdict::Ready,
        (true, Some("unhealthy")) => Verdict::Failed("O novo container ficou unhealthy"),
        (true, Some(_)) if elapsed >= HEALTH_TIMEOUT => {
            Verdict::Failed("O healthcheck do novo container não ficou healthy a tempo")
        }
        (true, None) if restarted => {
            Verdict::Failed("O novo container caiu e está reiniciando em ciclo")
        }
        (true, None) if elapsed >= SETTLE => Verdict::Ready,
        (true, _) => Verdict::Wait,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const START: Duration = Duration::ZERO;

    #[test]
    fn sem_healthcheck_so_vale_depois_da_observacao() {
        let up = json!({ "RestartCount": 0, "State": { "Running": true } });
        assert_eq!(judge(&up, START), Verdict::Wait);
        assert_eq!(judge(&up, SETTLE), Verdict::Ready);
    }

    #[test]
    fn reinicio_em_ciclo_nao_passa_por_rodando() {
        for state in [
            json!({ "RestartCount": 0, "State": { "Running": true, "Restarting": true } }),
            json!({ "RestartCount": 2, "State": { "Running": true } }),
            json!({ "State": { "Running": false } }),
        ] {
            assert!(
                matches!(judge(&state, SETTLE), Verdict::Failed(_)),
                "{state}"
            );
        }
    }

    #[test]
    fn com_healthcheck_quem_decide_e_ele() {
        let with = |status| json!({ "State": { "Running": true, "Health": { "Status": status } } });
        assert_eq!(judge(&with("healthy"), START), Verdict::Ready);
        assert_eq!(judge(&with("starting"), SETTLE), Verdict::Wait);
        assert!(matches!(
            judge(&with("starting"), HEALTH_TIMEOUT),
            Verdict::Failed(_)
        ));
        assert!(matches!(
            judge(&with("unhealthy"), START),
            Verdict::Failed(_)
        ));
    }
}
