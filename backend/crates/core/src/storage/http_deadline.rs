//! Prazos das requisições ao armazenamento de objetos.
//!
//! O transporte HTTP do `opendal` não tem prazo nenhum: um endpoint que aceita
//! a conexão e não responde seguraria o backup para sempre — e com ele a trava
//! de "backup em andamento", até alguém reiniciar o servidor. Aqui cada
//! requisição tem um tempo para responder e cada bloco baixado, um tempo para
//! chegar. O estouro é um erro **temporário**: a camada de repetição tenta de
//! novo antes de desistir.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::http::{Request, Response};
use futures::Stream;
use opendal::{Buffer, Error, ErrorKind, HttpBody, HttpTransport, HttpTransporter};

/// Espera pela resposta, sem contar o corpo enviado. Folgada porque concluir
/// um envio em partes grande leva mais de um minuto em alguns serviços.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);

/// A conexão mais lenta que ainda conta como viva. O prazo de uma requisição
/// cresce com o corpo nesta proporção: uma parte num enlace ruim não é
/// confundida com um servidor travado.
const SLOWEST_UPLOAD_BYTES_PER_SECOND: u64 = 20 * 1024;

pub struct DeadlineTransport {
    inner: HttpTransporter,
    response_timeout: Duration,
}

impl DeadlineTransport {
    #[must_use]
    pub fn new(inner: HttpTransporter) -> Self {
        Self {
            inner,
            response_timeout: RESPONSE_TIMEOUT,
        }
    }

    fn deadline_for(&self, body_len: usize) -> Duration {
        let sending = body_len as u64 / SLOWEST_UPLOAD_BYTES_PER_SECOND;
        self.response_timeout + Duration::from_secs(sending)
    }
}

fn timed_out() -> Error {
    Error::new(ErrorKind::Unexpected, "o serviço parou de responder").set_temporary()
}

impl HttpTransport for DeadlineTransport {
    async fn fetch(&self, req: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
        let deadline = self.deadline_for(req.body().len());
        let response = tokio::time::timeout(deadline, self.inner.fetch(req))
            .await
            .map_err(|_| timed_out())??;
        let idle = self.response_timeout;
        Ok(response.map(|body| {
            body.map_inner(|inner| {
                Box::new(IdleDeadline {
                    inner,
                    idle,
                    timer: None,
                })
            })
        }))
    }
}

/// Encerra com erro o corpo que passa `idle` sem entregar um bloco.
struct IdleDeadline<S> {
    inner: S,
    idle: Duration,
    /// Armado enquanto se espera o servidor. Um consumidor lento (o download
    /// pelo navegador) não gasta este prazo.
    timer: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<S> Stream for IdleDeadline<S>
where
    S: Stream<Item = opendal::Result<Buffer>> + Unpin,
{
    type Item = opendal::Result<Buffer>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Poll::Ready(item) = Pin::new(&mut self.inner).poll_next(cx) {
            self.timer = None;
            return Poll::Ready(item);
        }
        let idle = self.idle;
        self.timer
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(idle)))
            .as_mut()
            .poll(cx)
            .map(|()| Some(Err(timed_out())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;

    /// Servidor que aceita a conexão, manda `reply` e emudece.
    async fn mute_server(reply: &'static [u8]) -> String {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((mut socket, _)) = listener.accept().await {
                let _ = socket.write_all(reply).await;
                open.push(socket);
            }
        });
        url
    }

    fn transport() -> DeadlineTransport {
        opendal::install_default();
        DeadlineTransport {
            inner: HttpTransporter::default(),
            response_timeout: Duration::from_millis(200),
        }
    }

    async fn within_5s<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), future)
            .await
            .expect("ficou esperando o servidor mudo")
    }

    #[tokio::test]
    async fn servidor_que_nao_responde_vira_erro_temporario() {
        let request = Request::get(mute_server(b"").await)
            .body(Buffer::new())
            .unwrap();
        let Err(error) = within_5s(transport().fetch(request)).await else {
            panic!("não há resposta para devolver");
        };
        assert!(error.is_temporary(), "{error}");
    }

    #[tokio::test]
    async fn download_que_emudece_no_meio_vira_erro() {
        let reply = b"HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\nabc";
        let request = Request::get(mute_server(reply).await)
            .body(Buffer::new())
            .unwrap();
        let body = within_5s(transport().fetch(request))
            .await
            .expect("cabeçalho")
            .into_body();
        let mut read = futures::stream::unfold(body, |mut body| async move {
            use opendal::raw::oio::ReadStream;
            let item = body.read().await;
            Some((item, body))
        })
        .boxed();
        assert_eq!(within_5s(read.next()).await.unwrap().unwrap().len(), 3);
        assert!(within_5s(read.next()).await.unwrap().is_err());
    }

    #[test]
    fn o_prazo_cresce_com_o_que_ha_para_enviar() {
        let transport = DeadlineTransport::new(HttpTransporter::default());
        assert_eq!(transport.deadline_for(0), RESPONSE_TIMEOUT);
        assert!(transport.deadline_for(5 * 1024 * 1024) > Duration::from_secs(300));
    }
}
