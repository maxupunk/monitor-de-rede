//! Agente SNMP de mentira para os testes: responde em `127.0.0.1` a uma tabela
//! de OIDs em memória, com ramos que podem passar a falhar no meio do teste.

use std::{
    collections::BTreeMap,
    str::FromStr,
    sync::{Arc, Mutex},
};

use async_snmp::{
    oid, BoxFuture, GetNextResult, GetResult, HandlerError, HandlerResult, MibHandler, Oid,
    RequestContext, Value, VarBind,
};
use tokio_util::sync::CancellationToken;

use super::client::{SnmpClient, SnmpConfig, SnmpVersion};

#[derive(Clone, Default)]
struct Table {
    rows: Arc<Mutex<BTreeMap<Oid, Value>>>,
    broken: Arc<Mutex<Vec<Oid>>>,
}

impl Table {
    fn is_broken(&self, oid: &Oid) -> bool {
        self.broken
            .lock()
            .unwrap()
            .iter()
            .any(|prefix| oid.starts_with(prefix))
    }
}

impl MibHandler for Table {
    fn get<'a>(
        &'a self,
        _context: &'a RequestContext,
        requested: &'a Oid,
    ) -> BoxFuture<'a, HandlerResult<GetResult>> {
        Box::pin(async move {
            if self.is_broken(requested) {
                return Err(HandlerError::new("ramo quebrado"));
            }
            Ok(self
                .rows
                .lock()
                .unwrap()
                .get(requested)
                .cloned()
                .map_or(GetResult::NoSuchObject, GetResult::Value))
        })
    }

    fn get_next<'a>(
        &'a self,
        _context: &'a RequestContext,
        requested: &'a Oid,
    ) -> BoxFuture<'a, HandlerResult<GetNextResult>> {
        Box::pin(async move {
            if self.is_broken(requested) {
                return Err(HandlerError::new("ramo quebrado"));
            }
            let rows = self.rows.lock().unwrap();
            Ok(rows
                .iter()
                .find(|(oid, _)| *oid > requested)
                .map_or(GetNextResult::EndOfMibView, |(oid, value)| {
                    GetNextResult::Value(VarBind::new(oid.clone(), value.clone()))
                }))
        })
    }
}

/// O agente ligado; ao sair de escopo, para.
pub struct TestAgent {
    pub port: u16,
    table: Table,
    cancel: CancellationToken,
}

impl Drop for TestAgent {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl TestAgent {
    pub async fn start(rows: &[(&str, Value)]) -> Self {
        let table = Table::default();
        let cancel = CancellationToken::new();
        let agent = async_snmp::Agent::builder()
            .bind("127.0.0.1:0")
            .community(b"public")
            .handler(oid!(1, 3), Arc::new(table.clone()))
            .cancel(cancel.clone())
            .build()
            .await
            .expect("agente SNMP de teste");
        let port = agent.local_addr().port();
        tokio::spawn(async move { agent.run().await });
        let started = Self {
            port,
            table,
            cancel,
        };
        started.set(rows);
        started
    }

    pub fn set(&self, rows: &[(&str, Value)]) {
        let mut table = self.table.rows.lock().unwrap();
        for (oid, value) in rows {
            table.insert(Oid::from_str(oid).unwrap(), value.clone());
        }
    }

    /// O ramo `prefix` passa a responder erro.
    pub fn break_branch(&self, prefix: &str) {
        self.table
            .broken
            .lock()
            .unwrap()
            .push(Oid::from_str(prefix).unwrap());
    }

    pub fn client(&self, version: SnmpVersion) -> SnmpClient {
        let mut config = SnmpConfig::v2c("127.0.0.1", "public", self.port);
        config.version = version;
        config.timeout_ms = 500;
        SnmpClient::new(config)
    }
}

#[must_use]
pub fn text(value: &str) -> Value {
    Value::OctetString(value.to_owned().into())
}
