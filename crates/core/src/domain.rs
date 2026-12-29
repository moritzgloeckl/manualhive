//! Domain enums shared by the database layer, the API and the ingest pipeline.
//!
//! Each enum is stored as its snake_case string (matching the CHECK constraints
//! in `crates/db/migrations`) and serialized the same way in JSON.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Error for an unknown enum string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownVariant {
    pub kind: &'static str,
    pub value: String,
}

impl fmt::Display for UnknownVariant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown {}: {:?}", self.kind, self.value)
    }
}

impl std::error::Error for UnknownVariant {}

macro_rules! string_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $s:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$vmeta])* $variant),+
        }

        impl $name {
            /// Every variant, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The stored / serialized string.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $s),+
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = UnknownVariant;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($s => Ok($name::$variant),)+
                    _ => Err(UnknownVariant { kind: stringify!($name), value: s.to_owned() }),
                }
            }
        }
    };
}

string_enum! {
    /// What kind of document a file is.
    DocType {
        Manual => "manual",
        QuickGuide => "quick_guide",
        ServiceManual => "service_manual",
        SpecSheet => "spec_sheet",
        Warranty => "warranty",
        Receipt => "receipt",
        PartsDiagram => "parts_diagram",
        Installation => "installation",
        Safety => "safety",
        WebManual => "web_manual",
        Video => "video",
        Other => "other",
    }
}

string_enum! {
    /// Whether a document is a stored file, a web link or a
    /// document kept in Paperless-ngx and only linked.
    DocKind {
        File => "file",
        Link => "link",
        Paperless => "paperless",
    }
}

string_enum! {
    /// Provenance link type of a document fetched from the web.
    LinkType {
        Manual => "manual",
        QuickStart => "quick_start",
        RepairInfo => "repair_info",
        Safety => "safety",
        Other => "other",
    }
}

string_enum! {
    /// Processing state of a document.
    DocStatus {
        Pending => "pending",
        Processing => "processing",
        Ready => "ready",
        Failed => "failed",
    }
}

string_enum! {
    /// User role. Ordered by privilege: admin > editor > reader.
    Role {
        Admin => "admin",
        Editor => "editor",
        Reader => "reader",
    }
}

string_enum! {
    /// State of a queued job.
    JobState {
        Queued => "queued",
        Running => "running",
        Done => "done",
        Failed => "failed",
        Cancelled => "cancelled",
    }
}

impl Role {
    fn rank(self) -> u8 {
        match self {
            Role::Admin => 3,
            Role::Editor => 2,
            Role::Reader => 1,
        }
    }

    /// True when this role has at least the privileges of `required`.
    pub fn allows(self, required: Role) -> bool {
        self.rank() >= required.rank()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for t in DocType::ALL {
            assert_eq!(t.as_str().parse::<DocType>().unwrap(), *t);
            assert_eq!(
                serde_json::to_string(t).unwrap(),
                format!("\"{}\"", t.as_str())
            );
        }
        for s in DocStatus::ALL {
            assert_eq!(s.to_string().parse::<DocStatus>().unwrap(), *s);
        }
        assert!("nope".parse::<LinkType>().is_err());
    }

    #[test]
    fn role_order() {
        assert!(Role::Admin.allows(Role::Editor));
        assert!(Role::Editor.allows(Role::Editor));
        assert!(!Role::Reader.allows(Role::Editor));
    }
}
