//! Category presets: per device category a default icon, suggested
//! pinned-page names, and suggested maintenance tasks and consumables.
//!
//! The presets are data files (`crates/core/presets/*.json`) compiled into
//! the binary; [`all`] parses them once. A device's category (else its
//! device type) picks its preset by name or alias ([`find`]). Presets only
//! ever produce *suggestions*: nothing is created until a user approves it.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::intervals::{Interval, Unit};

/// A suggested recurring task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetTask {
    /// Stable within the preset (part of the suggestion key).
    pub key: String,
    pub title: String,
    pub every: u32,
    pub unit: Unit,
}

impl PresetTask {
    pub fn interval(&self) -> Interval {
        Interval::new(self.every, self.unit)
    }
}

/// A suggested consumable or spare part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetConsumable {
    pub key: String,
    pub name: String,
    #[serde(default)]
    pub interval_days: Option<u32>,
}

/// One category preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    /// Lower-case slug, e.g. `dishwasher`.
    pub id: String,
    /// English display name (offered as the category).
    pub name: String,
    /// Lower-case names in English, German and French that pick this preset.
    pub aliases: Vec<String>,
    /// Default icon (an emoji).
    pub icon: String,
    /// Pages worth pinning ("Error codes", "Descaling" …).
    pub pinned_pages: Vec<String>,
    pub tasks: Vec<PresetTask>,
    pub consumables: Vec<PresetConsumable>,
}

const FILES: &[(&str, &str)] = &[
    (
        "air-conditioner",
        include_str!("../presets/air-conditioner.json"),
    ),
    ("boiler", include_str!("../presets/boiler.json")),
    ("car", include_str!("../presets/car.json")),
    (
        "coffee-machine",
        include_str!("../presets/coffee-machine.json"),
    ),
    ("dishwasher", include_str!("../presets/dishwasher.json")),
    ("dryer", include_str!("../presets/dryer.json")),
    ("fridge", include_str!("../presets/fridge.json")),
    ("oven", include_str!("../presets/oven.json")),
    ("router", include_str!("../presets/router.json")),
    (
        "smoke-detector",
        include_str!("../presets/smoke-detector.json"),
    ),
    ("vacuum", include_str!("../presets/vacuum.json")),
    (
        "washing-machine",
        include_str!("../presets/washing-machine.json"),
    ),
];

static PRESETS: LazyLock<Vec<Preset>> = LazyLock::new(|| {
    FILES
        .iter()
        .filter_map(|(name, json)| match serde_json::from_str::<Preset>(json) {
            Ok(p) => Some(p),
            Err(e) => {
                // Caught by the validation test; never panic in production.
                eprintln!("preset {name}.json is invalid: {e}");
                None
            }
        })
        .collect()
});

/// Every preset, in file-name order.
pub fn all() -> &'static [Preset] {
    &PRESETS
}

/// A preset by id.
pub fn get(id: &str) -> Option<&'static Preset> {
    all().iter().find(|p| p.id == id)
}

fn key(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The preset for a category (or device type) text: an exact match of its
/// id, name or an alias, case and spacing ignored.
pub fn find(category: &str) -> Option<&'static Preset> {
    let k = key(category);
    if k.is_empty() {
        return None;
    }
    all()
        .iter()
        .find(|p| p.id == k || key(&p.name) == k || p.aliases.iter().any(|a| key(a) == k))
}

/// The preset of a device: by its category, else its device type.
pub fn for_device(category: Option<&str>, device_type: Option<&str>) -> Option<&'static Preset> {
    category
        .and_then(find)
        .or_else(|| device_type.and_then(find))
}

/// Problems with the preset files (empty when all are valid).
pub fn validate() -> Vec<String> {
    let mut problems = Vec::new();
    let mut ids = std::collections::HashSet::new();
    let mut aliases = std::collections::HashMap::new();
    for (name, json) in FILES {
        let p: Preset = match serde_json::from_str(json) {
            Ok(p) => p,
            Err(e) => {
                problems.push(format!("{name}.json: {e}"));
                continue;
            }
        };
        let at = |what: &str| format!("{name}.json: {what}");
        if p.id != *name {
            problems.push(at("id must match the file name"));
        }
        if !ids.insert(p.id.clone()) {
            problems.push(at("duplicate id"));
        }
        if p.name.trim().is_empty() {
            problems.push(at("empty name"));
        }
        let icon_ok = !p.icon.is_empty()
            && p.icon.len() <= 16
            && !p
                .icon
                .chars()
                .any(|c| c.is_ascii() || c.is_alphanumeric() || c.is_whitespace());
        if !icon_ok {
            problems.push(at("icon must be one emoji (at most 16 bytes)"));
        }
        for a in p.aliases.iter().chain([&p.name]) {
            if key(a) != *a && a != &p.name {
                problems.push(at(&format!(
                    "alias {a:?} must be lower case, single-spaced"
                )));
            }
            if let Some(other) = aliases.insert(key(a), p.id.clone())
                && other != p.id
            {
                problems.push(at(&format!("alias {a:?} also in {other}")));
            }
        }
        let mut keys = std::collections::HashSet::new();
        for t in &p.tasks {
            if !keys.insert(format!("t:{}", t.key)) || t.key.trim().is_empty() {
                problems.push(at(&format!("task key {:?} empty or repeated", t.key)));
            }
            if t.title.trim().is_empty() || t.title.chars().count() > 120 {
                problems.push(at(&format!("task {:?}: title empty or too long", t.key)));
            }
            if !t.interval().is_valid() {
                problems.push(at(&format!("task {:?}: interval out of range", t.key)));
            }
        }
        for c in &p.consumables {
            if !keys.insert(format!("c:{}", c.key)) || c.key.trim().is_empty() {
                problems.push(at(&format!("consumable key {:?} empty or repeated", c.key)));
            }
            if c.name.trim().is_empty() || c.name.chars().count() > 200 {
                problems.push(at(&format!(
                    "consumable {:?}: name empty or too long",
                    c.key
                )));
            }
            if c.interval_days.is_some_and(|d| !(1..=36_500).contains(&d)) {
                problems.push(at(&format!(
                    "consumable {:?}: interval out of range",
                    c.key
                )));
            }
        }
        for page in &p.pinned_pages {
            if page.trim().is_empty() || page.chars().count() > 120 {
                problems.push(at("pinned page name empty or too long"));
            }
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_files_are_valid() {
        assert_eq!(validate(), Vec::<String>::new());
        assert_eq!(all().len(), FILES.len());
        // The categories the plan names are covered.
        for id in [
            "dishwasher",
            "washing-machine",
            "coffee-machine",
            "boiler",
            "fridge",
            "oven",
            "router",
            "car",
            "smoke-detector",
        ] {
            let p = get(id).unwrap_or_else(|| panic!("{id} missing"));
            assert!(!p.tasks.is_empty(), "{id} has no tasks");
            assert!(!p.pinned_pages.is_empty(), "{id} has no pinned pages");
        }
    }

    #[test]
    fn categories_pick_presets_in_three_languages() {
        assert_eq!(find("Dishwasher").unwrap().id, "dishwasher");
        assert_eq!(find("  Geschirrspüler ").unwrap().id, "dishwasher");
        assert_eq!(find("lave-vaisselle").unwrap().id, "dishwasher");
        assert_eq!(find("Kaffeevollautomat").unwrap().id, "coffee-machine");
        assert_eq!(find("coffee-machine").unwrap().id, "coffee-machine");
        assert_eq!(find("Boiler / heating").unwrap().id, "boiler");
        assert!(find("Toaster").is_none());
        assert!(find("").is_none());
        assert_eq!(
            for_device(Some("Toaster"), Some("Rauchmelder")).map(|p| p.id.as_str()),
            Some("smoke-detector")
        );
        assert_eq!(for_device(None, None), None);
    }
}
