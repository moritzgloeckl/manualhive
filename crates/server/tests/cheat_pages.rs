//! Cheat sheets: how a line finds its source page, against a real
//! (in-memory) SQLite database whose pages are written directly (no
//! PDFium needed): tables of contents are never a source, a one-word name
//! counts only on a page about care, maintenance or parts, part numbers
//! match whole words, and a device with large manuals builds quickly.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use manualhive_core::DocType;
use manualhive_db::code_cards::{self, CardInput};
use manualhive_db::consumables::{self, ConsumableInput};
use manualhive_db::devices::{self, DeviceInput};
use manualhive_db::documents::{self, NewDocument};
use manualhive_db::pages::{self, Code, PageInput};
use manualhive_db::rusqlite::Connection;
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_db::{maintenance, open_in_memory};
use manualhive_server::cheat::{self, Audience, Sheet};
use serde_json::json;

fn device(conn: &Connection, name: &str) -> i64 {
    devices::create(
        conn,
        DEFAULT_SPACE_ID,
        &DeviceInput {
            name: name.into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

/// A manual of `pages` linked to `device`; returns its id.
fn manual(conn: &Connection, device: i64, name: &str, pages: &[String]) -> i64 {
    let doc = documents::insert_or_get(
        conn,
        &NewDocument {
            space_id: DEFAULT_SPACE_ID,
            sha256: format!(
                "{:0>64}",
                name.bytes().map(|b| format!("{b:02x}")).collect::<String>()
            ),
            size: 10,
            mime: "application/pdf".into(),
            original_filename: format!("{name}.pdf"),
            title: Some(name.into()),
            doc_type: DocType::Manual,
            provenance: Default::default(),
        },
    )
    .unwrap()
    .0
    .id;
    for (i, text) in pages.iter().enumerate() {
        pages::upsert(
            conn,
            doc,
            &PageInput {
                page_no: i as i64 + 1,
                text: text.clone(),
                words: vec![],
                lang: Some("en".into()),
                has_text_layer: true,
                ocr: false,
                width_pt: None,
                height_pt: None,
            },
        )
        .unwrap();
    }
    documents::link(conn, device, doc).unwrap();
    doc
}

fn task(conn: &Connection, device: i64, title: &str) {
    let input =
        serde_json::from_value(json!({"title": title, "every": 1, "unit": "month"})).unwrap();
    maintenance::create(conn, device, &input, "2026-01-01", None, None).unwrap();
}

fn part(conn: &Connection, device: i64, name: &str, part_number: Option<&str>) {
    consumables::create(
        conn,
        device,
        &ConsumableInput {
            name: name.into(),
            part_number: part_number.map(Into::into),
            ..Default::default()
        },
    )
    .unwrap();
}

fn sheet(conn: &Connection, device: i64) -> Sheet {
    cheat::build(conn, device, Audience::Reader, &HashSet::new()).unwrap()
}

/// (label, page) of a section's lines.
fn section(s: &Sheet, id: &str) -> Vec<(String, i64)> {
    s.sections
        .iter()
        .find(|x| x.id == id)
        .unwrap()
        .lines
        .iter()
        .map(|l| (l.label.clone(), l.page_no))
        .collect()
}

const TOC: &str = "Contents\nSafety ........ 2\nFilter ........ 3\nDescaling ........ 3\n\
                   Error codes ........ 4\nWater softener ........ 4\nPart 4711 ........ 4";

#[test]
fn tables_of_contents_and_generic_names_are_no_source() {
    let conn = open_in_memory().unwrap();
    let dev = device(&conn, "Coffee machine");
    manual(
        &conn,
        dev,
        "coffee",
        &[
            TOC.into(),
            // Names the filter, but is not about care or parts.
            "Filter coffee mode\nPress the button for filter coffee.".into(),
            "Care\nReplace the filter every two months.\nDescaling: run the programme.\n\
             Water softener: set the hardness. Part no. 00 611 857"
                .into(),
            "Error codes\nE01 No water\nE02 Grounds container full".into(),
        ],
    );
    // One word: page 3 (care), not the contents (page 1) or page 2.
    task(&conn, dev, "Filter");
    part(&conn, dev, "Filter", None);
    // Two content words: found by the phrase on page 3, not the contents.
    task(&conn, dev, "Water softener");
    // Part number in whole words on page 3 (the contents' "4711" is no
    // source either).
    part(&conn, dev, "Seal", Some("00611857"));
    part(&conn, dev, "Gasket", Some("4711"));
    // Part of a longer number: no line.
    part(&conn, dev, "Valve", Some("0611857"));
    let s = sheet(&conn, dev);
    assert_eq!(
        section(&s, "maintenance"),
        [("Filter".into(), 3), ("Water softener".into(), 3)]
    );
    assert_eq!(
        section(&s, "consumables"),
        [("Filter".into(), 3), ("Seal".into(), 3)]
    );

    // A device whose manual names "Filter" only in its contents and on a
    // page not about care: no line at all.
    let other = device(&conn, "Hood");
    manual(
        &conn,
        other,
        "hood",
        &[
            TOC.into(),
            "Filter coffee mode\nPress the button for filter coffee.".into(),
        ],
    );
    task(&conn, other, "Filter");
    part(&conn, other, "Filter", None);
    task(&conn, other, "Descaling");
    let s = sheet(&conn, other);
    assert!(section(&s, "maintenance").is_empty(), "{s:?}");
    assert!(section(&s, "consumables").is_empty(), "{s:?}");
}

/// A code card whose own page does not show it moves to a page that does,
/// never to a table of contents.
#[test]
fn codes_are_not_taken_from_a_table_of_contents() {
    let conn = open_in_memory().unwrap();
    let dev = device(&conn, "Dryer");
    manual(
        &conn,
        dev,
        "dryer",
        &[
            "Contents\nE07 Door ........ 2\nE08 Sensor ........ 2\nE09 Heater ........ 2\n\
             Care ........ 3"
                .into(),
            "Error codes\nE07 Door open: close it.\nE08 Sensor fault".into(),
        ],
    );
    for code in ["E07", "E09"] {
        code_cards::create(
            &conn,
            dev,
            &CardInput {
                code: code.into(),
                meaning: "Something".into(),
                remedy: String::new(),
                document_id: None,
                page_no: None,
            },
        )
        .unwrap();
    }
    let s = sheet(&conn, dev);
    // E09 is named only in the contents: left out.
    assert_eq!(section(&s, "codes"), [("E07".into(), 2)]);
}

/// Five manuals of 200 pages each (with found codes, tasks, parts and
/// cards that need the pages searched): the sheet builds well within a
/// second or two even in a debug build, as the pages are read and folded
/// once per build.
#[test]
fn a_device_with_large_manuals_builds_quickly() {
    let conn = open_in_memory().unwrap();
    let dev = device(&conn, "Big machine");
    for m in 0..5 {
        let pages: Vec<String> = (0..200)
            .map(|p| {
                let mut t = format!("Chapter {m}.{p}\n");
                for l in 0..40 {
                    t.push_str(&format!(
                        "Line {l} of page {p}: the appliance works quietly and saves water \
                         when the programme runs at night.\n"
                    ));
                }
                if p == 150 {
                    t.push_str("Care: replace the charcoal filter. Part no. 12 345 678\n");
                }
                if p == 190 {
                    t.push_str("Fault F42 means the outlet is blocked.\n");
                }
                t
            })
            .collect();
        let doc = manual(&conn, dev, &format!("big{m}"), &pages);
        // Found codes on a few pages.
        let page_id: i64 = conn
            .query_row(
                "SELECT id FROM pages WHERE document_id = ?1 AND page_no = 10",
                [doc],
                |r| r.get(0),
            )
            .unwrap();
        pages::set_codes(
            &conn,
            page_id,
            &[Code {
                raw: format!("E{m}1"),
                normalized: format!("E{m}1"),
            }],
        )
        .unwrap();
    }
    // Cards, tasks and parts named nowhere (every page is searched) and
    // some found late.
    for i in 0..30 {
        code_cards::create(
            &conn,
            dev,
            &CardInput {
                code: format!("X{i}"),
                meaning: "Unknown".into(),
                remedy: String::new(),
                document_id: None,
                page_no: None,
            },
        )
        .unwrap();
        task(&conn, dev, &format!("Polish chrome part {i}"));
        part(
            &conn,
            dev,
            &format!("Widget {i}"),
            Some(&format!("99 88 {i:03}")),
        );
    }
    code_cards::create(
        &conn,
        dev,
        &CardInput {
            code: "F42".into(),
            meaning: "Outlet blocked".into(),
            remedy: String::new(),
            document_id: None,
            page_no: None,
        },
    )
    .unwrap();
    part(&conn, dev, "Charcoal filter", Some("12345678"));

    let started = Instant::now();
    let s = sheet(&conn, dev);
    let took = started.elapsed();
    eprintln!("sheet of 5 x 200 pages built in {took:?}");
    let codes = section(&s, "codes");
    assert!(codes.contains(&("F42".into(), 191)), "{codes:?}");
    assert_eq!(
        section(&s, "consumables"),
        [("Charcoal filter".into(), 151)]
    );
    assert!(section(&s, "maintenance").is_empty());
    assert!(
        took < Duration::from_secs(4),
        "building the sheet took {took:?}"
    );
}

/// Turns AI and its cheat sheet feature on (approved AI text is shown).
fn ai_on(conn: &Connection) {
    manualhive_db::outbound::set_features(conn, &[("ai".into(), true)]).unwrap();
    let mut s = manualhive_db::ai::get_settings(conn).unwrap();
    s.features.insert("cheat_sheets".into(), true);
    manualhive_db::ai::set_settings(conn, &s).unwrap();
}

/// An approved figure on page `page_no` of `doc` with `legend`; returns
/// its id.
fn approved_figure(conn: &Connection, doc: i64, page_no: i64, legend: &[(&str, &str)]) -> i64 {
    use manualhive_db::ai_figures::{self, FigureBox, FigureKind, NewFigure};
    use manualhive_db::ai_text::TextStatus;
    let page_id: i64 = conn
        .query_row(
            "SELECT id FROM pages WHERE document_id = ?1 AND page_no = ?2",
            (doc, page_no),
            |r| r.get(0),
        )
        .unwrap();
    ai_figures::record_scan(
        conn,
        page_id,
        &[NewFigure {
            kind: FigureKind::Image,
            bbox: FigureBox {
                x0: 0.1,
                y0: 0.1,
                x1: 0.5,
                y1: 0.5,
            },
        }],
    )
    .unwrap();
    let id = ai_figures::figures(conn, doc)
        .unwrap()
        .into_iter()
        .find(|f| f.page_no == page_no)
        .unwrap()
        .id;
    set_legend(conn, id, legend);
    let seen = ai_figures::figure(conn, id).unwrap().generated_at;
    ai_figures::set_figure_status(conn, id, TextStatus::Approved, seen).unwrap();
    id
}

/// Stores `legend` as the figure's (approved) text.
fn set_legend(conn: &Connection, figure: i64, legend: &[(&str, &str)]) {
    use manualhive_db::ai_figures::{self, FigureContent, LegendEntry};
    use manualhive_db::ai_text::{Provenance, Write};
    let first = ai_figures::figure(conn, figure).unwrap().model.is_none();
    if first {
        ai_figures::store_figure(
            conn,
            figure,
            "en",
            &FigureContent {
                description: String::new(),
                labels: vec![],
                legend: legend
                    .iter()
                    .map(|(symbol, meaning)| LegendEntry {
                        symbol: (*symbol).into(),
                        meaning: (*meaning).into(),
                    })
                    .collect(),
            },
            &Provenance {
                model: "1/vision-a".into(),
                prompt_version: 1,
                generated_at: 1000,
            },
            0,
            Write::Background,
        )
        .unwrap();
    } else {
        let legend: Vec<_> = legend
            .iter()
            .map(|(s, m)| json!({"symbol": s, "meaning": m}))
            .collect();
        conn.execute(
            "UPDATE ai_figures SET legend = ?1 WHERE id = ?2",
            (serde_json::Value::from(legend).to_string(), figure),
        )
        .unwrap();
    }
}

fn editor_sheet(conn: &Connection, device: i64) -> Sheet {
    cheat::build(conn, device, Audience::Editor, &HashSet::new()).unwrap()
}

/// Symbols that fold to the same key ("A"/"a", "°C"/"C",
/// "①"/"1") each keep a line of their own; the very same symbol twice too.
#[test]
fn legend_symbols_that_fold_alike_keep_their_lines() {
    let conn = open_in_memory().unwrap();
    ai_on(&conn);
    let dev = device(&conn, "Oven");
    let doc = manual(
        &conn,
        dev,
        "oven",
        &["Control panel\nA Start\na Auto\n°C Temperature\nC Child lock".into()],
    );
    let fig = approved_figure(
        &conn,
        doc,
        1,
        &[
            ("A", "Start"),
            ("a", "Auto"),
            ("°C", "Temperature"),
            ("C", "Child lock"),
            ("①", "Programme one"),
            ("1", "One"),
            ("A", "Start again"),
        ],
    );
    let s = sheet(&conn, dev);
    let f = s.sections.iter().find(|x| x.id == "functions").unwrap();
    let got: Vec<(&str, &str, &str)> = f
        .lines
        .iter()
        .map(|l| (l.key.as_str(), l.label.as_str(), l.text.as_str()))
        .collect();
    let k = |s: &str| format!("fig:{fig}:{s}");
    assert_eq!(
        got,
        [
            (k("a").as_str(), "A", "Start"),
            (k("raw:a").as_str(), "a", "Auto"),
            (k("c").as_str(), "°C", "Temperature"),
            (k("raw:C").as_str(), "C", "Child lock"),
            (k("1").as_str(), "①", "Programme one"),
            (k("raw:1").as_str(), "1", "One"),
            (k("raw:A").as_str(), "A", "Start again"),
        ],
        "{got:?}"
    );
}

/// An edit whose line went (the AI renamed the symbol, a task
/// was deleted) is listed for editors until one discards it, never
/// silently lost; readers see nothing of it, and with AI off the
/// AI-derived edits wait (not orphaned).
#[test]
fn edits_without_a_line_are_shown_to_editors() {
    use manualhive_db::cheat_sheets::{self, EditChange};
    let conn = open_in_memory().unwrap();
    ai_on(&conn);
    let dev = device(&conn, "Hob");
    let doc = manual(
        &conn,
        dev,
        "hob",
        &["Symbols\nSnowflake Keep warm\nLock Child lock\nCare: clean the grease filter.".into()],
    );
    let fig = approved_figure(
        &conn,
        doc,
        1,
        &[("Snowflake", "Keep warm"), ("Lock", "Child lock")],
    );
    task(&conn, dev, "Grease filter");
    let hide = |key: &str, generated: &str| {
        cheat_sheets::set_edit(
            &conn,
            dev,
            key,
            generated,
            &EditChange {
                hidden: Some(true),
                ..Default::default()
            },
            None,
        )
        .unwrap();
    };
    let snow = format!("fig:{fig}:snowflake");
    hide(&snow, "Keep warm");
    let task_key = editor_sheet(&conn, dev)
        .lines()
        .find(|l| l.label == "Grease filter")
        .unwrap()
        .key
        .clone();
    hide(&task_key, "every month");
    assert!(editor_sheet(&conn, dev).orphans.is_empty());

    // The AI re-wrote the legend: the symbol is now "Snow flake" (another
    // key), and the task is deleted.
    set_legend(&conn, fig, &[("Snow", "Keep warm"), ("Lock", "Child lock")]);
    let task_id: i64 = task_key.strip_prefix("task:").unwrap().parse().unwrap();
    conn.execute("DELETE FROM maintenance_tasks WHERE id = ?1", [task_id])
        .unwrap();
    let ed = editor_sheet(&conn, dev);
    let orphans: Vec<(&str, &str, bool)> = ed
        .orphans
        .iter()
        .map(|o| (o.key.as_str(), o.kind, o.hidden))
        .collect();
    assert_eq!(
        orphans,
        [
            (snow.as_str(), "figure", true),
            (task_key.as_str(), "task", true)
        ]
    );
    assert_eq!(ed.orphans[0].name, "snowflake");
    // Readers get no orphans; the JSON leaves the field out for them.
    let r = sheet(&conn, dev);
    assert!(r.orphans.is_empty());
    assert!(serde_json::to_value(&r).unwrap().get("orphans").is_none());

    // AI off: the figure edit waits (its line is left off on purpose).
    manualhive_db::outbound::set_features(&conn, &[("ai".into(), false)]).unwrap();
    let keys: Vec<String> = editor_sheet(&conn, dev)
        .orphans
        .into_iter()
        .map(|o| o.key)
        .collect();
    assert_eq!(keys, std::slice::from_ref(&task_key));
    manualhive_db::outbound::set_features(&conn, &[("ai".into(), true)]).unwrap();

    // Discarded: gone for good.
    assert!(cheat_sheets::discard_edit(&conn, dev, &snow).unwrap());
    assert!(!cheat_sheets::discard_edit(&conn, dev, &snow).unwrap());
    let keys: Vec<String> = editor_sheet(&conn, dev)
        .orphans
        .into_iter()
        .map(|o| o.key)
        .collect();
    assert_eq!(keys, [task_key]);
}

/// A card whose own page is a table of contents takes the page
/// that explains the code.
#[test]
fn a_cards_own_table_of_contents_page_is_not_its_source() {
    let conn = open_in_memory().unwrap();
    let dev = device(&conn, "Washer");
    let doc = manual(
        &conn,
        dev,
        "washer",
        &[
            "Contents\nE24 Drain ........ 2\nE25 Heater ........ 2\nCare ........ 2".into(),
            "Error codes\nE24 The drain is blocked: clean the filter.".into(),
        ],
    );
    code_cards::create(
        &conn,
        dev,
        &CardInput {
            code: "E24".into(),
            meaning: "Drain blocked".into(),
            remedy: String::new(),
            document_id: Some(doc),
            page_no: Some(1),
        },
    )
    .unwrap();
    assert_eq!(section(&sheet(&conn, dev), "codes"), [("E24".into(), 2)]);
}
