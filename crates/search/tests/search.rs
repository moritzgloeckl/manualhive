//! Search behaviour over a real SQLite database and a real Tantivy index on
//! disk, filled from the fixture corpus (EN/DE/FR pages, E2 vs E24, an OCR'd
//! F05, détartrer, Entkalkung, filter/descale).

use manualhive_db::{Database, documents, search_queue};
use manualhive_search::fixtures::{self, Corpus};
use manualhive_search::{
    MARKER_FILE, MatchKind, Search, SearchError, SearchRequest, SearchResults, index_dir,
};

struct Fixture {
    dir: tempfile::TempDir,
    db: Database,
    corpus: Corpus,
    search: Search,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_in_dir(dir.path()).unwrap();
    let corpus = fixtures::insert_corpus(&db.connect().unwrap());
    let search = Search::open(dir.path(), db.clone()).unwrap();
    assert!(search.is_rebuilding(), "a new index needs a build");
    search.sync().unwrap();
    assert!(!search.is_rebuilding());
    Fixture {
        dir,
        db,
        corpus,
        search,
    }
}

impl Fixture {
    fn run(&self, q: &str) -> SearchResults {
        self.search.search(&SearchRequest::new(q)).unwrap()
    }

    fn pages(&self, q: &str) -> Vec<(i64, i64)> {
        self.run(q)
            .hits
            .iter()
            .map(|h| (h.document_id, h.page_no))
            .collect()
    }

    fn pages_on(&self, q: &str, device: i64) -> Vec<(i64, i64)> {
        let mut req = SearchRequest::new(q);
        req.device = Some(device);
        self.search
            .search(&req)
            .unwrap()
            .hits
            .iter()
            .map(|h| (h.document_id, h.page_no))
            .collect()
    }
}

fn highlighted(h: &manualhive_search::Hit) -> Vec<String> {
    let chars: Vec<char> = h.snippet.text.chars().collect();
    h.snippet
        .highlights
        .iter()
        .map(|[a, b]| chars[*a..*b].iter().collect())
        .collect()
}

#[test]
fn short_codes_are_exact() {
    let f = fixture();
    let dw = f.corpus.dishwasher_doc;
    let r = f.run("E2");
    assert_eq!(r.hits[0].document_id, dw);
    assert_eq!(r.hits[0].page_no, 1, "E2 page first: {:?}", f.pages("E2"));
    assert_eq!(r.hits[0].source, MatchKind::Code);
    assert_eq!(r.hits[0].codes, ["E2"]);
    assert_eq!(highlighted(&r.hits[0]), ["E2"]);
    // A code is not a prefix while it has exact hits: typing `E2`
    // never finds E24,
    // with or without a finishing space.
    assert_eq!(f.pages("E2"), vec![(dw, 1)]);
    assert_eq!(f.pages("E2 "), vec![(dw, 1)]);
    // Plain words still are (search as you type).
    assert!(!f.pages("desc").is_empty());
    assert_eq!(f.pages("E24")[0], (dw, 2));
    // Written apart, with zero padding or as an error word.
    assert_eq!(f.pages("E 24")[0], (dw, 2));
    assert_eq!(f.pages("e024")[0], (dw, 2));
}

/// A code-shaped last word is exact first and a prefix only when the exact
/// search finds nothing: typing a model number never flickers to no
/// results, and an existing `E2` is never joined by `E24` or `E20`.
#[test]
fn partial_model_numbers_fall_back_to_prefix() {
    let f = fixture();
    let c = f.corpus;
    let conn = f.db.connect().unwrap();
    fixtures::add_page(
        &conn,
        c.coffee_doc,
        9,
        "Typenschild: SMV4HCX48E, Waschtrockner WWD320.",
        "de",
        false,
    );
    fixtures::add_page(
        &conn,
        c.dishwasher_doc,
        6,
        "Error E20: water supply. Error E24: drain.",
        "en",
        false,
    );
    f.search.sync().unwrap();
    let model = (c.coffee_doc, 9);
    for q in [
        "SMV",
        "SMV4",
        "SMV4H",
        "SMV4HC",
        "SMV4HCX48E",
        "WWD",
        "WWD3",
        "WWD32",
        "WWD320",
    ] {
        assert_eq!(f.pages(q).first(), Some(&model), "{q}");
    }
    let r = f.run("WWD32");
    assert_eq!(highlighted(&r.hits[0]), ["WWD320"]);
    // Finished with a space the word is complete: no prefix, no fallback.
    assert!(f.pages("WWD32 ").is_empty());

    // E2 exists: exact only, E20/E24 neither found nor highlighted.
    let dw = c.dishwasher_doc;
    let r = f.run("E2");
    assert_eq!(f.pages("E2"), vec![(dw, 1)]);
    assert!(r.hits.iter().all(|h| highlighted(h) == ["E2"]), "{r:?}");
    let mut req = SearchRequest::new("E2");
    req.document = Some(dw);
    let r = f.search.search(&req).unwrap();
    assert_eq!(r.total, 1);
    assert_eq!(highlighted(&r.hits[0]), ["E2"]);
    // Where no E2 exists (the coffee machine's documents), typing on
    // reaches E20/E24 only through the fallback and is not empty for a
    // partial code that does exist there.
    assert!(
        f.pages_on("E2", c.coffee)
            .iter()
            .all(|(d, _)| *d == c.coffee_doc)
    );
    // A confusable all-caps word (`FIL` reads as F11, absent here) still
    // finds its prefix.
    assert!(!f.pages("FIL").is_empty());
}

#[test]
fn ocr_confusions_and_separators_find_f05() {
    let f = fixture();
    let (coffee, french) = (f.corpus.coffee_doc, f.corpus.french_doc);
    for q in ["FOS", "F-05", "F05", "f5"] {
        // F05 printed, FO5 and FOS (OCR'd) are the three code matches.
        let top: Vec<(i64, i64)> = f.pages(q).into_iter().take(3).collect();
        assert!(
            top.contains(&(coffee, 2)) && top.contains(&(french, 1)) && top.contains(&(french, 3)),
            "{q}: {top:?}"
        );
        let r = f.run(q);
        assert!(
            r.hits[..3].iter().all(|h| h.source == MatchKind::Code),
            "{q}"
        );
        assert!(r.hits[..3].iter().all(|h| h.codes == ["F5"]), "{q}");
    }
    let r = f.run("FOS");
    let ocr = r
        .hits
        .iter()
        .find(|h| h.document_id == french && h.page_no == 1)
        .unwrap();
    assert_eq!(highlighted(ocr), ["FO5"]);
    // The page where OCR read "FOS" (no digit, so no stored code) carries the
    // confusable code key: F05 and F-05 find it as a code match.
    for q in ["F05", "F-05", "FOS", "f5"] {
        let r = f.run(q);
        let hit = r
            .hits
            .iter()
            .find(|h| h.document_id == french && h.page_no == 3)
            .unwrap_or_else(|| panic!("{q}: OCR'd FOS page not found"));
        assert_eq!(hit.source, MatchKind::Code, "{q}");
        assert_eq!(hit.codes, ["F5"], "{q}");
        assert_eq!(highlighted(hit), ["FOS"], "{q}");
    }
    let r = f.run("F-05");
    let coffee_hit = r.hits.iter().find(|h| h.document_id == coffee).unwrap();
    assert_eq!(highlighted(coffee_hit), ["F05"]);
}

#[test]
fn stemming_diacritics_typos_and_prefixes() {
    let f = fixture();
    let c = f.corpus;
    let r = f.run("entkalken");
    assert_eq!(
        (r.hits[0].document_id, r.hits[0].page_no),
        (c.coffee_doc, 1)
    );
    assert_eq!(r.hits[0].source, MatchKind::Stem);
    assert_eq!(highlighted(&r.hits[0]), ["Entkalkung", "Entkalkung"]);

    let r = f.run("detartrer");
    assert_eq!(
        (r.hits[0].document_id, r.hits[0].page_no),
        (c.french_doc, 2)
    );
    assert_eq!(highlighted(&r.hits[0]), ["détartrer"]);

    let r = f.run("filtr ");
    assert_eq!(
        (r.hits[0].document_id, r.hits[0].page_no),
        (c.dishwasher_doc, 4)
    );
    assert_eq!(r.hits[0].source, MatchKind::Fuzzy);
    assert_eq!(highlighted(&r.hits[0]), ["filter"]);

    let r = f.run("deskale ");
    assert_eq!(
        (r.hits[0].document_id, r.hits[0].page_no),
        (c.dishwasher_doc, 3)
    );
    assert_eq!(highlighted(&r.hits[0])[0], "Descale");

    let r = f.run("desc");
    assert_eq!(
        (r.hits[0].document_id, r.hits[0].page_no),
        (c.dishwasher_doc, 3)
    );
    assert_eq!(r.hits[0].source, MatchKind::Prefix);
    assert!(highlighted(&r.hits[0]).contains(&"descaler".to_string()));

    // Exact words outrank typo matches; several words rank pages with more
    // of them first.
    let r = f.run("drain filters");
    assert_eq!(
        (r.hits[0].document_id, r.hits[0].page_no),
        (c.dishwasher_doc, 2)
    );
    assert!(f.pages("xyzzy").is_empty());
    assert!(f.pages("  ").is_empty());
}

#[test]
fn phrases() {
    let f = fixture();
    let dw = f.corpus.dishwasher_doc;
    assert_eq!(f.pages("\"drain pump\""), vec![(dw, 2)]);
    assert!(f.pages("\"pump drain\"").is_empty());
    // A phrase is required; other words only rank.
    assert_eq!(f.pages("water \"drain pump\""), vec![(dw, 2)]);
    let r = f.run("\"drain pump\"");
    assert_eq!(r.hits[0].source, MatchKind::Phrase);
    assert_eq!(highlighted(&r.hits[0]), ["drain pump"]);
}

#[test]
fn device_scoping_follows_links() {
    let f = fixture();
    let c = f.corpus;
    assert_eq!(f.pages_on("E24", c.dishwasher)[0], (c.dishwasher_doc, 2));
    assert!(f.pages_on("E24", c.coffee).is_empty());
    assert!(f.pages_on("entkalken", c.dishwasher).is_empty());
    let r = f.run("entkalken");
    assert_eq!(r.hits[0].device_ids, vec![c.coffee]);

    // Link the coffee manual to the dishwasher too: now in both scopes.
    let conn = f.db.connect().unwrap();
    documents::link(&conn, c.dishwasher, c.coffee_doc).unwrap();
    assert!(f.search.sync().unwrap() > 0);
    assert_eq!(
        f.pages_on("entkalken", c.dishwasher),
        vec![(c.coffee_doc, 1)]
    );
    assert_eq!(f.pages_on("entkalken", c.coffee), vec![(c.coffee_doc, 1)]);
    let mut devs = f.run("entkalken").hits[0].device_ids.clone();
    devs.sort();
    assert_eq!(devs, vec![c.dishwasher, c.coffee]);

    documents::unlink(&conn, c.dishwasher, c.coffee_doc).unwrap();
    f.search.sync().unwrap();
    assert!(f.pages_on("entkalken", c.dishwasher).is_empty());
    // Inbox documents (no device) are found without a filter only.
    assert!(f.pages("detartrer").contains(&(c.french_doc, 2)));
    assert!(f.pages_on("detartrer", c.coffee).is_empty());
}

#[test]
fn page_changes_and_deletes_reach_the_index() {
    let f = fixture();
    let c = f.corpus;
    let conn = f.db.connect().unwrap();
    // Reprocessing a page (new text, new codes) replaces its entry.
    fixtures::add_page(
        &conn,
        c.dishwasher_doc,
        5,
        "Error E31: heater fault.",
        "en",
        false,
    );
    f.search.sync().unwrap();
    assert_eq!(f.pages("E31"), vec![(c.dishwasher_doc, 5)]);
    assert!(f.pages("baskets ").is_empty());
    assert_eq!(search_queue::len(&conn).unwrap(), 0);

    let before = f.search.num_pages();
    documents::delete(&conn, c.dishwasher_doc).unwrap();
    f.search.sync().unwrap();
    assert_eq!(f.search.num_pages(), before - 5);
    for q in ["E2", "E24", "descale", "\"drain pump\"", "filter"] {
        assert!(
            f.pages(q).iter().all(|(d, _)| *d != c.dishwasher_doc),
            "{q}"
        );
    }
    assert!(f.pages("E24").is_empty());
}

#[test]
fn reindex_rebuilds_an_identical_hit_list() {
    let f = fixture();
    let queries = [
        "E2",
        "E24",
        "FOS",
        "F-05",
        "entkalken",
        "detartrer",
        "filtr",
        "deskale",
        "desc",
        "\"drain pump\"",
        "water tank",
        "Err 5",
    ];
    let collect = |s: &Search| -> Vec<Vec<(i64, i64, String)>> {
        queries
            .iter()
            .map(|q| {
                s.search(&SearchRequest::new(*q))
                    .unwrap()
                    .hits
                    .iter()
                    .map(|h| (h.document_id, h.page_no, format!("{:.4}", h.score)))
                    .collect()
            })
            .collect()
    };
    let before = collect(&f.search);
    assert_eq!(f.search.rebuild().unwrap(), 10);
    assert_eq!(collect(&f.search), before);

    // Reopening a complete index needs no rebuild and gives the same hits.
    let dir = f.dir.path().to_owned();
    let Fixture { search, db, .. } = f;
    drop(search);
    let reopened = Search::open(&dir, db.clone()).unwrap();
    assert!(!reopened.is_rebuilding());
    assert_eq!(collect(&reopened), before);
    drop(reopened);

    // A missing marker (interrupted build) or garbage in the directory
    // triggers a rebuild with the same result.
    std::fs::remove_file(index_dir(&dir).join(MARKER_FILE)).unwrap();
    let s = Search::open(&dir, db.clone()).unwrap();
    assert!(s.is_rebuilding());
    assert_eq!(s.num_pages(), 0);
    s.sync().unwrap();
    assert_eq!(collect(&s), before);
    drop(s);
    std::fs::write(index_dir(&dir).join("meta.json"), b"{not json").unwrap();
    let s = Search::open(&dir, db).unwrap();
    assert!(s.is_rebuilding());
    s.sync().unwrap();
    assert_eq!(collect(&s), before);
}

#[test]
fn one_writer_per_index() {
    let f = fixture();
    match Search::open(f.dir.path(), f.db.clone()) {
        Err(SearchError::Locked) => {}
        other => panic!("expected Locked, got {other:?}"),
    }
    // A locked index is not papered over with an in-memory one (a second
    // indexer would drain the shared queue).
    match Search::open_or_in_ram(f.dir.path(), f.db.clone()) {
        Err(SearchError::Locked) => {}
        other => panic!("expected Locked, got {other:?}"),
    }
}

#[test]
fn an_index_being_built_elsewhere_is_not_wiped() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_in_dir(dir.path()).unwrap();
    fixtures::insert_corpus(&db.connect().unwrap());
    // Opened but not built yet: no marker, writer held.
    let first = Search::open(dir.path(), db.clone()).unwrap();
    assert!(!index_dir(dir.path()).join(MARKER_FILE).exists());
    for second in [
        Search::open(dir.path(), db.clone()),
        Search::open_or_in_ram(dir.path(), db.clone()),
    ] {
        match second {
            Err(SearchError::Locked) => {}
            other => panic!("expected Locked, got {other:?}"),
        }
    }
    // The first owner still works on its own directory.
    first.sync().unwrap();
    assert_eq!(first.num_pages(), 10);
    assert!(index_dir(dir.path()).join(MARKER_FILE).exists());
}

#[test]
fn unusable_index_directory_falls_back_to_memory() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_in_dir(dir.path()).unwrap();
    let corpus = fixtures::insert_corpus(&db.connect().unwrap());
    // `<data>/index` is a file, so no index directory can be created.
    std::fs::write(dir.path().join(manualhive_search::INDEX_DIR), b"not a dir").unwrap();
    assert!(Search::open(dir.path(), db.clone()).is_err());
    let ram = Search::open_or_in_ram(dir.path(), db).unwrap();
    assert!(ram.is_rebuilding());
    ram.sync().unwrap();
    assert_eq!(ram.num_pages(), 10);
    let hits = ram.search(&SearchRequest::new("detartrer")).unwrap().hits;
    assert_eq!(
        (hits[0].document_id, hits[0].page_no),
        (corpus.french_doc, 2)
    );
}

#[test]
fn code_shaped_words_on_born_digital_pages_stay_text() {
    let f = fixture();
    let conn = f.db.connect().unwrap();
    fixtures::add_page(
        &conn,
        f.corpus.coffee_doc,
        3,
        "Das FOS Modul steuert die Pumpe.",
        "de",
        false,
    );
    f.search.sync().unwrap();
    let born_digital = (f.corpus.coffee_doc, 3);
    // Not a code there: F05 does not find it ...
    assert!(!f.pages("F05").contains(&born_digital));
    // ... and FOS finds it by its text, reported as such.
    let r = f.run("FOS");
    let hit = r
        .hits
        .iter()
        .find(|h| (h.document_id, h.page_no) == born_digital)
        .unwrap();
    assert!(hit.codes.is_empty());
    assert_eq!(hit.source, MatchKind::Text);
}

#[test]
fn background_indexer_picks_up_changes() {
    let f = fixture();
    f.search.start();
    let conn = f.db.connect().unwrap();
    fixtures::add_page(
        &conn,
        f.corpus.coffee_doc,
        3,
        "Milchschaum: Düse reinigen.",
        "de",
        false,
    );
    f.search.notify();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while f.pages("Milchschaum").is_empty() {
        assert!(std::time::Instant::now() < deadline, "not indexed in time");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    f.search.shutdown();
}

#[test]
fn paging_and_totals() {
    let f = fixture();
    let all = f.run("the");
    assert!(all.total >= 4, "{}", all.total);
    let mut req = SearchRequest::new("the");
    req.limit = 2;
    let first = f.search.search(&req).unwrap();
    assert_eq!(first.hits.len(), 2);
    assert_eq!(first.total, all.total);
    req.offset = 2;
    let second = f.search.search(&req).unwrap();
    assert_eq!(second.hits[0].page_no, all.hits[2].page_no);
}

/// `cargo test --release -p manualhive-search -- --ignored bench`
/// 20,000 synthetic pages of 300 words; reports p50/p95/max over a query
/// mix (codes, words, typos, prefixes, phrases, device filter), snippets
/// included. p95 must stay below 50 ms on x86.
#[test]
#[ignore = "benchmark; run with -- --ignored bench"]
fn bench_search_20k_pages() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_in_dir(dir.path()).unwrap();
    let t = std::time::Instant::now();
    fixtures::insert_synthetic(&mut db.connect().unwrap(), 20_000, 300);
    let insert = t.elapsed();
    let search = Search::open(dir.path(), db.clone()).unwrap();
    let t = std::time::Instant::now();
    search.sync().unwrap();
    let build = t.elapsed();
    assert_eq!(search.num_pages(), 20_000);
    let queries = [
        "E24",
        "E2",
        "filter",
        "descale pump",
        "filtr",
        "deskale",
        "desc",
        "\"drain pump\"",
        "water temperature sensor",
        "error E7",
        "kalo",
        "door lock child safety",
        "heater",
        "F-05",
        "Err 5",
        "mitergal",
    ];
    let mut times = Vec::new();
    for round in 0..15 {
        for (i, q) in queries.iter().enumerate() {
            let mut req = SearchRequest::new(*q);
            if (i + round) % 4 == 0 {
                req.device = Some(1 + (i % 20) as i64);
            }
            let t = std::time::Instant::now();
            let r = search.search(&req).unwrap();
            times.push(t.elapsed());
            std::hint::black_box(r);
        }
    }
    times.sort();
    let pct = |p: f64| times[((times.len() as f64 - 1.0) * p).round() as usize];
    let (p50, p95, max) = (pct(0.5), pct(0.95), *times.last().unwrap());
    println!(
        "bench: 20000 pages (insert {insert:?}, index build {build:?}); {} queries: p50 {p50:?}, p95 {p95:?}, max {max:?}",
        times.len()
    );
    if cfg!(target_arch = "x86_64") {
        assert!(
            p95 < std::time::Duration::from_millis(50),
            "p95 {p95:?} >= 50 ms"
        );
    }
}

fn add_group(f: &Fixture, terms: &[&str]) -> i64 {
    manualhive_db::synonyms::create(
        &f.db.connect().unwrap(),
        &manualhive_db::synonyms::SynonymInput {
            terms: terms.iter().map(|t| (*t).to_owned()).collect(),
        },
    )
    .unwrap()
    .id
}

/// A household synonym group finds pages in other languages, below
/// the literal word, highlighted; deleting the group removes the match.
#[test]
fn household_synonyms() {
    let f = fixture();
    let c = f.corpus;
    assert_eq!(f.pages("descale"), vec![(c.dishwasher_doc, 3)]);
    let group = add_group(&f, &["descale", "entkalken"]);
    let r = f.run("descale");
    let pages: Vec<(i64, i64)> = r.hits.iter().map(|h| (h.document_id, h.page_no)).collect();
    assert_eq!(pages, vec![(c.dishwasher_doc, 3), (c.coffee_doc, 1)]);
    assert!(r.hits[0].score > r.hits[1].score);
    assert_eq!(r.hits[0].source, MatchKind::Text);
    // The German page contains only "Entkalkung" (stem of entkalken).
    assert_eq!(r.hits[1].source, MatchKind::Synonym);
    assert_eq!(highlighted(&r.hits[1]), ["Entkalkung", "Entkalkung"]);
    // Membership by stem too, and from the other side.
    assert!(f.pages("descaling").contains(&(c.coffee_doc, 1)));
    assert_eq!(
        f.pages("Entkalkung"),
        vec![(c.coffee_doc, 1), (c.dishwasher_doc, 3)]
    );
    // Viewer word boxes agree.
    let syn = f.search.synonyms().unwrap();
    assert_eq!(
        manualhive_search::match_words("descale", &["Die", "Entkalkung"], Some("de"), &syn),
        [None, Some(MatchKind::Synonym)]
    );

    manualhive_db::synonyms::delete(&f.db.connect().unwrap(), group).unwrap();
    assert_eq!(f.pages("descale"), vec![(c.dishwasher_doc, 3)]);
    assert_eq!(f.pages("Entkalkung"), vec![(c.coffee_doc, 1)]);
}

/// Synonyms never expand code-shaped words: `FOS` in capitals is the code
/// F5, the lowercase word `fos` is a word.
#[test]
fn synonyms_never_expand_codes() {
    let f = fixture();
    let c = f.corpus;
    add_group(&f, &["fos", "baskets"]);
    assert!(f.pages("fos").contains(&(c.dishwasher_doc, 5)));
    let r = f.run("FOS");
    assert!(!r.hits.is_empty());
    assert!(
        r.hits.iter().all(|h| h.source == MatchKind::Code),
        "{:?}",
        f.pages("FOS")
    );
    assert!(!f.pages("FOS").contains(&(c.dishwasher_doc, 5)));
}

/// "My language only": other-language pages are hidden and counted; pages
/// of unknown language stay.
#[test]
fn language_only_hides_and_counts() {
    let f = fixture();
    let c = f.corpus;
    add_group(&f, &["descale", "entkalken", "détartrer"]);
    let run = |lang: Option<&str>| {
        let mut req = SearchRequest::new("descale");
        req.lang_only = lang.map(str::to_owned);
        f.search.search(&req).unwrap()
    };
    let all = run(None);
    assert_eq!(all.total, 3);
    assert_eq!(all.hidden_other_languages, 0);
    let en = run(Some("en"));
    assert_eq!(
        en.hits
            .iter()
            .map(|h| (h.document_id, h.page_no))
            .collect::<Vec<_>>(),
        vec![(c.dishwasher_doc, 3)]
    );
    assert_eq!((en.total, en.hidden_other_languages), (1, 2));
    let de = run(Some("de"));
    assert_eq!(de.hits[0].document_id, c.coffee_doc);
    assert_eq!((de.total, de.hidden_other_languages), (1, 2));
    // A page without a language is never hidden.
    fixtures::add_page(
        &f.db.connect().unwrap(),
        c.dishwasher_doc,
        6,
        "Descale reminder",
        "",
        false,
    );
    f.search.sync().unwrap();
    let de = run(Some("de"));
    assert_eq!(de.total, 2, "{:?}", de.hits);
}

#[test]
fn excluded_documents_are_neither_found_nor_counted() {
    let f = fixture();
    let c = f.corpus;
    add_group(&f, &["descale", "entkalken", "détartrer"]);
    let run = |exclude: Vec<i64>, lang: Option<&str>, limit: usize| {
        let mut req = SearchRequest::new("descale");
        req.exclude_documents = exclude;
        req.lang_only = lang.map(str::to_owned);
        req.limit = limit;
        f.search.search(&req).unwrap()
    };
    assert_eq!(run(vec![], None, 20).total, 3);
    let r = run(vec![c.coffee_doc], None, 20);
    assert_eq!(r.total, 2);
    assert!(r.hits.iter().all(|h| h.document_id != c.coffee_doc));
    // Other-language pages of an excluded document are not counted either.
    let r = run(vec![c.coffee_doc], Some("en"), 20);
    assert_eq!((r.total, r.hidden_other_languages), (1, 1));
    // Pagination is over the remaining pages only: a full page.
    let r = run(vec![c.coffee_doc], None, 2);
    assert_eq!(r.hits.len(), 2);
    // Excluding everything that matches: nothing, and nothing counted
    // (the code-prefix fallback does not bring it back).
    let r = run(vec![c.coffee_doc, c.dishwasher_doc, c.french_doc], None, 20);
    assert_eq!((r.total, r.hits.len(), r.hidden_other_languages), (0, 0, 0));
}

#[test]
fn only_and_excluded_pages_keep_scores_and_order() {
    let f = fixture();
    let all = f.run("the");
    assert!(all.total >= 4, "{}", all.total);
    let keys: Vec<(i64, i64)> = all
        .hits
        .iter()
        .map(|h| (h.document_id, h.page_no))
        .collect();

    // Only some pages: whether they match, with the unrestricted scores.
    let mut req = SearchRequest::new("the");
    req.only_pages = Some(vec![keys[1], keys[3], (999, 1)]);
    let only = f.search.search(&req).unwrap();
    assert_eq!(only.total, 2);
    let got: Vec<(i64, i64, f32)> = only
        .hits
        .iter()
        .map(|h| (h.document_id, h.page_no, h.score))
        .collect();
    assert_eq!(
        got,
        [
            (keys[1].0, keys[1].1, all.hits[1].score),
            (keys[3].0, keys[3].1, all.hits[3].score)
        ]
    );
    assert_eq!(only.hits[0].snippet, all.hits[1].snippet);
    req.only_pages = Some(vec![(999, 1)]);
    assert_eq!(f.search.search(&req).unwrap().total, 0);

    // Excluded pages: neither found nor counted; the rest keeps its order.
    let mut req = SearchRequest::new("the");
    req.exclude_pages = vec![keys[0], keys[2]];
    let rest = f.search.search(&req).unwrap();
    assert_eq!(rest.total, all.total - 2);
    let mut expected = keys.clone();
    expected.retain(|k| *k != keys[0] && *k != keys[2]);
    let got: Vec<(i64, i64)> = rest
        .hits
        .iter()
        .map(|h| (h.document_id, h.page_no))
        .collect();
    assert_eq!(got, expected);
    // Paging over the rest.
    req.offset = 1;
    req.limit = 1;
    let second = f.search.search(&req).unwrap();
    assert_eq!(
        (second.hits[0].document_id, second.hits[0].page_no),
        expected[1]
    );
}

/// Codes typed without their separator find them printed with one, and the
/// reverse: `F28` / `F.28`, `F5E1` / `F5 E1`, library-wide and on
/// the device.
#[test]
fn codes_typed_without_their_separator() {
    let f = fixture();
    let c = f.corpus;
    let conn = f.db.connect().unwrap();
    let pages = [
        (
            20,
            "Fault codes\nF.28 No ignition. Check that the gas valve is open.",
        ),
        (
            21,
            "Troubleshooting\nF5 E1 The door is not locked. Close the door.",
        ),
        (22, "The display shows H7E2 when the pump is blocked."),
    ];
    for (n, t) in pages {
        fixtures::add_page(&conn, c.dishwasher_doc, n, t, "en", false);
    }
    f.search.sync().unwrap();
    let dw = c.dishwasher_doc;
    for (q, page) in [
        ("F.28", 20),
        ("F28", 20),
        ("f28", 20),
        ("F 28", 20),
        ("F5 E1", 21),
        ("F5E1", 21),
        ("f5e1", 21),
        ("F05 E01", 21),
        ("H7E2", 22),
        ("H7 E2", 22),
        ("H7-E2", 22),
    ] {
        assert_eq!(
            f.pages(q).first(),
            Some(&(dw, page)),
            "{q}: {:?}",
            f.pages(q)
        );
        assert_eq!(
            f.pages_on(q, c.dishwasher).first(),
            Some(&(dw, page)),
            "{q} on the device"
        );
    }
    // Highlighted as printed.
    assert_eq!(highlighted(&f.run("F28").hits[0]), ["F.28"]);
    assert_eq!(highlighted(&f.run("F5E1").hits[0]), ["F5 E1"]);
    // A decimal or a version is no dotted code.
    assert!(f.pages("V12").is_empty());
}

/// A display code written like one (`dE`, `LE`) ranks the page that lists
/// it as a code above pages where "de"/"le" are words; written as a word it
/// changes nothing.
#[test]
fn display_codes_rank_above_the_same_words() {
    let f = fixture();
    let c = f.corpus;
    let conn = f.db.connect().unwrap();
    for n in 10..16 {
        fixtures::add_page(
            &conn,
            c.french_doc,
            n,
            "Le mode de lavage de la machine dépend de la charge et de le programme de \
             rinçage; le filtre de la pompe de vidange se nettoie de temps en temps.",
            "fr",
            false,
        );
    }
    fixtures::add_page(
        &conn,
        c.dishwasher_doc,
        30,
        "Error messages\ndE The door is not closed.\nLE Motor locked. Wait and restart.",
        "en",
        false,
    );
    // What ingest stores for an error-code table's display codes.
    let page = manualhive_db::pages::get(&conn, c.dishwasher_doc, 30).unwrap();
    let code = |raw: &str| manualhive_db::pages::Code {
        raw: raw.into(),
        normalized: manualhive_core::normalize_code(raw),
    };
    manualhive_db::pages::set_codes(&conn, page.id, &[code("dE"), code("LE")]).unwrap();
    f.search.sync().unwrap();
    let table = (c.dishwasher_doc, 30);
    for q in ["dE", "LE"] {
        let r = f.run(q);
        assert_eq!(
            (r.hits[0].document_id, r.hits[0].page_no),
            table,
            "{q}: {:?}",
            f.pages(q)
        );
        assert_eq!(r.hits[0].source, MatchKind::Code, "{q}");
    }
    // As words they find the French pages first, as before.
    for q in ["de", "le", "Le", "mode de lavage"] {
        assert_eq!(f.pages(q)[0].0, c.french_doc, "{q}: {:?}", f.pages(q));
    }
}
