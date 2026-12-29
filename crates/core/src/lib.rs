//! Manual Hive core: shared configuration and pure domain logic
//! (brand/model normalization, error-code extraction). Persistence lives in `manualhive-db`.

pub mod codes;
pub mod config;
pub mod domain;
pub mod gs1;
pub mod intervals;
pub mod links;
pub mod nameplate;
pub mod normalize;
pub mod outline;
pub mod presets;
pub mod recall;
pub mod robots;
pub mod store;
pub mod suggest;
pub mod text;
pub mod titles;

pub use codes::{
    CODE_RULES_VERSION, FoundCode, STOP_PREFIXES, card_code_key, display_code_key, extract_codes,
    has_error_code_keyword, lookup_code_key, normalize_code, query_code_key,
    query_display_code_key, two_part_code_parts,
};
pub use config::{Config, ConfigError};
pub use domain::{DocKind, DocStatus, DocType, JobState, LinkType, Role, UnknownVariant};
pub use normalize::{models_match, normalize_brand, normalize_model};
pub use suggest::{SuggestInput, Suggestion, Suggestions, suggest};
pub use text::{TEXT_CLEAN_VERSION, clean_text};
pub use titles::{
    display_title, download_filename, heading_title, meaningful_meta_title, suggest_title,
};

/// Version of Manual Hive (the workspace version).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Product name as used in logs and API responses.
pub const NAME: &str = "manualhive";
