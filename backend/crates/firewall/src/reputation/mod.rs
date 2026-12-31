//! Listas de reputação locais (Threat Intelligence ligada por padrão — #45).
//!
//! Os 3 feeds públicos básicos (`spamhaus_drop`, `firehol_level1`,
//! `abusech_feodo`) vêm ativados por padrão (#45), sincronizados apenas no
//! líder (ADR 025) com ETag/anti-SSRF/*fail-open*, com chave global e por feed
//! para desligar. O lookup acontece 100% em memória via [`ReputationStore`].

pub mod feeds;
pub mod index;
pub mod service;
pub mod sync;

pub use feeds::{
    is_public_ip, is_safe_reputation_net, parse_feed_text, validate_feed_url,
    validate_resolved_ips, BuiltinFeedSpec, ParsedReputationEntry, ReputationFeedKind,
    BUILTIN_FEEDS, FEED_FETCH_TIMEOUT_SECS, MAX_FEED_RESPONSE_BYTES, MAX_TOTAL_REPUTATION_ENTRIES,
};
pub use index::{IndexInputEntry, ReputationHit, ReputationIndex, ReputationStore};
pub use service::{
    create_custom_feed, delete_custom_feed, ensure_builtin_feeds, is_globally_enabled, list_feeds,
    reload_index_from_db, set_feed_enabled, set_global_enabled, CreateCustomFeedInput,
    ReputationFeedDto, ReputationOverviewDto, ToggleReputationInput,
    SYSTEM_SETTING_REPUTATION_ENABLED,
};
pub use sync::{sync_all_enabled, sync_single_feed, ReputationSyncRoutine, ReputationSyncSummary};
