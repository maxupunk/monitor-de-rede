//! Repetir uma escrita que não pode se perder.
//!
//! O fim de um deploy, de uma migração ou de uma atualização acontece uma vez
//! só: se o banco piscar justo ali, a linha ficaria em andamento com o trabalho
//! já feito no servidor. A espera dobra até um teto e
//! cobre alguns minutos de banco fora.

use std::{future::Future, time::Duration};

use netmonitor_core::shared::errors::{AppError, AppResult};

const FIRST_DELAY: Duration = Duration::from_millis(200);
const MAX_DELAY: Duration = Duration::from_secs(30);
/// Com o teto acima, uns seis minutos ao todo.
pub const PERSISTENT: u32 = 20;
/// Para o que o operador também consegue refazer à mão.
pub const BRIEF: u32 = 4;

fn delay_after(attempt: u32) -> Duration {
    FIRST_DELAY
        .saturating_mul(2u32.saturating_pow(attempt))
        .min(MAX_DELAY)
}

/// Tenta `operation` até `attempts` vezes, esperando cada vez mais. O que não
/// existe não passa a existir: `NotFound` volta na hora.
///
/// # Errors
///
/// O erro da última tentativa.
pub async fn retry<T, F, Fut>(what: &str, id: i64, attempts: u32, mut operation: F) -> AppResult<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = AppResult<T>>,
{
    let mut attempt = 0;
    loop {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(error @ AppError::NotFound(_)) => return Err(error),
            Err(error) if attempt + 1 >= attempts => {
                tracing::error!(id, what, %error, "todas as tentativas falharam");
                return Err(error);
            }
            Err(error) => {
                tracing::warn!(id, what, attempt, %error, "falhou; tentando de novo");
                tokio::time::sleep(delay_after(attempt)).await;
                attempt += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[test]
    fn a_espera_dobra_ate_o_teto() {
        assert_eq!(delay_after(0), Duration::from_millis(200));
        assert_eq!(delay_after(3), Duration::from_millis(1600));
        assert_eq!(delay_after(40), MAX_DELAY);
    }

    #[tokio::test]
    async fn insiste_ate_dar_certo_e_desiste_no_limite() {
        let calls = AtomicU32::new(0);
        let result = retry("teste", 1, 3, || async {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(AppError::service_unavailable("banco fora"))
            } else {
                Ok(7)
            }
        })
        .await;
        assert_eq!(result.expect("segunda tentativa"), 7);

        let calls = AtomicU32::new(0);
        let result: AppResult<()> = retry("teste", 1, 2, || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(AppError::service_unavailable("banco fora"))
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let calls = AtomicU32::new(0);
        let result: AppResult<()> = retry("teste", 1, 2, || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(AppError::not_found("sumiu"))
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
