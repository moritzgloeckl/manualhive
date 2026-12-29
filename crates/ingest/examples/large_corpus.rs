//! Writes the corpus of the large-import measure
//! (`MEASURE_LARGE=1 scripts/measure.sh`) into a directory: the 20 manuals
//! of `fixtures::large_corpus` (3,000 pages, 60 of them scanned, two with
//! pictures on every other page; about 60 MiB in all), and `lookups.tsv`
//! with one lookup per line: the query, the file and the 1-based page it
//! should find (0: any page of the file), and the kind (`code`,
//! `scanned-code` or `model`). Generated at run time, never stored. Needs
//! PDFium (to rasterise the scanned pages).
//!
//! Usage: `cargo run -p manualhive-ingest --example large_corpus -- <out-dir>`

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use manualhive_ingest::fixtures::{large_corpus, write_large_manual};

fn write_all(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let mut lookups = String::new();
    for m in large_corpus() {
        let path = dir.join(&m.file);
        let file = std::fs::File::create(&path)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let mut out = write_large_manual(std::io::BufWriter::new(file), &m)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        out.flush()
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        lookups.push_str(&format!("{}\t{}\t1\tmodel\n", m.model, m.file));
        for c in m.codes() {
            let kind = if c.scanned { "scanned-code" } else { "code" };
            lookups.push_str(&format!("{}\t{}\t{}\t{kind}\n", c.code, m.file, c.page));
        }
    }
    std::fs::write(dir.join("lookups.tsv"), lookups)
        .map_err(|e| format!("cannot write lookups.tsv: {e}"))
}

fn main() -> ExitCode {
    let Some(out) = std::env::args_os().nth(1) else {
        eprintln!("usage: large_corpus <out-dir>");
        return ExitCode::FAILURE;
    };
    match write_all(Path::new(&out)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("large_corpus: {e}");
            ExitCode::FAILURE
        }
    }
}
