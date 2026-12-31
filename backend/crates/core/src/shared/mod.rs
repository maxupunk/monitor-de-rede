//! Blocos compartilhados por todos os módulos de domínio (§8.1).

pub mod backup_schedule;
pub mod body;
pub mod cancellation;
pub mod cidr;
pub mod client_addr;
pub mod crypto;
pub mod db_errors;
pub mod errors;
pub mod incident;
pub mod pagination;
pub mod personal_token;
pub mod push_key;
pub mod rate_limit;
pub mod request_url;
pub mod run_guard;
pub mod runtime;
pub mod secret_audit;
pub mod secret_file;
pub mod secret_store;
pub mod shell_escape;
pub mod sql_like;
pub mod ssh;
pub mod stream_token;
pub mod text;
pub mod transaction;
pub mod units;
