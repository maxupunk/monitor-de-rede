//! Sinal de vida de um trabalho longo que mora no banco (migração,
//! atualização de imagem): enquanto existe, quem recupera os interrompidos
//! sabe que há um processo cuidando dele.

use std::{future::Future, time::Duration};

use tokio::task::JoinHandle;

/// Bate já e a cada intervalo, até ser descartado.
pub(crate) struct Heartbeat(JoinHandle<()>);

impl Heartbeat {
    pub(crate) fn start<F, Fut>(every: Duration, beat: F) -> Self
    where
        F: Fn() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self(tokio::spawn(async move {
            loop {
                beat().await;
                tokio::time::sleep(every).await;
            }
        }))
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.0.abort();
    }
}
