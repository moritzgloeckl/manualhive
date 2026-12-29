//! OCR with the `tesseract` CLI (Apache-2.0), run as a subprocess.
//!
//! The page image (rendered by PDFium under its lock, see the pipeline) is
//! written to a temporary PGM file; tesseract runs on it with
//! `OMP_THREAD_LIMIT=1` (one core per worker; the pool bounds concurrency),
//! the household languages that are installed, and TSV output, which gives
//! every word its pixel box. Boxes are normalized to the same format as
//! PDFium word boxes ([`crate::words`]: 0..1, origin top-left). A run that
//! exceeds its timeout, or is cancelled because the pipeline stops, is
//! killed and its temporary directory removed.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use manualhive_db::pages::WordBox;

use crate::IngestError;
use crate::words::{MAX_WORDS_PER_PAGE, word_box};

/// Resolution pages are rendered at for OCR.
pub const OCR_DPI: f32 = 300.0;
/// Largest image handed to tesseract (pixels); larger pages are rendered at
/// a lower resolution.
pub const OCR_MAX_PIXELS: f64 = 36_000_000.0;
/// Default timeout of one tesseract run.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(180);
/// tesseract page segmentation: fully automatic (pages of text).
pub const PSM_AUTO: u8 = 3;
/// tesseract page segmentation: sparse text in no particular order
/// (nameplates, labels).
pub const PSM_SPARSE: u8 = 11;
/// Words recognised with less confidence (0–100) are dropped as noise.
const MIN_WORD_CONFIDENCE: f64 = 20.0;

/// An installed tesseract.
#[derive(Debug, Clone)]
pub struct Tesseract {
    pub path: PathBuf,
    /// Installed traineddata names (`eng`, `deu`, …; `osd` excluded).
    pub languages: Vec<String>,
}

static TESSERACT: OnceLock<Option<Tesseract>> = OnceLock::new();

/// The installed tesseract (found on `PATH`, probed once per process).
pub fn tesseract() -> Option<&'static Tesseract> {
    TESSERACT
        .get_or_init(|| {
            let path = crate::find_tesseract()?;
            match Tesseract::probe(path) {
                Ok(t) => Some(t),
                Err(e) => {
                    tracing::warn!("tesseract is not usable, OCR disabled: {e}");
                    None
                }
            }
        })
        .as_ref()
}

/// Makes [`tesseract`] return `t` for the rest of the process (tests use a
/// fake tesseract). Returns `false` when tesseract had already been looked
/// up (then nothing changes).
#[doc(hidden)]
pub fn use_tesseract(t: Tesseract) -> bool {
    TESSERACT.set(Some(t)).is_ok()
}

/// Runs `cmd` with a timeout, killing it when the time is up or when
/// `cancelled` returns `true` (checked every 20 ms; the error is then
/// [`IngestError::Stopped`]). Output goes to files the caller set up;
/// returns the exit status.
fn run_with_timeout(
    mut cmd: Command,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<std::process::ExitStatus, IngestError> {
    let mut child = cmd.stdin(Stdio::null()).spawn()?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(IngestError::Stopped);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(IngestError::Ocr(format!(
                "OCR timed out after {} s",
                timeout.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl Tesseract {
    /// Checks the binary and lists its installed languages.
    pub fn probe(path: PathBuf) -> Result<Self, IngestError> {
        let dir = tempfile::tempdir()?;
        let out = dir.path().join("langs.txt");
        let mut cmd = Command::new(&path);
        cmd.arg("--list-langs")
            .stdout(std::fs::File::create(&out)?)
            .stderr(Stdio::null());
        let status = run_with_timeout(cmd, Duration::from_secs(20), &|| false)?;
        if !status.success() {
            return Err(IngestError::Ocr(format!(
                "`tesseract --list-langs` failed ({status})"
            )));
        }
        let listing = std::fs::read_to_string(&out)?;
        Ok(Tesseract {
            path,
            languages: parse_list_langs(&listing),
        })
    }

    /// The `-l` argument for the wanted languages (tesseract codes, in
    /// order): those installed, joined by `+`. Falls back to `eng`, then to
    /// any installed language; `None` when none is installed.
    pub fn lang_arg(&self, wanted: &[&str]) -> Option<String> {
        let have: Vec<&str> = wanted
            .iter()
            .copied()
            .filter(|w| self.languages.iter().any(|l| l == w))
            .collect();
        if !have.is_empty() {
            return Some(have.join("+"));
        }
        if self.languages.iter().any(|l| l == "eng") {
            return Some("eng".into());
        }
        self.languages.first().cloned()
    }

    /// Recognises the text of an 8-bit grayscale image rendered at `dpi`.
    /// tesseract is killed when `timeout` passes or `cancelled` returns
    /// `true`; the temporary files are removed in every case.
    pub fn recognize(
        &self,
        image: &image::GrayImage,
        dpi: f32,
        langs: &str,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<OcrPage, IngestError> {
        self.recognize_psm(image, dpi, langs, PSM_AUTO, timeout, cancelled)
    }

    /// [`recognize`](Self::recognize) with an explicit page segmentation
    /// mode ([`PSM_AUTO`] for pages, [`PSM_SPARSE`] for nameplates).
    pub fn recognize_psm(
        &self,
        image: &image::GrayImage,
        dpi: f32,
        langs: &str,
        psm: u8,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<OcrPage, IngestError> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("page.pgm");
        write_pgm(&input, image)?;
        let base = dir.path().join("out");
        let errors = dir.path().join("stderr.txt");
        let mut cmd = Command::new(&self.path);
        cmd.arg(&input)
            .arg(&base)
            .args(["-l", langs, "--psm"])
            .arg(psm.to_string())
            .arg("--dpi")
            .arg(format!("{}", dpi.round() as u32))
            .arg("tsv")
            .env("OMP_THREAD_LIMIT", "1")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&errors)?);
        let status = run_with_timeout(cmd, timeout, cancelled)?;
        if !status.success() {
            let msg = std::fs::read_to_string(&errors).unwrap_or_default();
            let msg: String = msg.trim().chars().take(300).collect();
            return Err(IngestError::Ocr(format!(
                "tesseract failed ({status}): {msg}"
            )));
        }
        let tsv = std::fs::read_to_string(base.with_extension("tsv"))?;
        Ok(parse_tsv(&tsv, image.width(), image.height()))
    }
}

/// Installed languages from `tesseract --list-langs` output.
pub fn parse_list_langs(listing: &str) -> Vec<String> {
    listing
        .lines()
        .skip_while(|l| !l.starts_with("List of available languages"))
        .skip(1)
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != "osd" && !l.contains(' '))
        .map(str::to_owned)
        .collect()
}

/// Writes a binary PGM (tesseract/leptonica read it without decoding cost).
fn write_pgm(path: &Path, img: &image::GrayImage) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    write!(f, "P5\n{} {}\n255\n", img.width(), img.height())?;
    f.write_all(img.as_raw())?;
    f.flush()
}

/// Text and word boxes recognised on a page.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OcrPage {
    /// Words separated by spaces, lines by `\n`, paragraphs by a blank line.
    pub text: String,
    pub words: Vec<WordBox>,
}

/// Parses tesseract TSV output (`level page_num block_num par_num line_num
/// word_num left top width height conf text`) of an image of
/// `width`×`height` pixels.
pub fn parse_tsv(tsv: &str, width: u32, height: u32) -> OcrPage {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let mut page = OcrPage::default();
    let mut last_line: Option<(u32, u32, u32)> = None;
    let mut last_par: Option<(u32, u32)> = None;
    for row in tsv.lines().skip(1) {
        let cols: Vec<&str> = row.split('\t').collect();
        if cols.len() < 12 || cols[0] != "5" {
            continue;
        }
        let num = |i: usize| cols[i].trim().parse::<u32>().ok();
        let (Some(block), Some(par), Some(line)) = (num(2), num(3), num(4)) else {
            continue;
        };
        let (Some(left), Some(top), Some(bw), Some(bh)) = (num(6), num(7), num(8), num(9)) else {
            continue;
        };
        let conf = cols[10].trim().parse::<f64>().unwrap_or(-1.0);
        let text = cols[11..].join("\t");
        let text = text.trim();
        if conf < MIN_WORD_CONFIDENCE || !text.chars().any(char::is_alphanumeric) {
            continue;
        }
        if page.words.len() >= MAX_WORDS_PER_PAGE {
            break;
        }
        if !page.text.is_empty() {
            page.text.push_str(if last_par != Some((block, par)) {
                "\n\n"
            } else if last_line != Some((block, par, line)) {
                "\n"
            } else {
                " "
            });
        }
        last_par = Some((block, par));
        last_line = Some((block, par, line));
        page.text.push_str(text);
        let (x0, y0) = (f64::from(left) / w, f64::from(top) / h);
        let (x1, y1) = (f64::from(left + bw) / w, f64::from(top + bh) / h);
        page.words.push(word_box(text.to_owned(), [x0, y0, x1, y1]));
    }
    page
}

/// Resolution to render a page of `width_pt`×`height_pt` points at for OCR:
/// [`OCR_DPI`], lowered so the image stays within [`OCR_MAX_PIXELS`].
pub fn render_dpi(width_pt: f64, height_pt: f64) -> f32 {
    let (w, h) = (width_pt.max(1.0) / 72.0, height_pt.max(1.0) / 72.0);
    let full = f64::from(OCR_DPI);
    if w * full * h * full <= OCR_MAX_PIXELS {
        OCR_DPI
    } else {
        (OCR_MAX_PIXELS / (w * h)).sqrt().floor().max(1.0) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_langs_output() {
        let out = "List of available languages in \"/usr/share/tessdata/\" (3):\ndeu\neng\nosd\n";
        assert_eq!(parse_list_langs(out), ["deu", "eng"]);
        assert!(parse_list_langs("").is_empty());
    }

    #[test]
    fn language_argument() {
        let t = Tesseract {
            path: "tesseract".into(),
            languages: vec!["deu".into(), "eng".into()],
        };
        assert_eq!(
            t.lang_arg(&["fra", "deu", "eng"]).as_deref(),
            Some("deu+eng")
        );
        assert_eq!(t.lang_arg(&["fra"]).as_deref(), Some("eng"));
        let t = Tesseract {
            path: "tesseract".into(),
            languages: vec!["deu".into()],
        };
        assert_eq!(t.lang_arg(&["fra"]).as_deref(), Some("deu"));
        let t = Tesseract {
            path: "tesseract".into(),
            languages: vec![],
        };
        assert_eq!(t.lang_arg(&["eng"]), None);
    }

    #[test]
    fn tsv_becomes_text_and_normalized_boxes() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
            1\t1\t0\t0\t0\t0\t0\t0\t1000\t2000\t-1\t\n\
            4\t1\t1\t1\t1\t0\t100\t200\t400\t50\t-1\t\n\
            5\t1\t1\t1\t1\t1\t100\t200\t150\t50\t96.5\tError\n\
            5\t1\t1\t1\t1\t2\t300\t200\t100\t50\t91\tF05\n\
            5\t1\t1\t1\t2\t1\t100\t300\t100\t50\t90\tdrain\n\
            5\t1\t1\t1\t2\t2\t250\t300\t100\t50\t5\t~~\n\
            5\t1\t1\t1\t2\t3\t250\t300\t100\t50\t95\t--\n\
            5\t1\t2\t1\t1\t1\t100\t900\t200\t50\t88\tblocked\n\
            5\t1\t2\t1\t1\t2\tx\t900\t200\t50\t88\tbad\n";
        let p = parse_tsv(tsv, 1000, 2000);
        assert_eq!(p.text, "Error F05\ndrain\n\nblocked");
        let texts: Vec<&str> = p.words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["Error", "F05", "drain", "blocked"]);
        let f05 = &p.words[1];
        assert_eq!((f05.x, f05.y, f05.w, f05.h), (0.3, 0.1, 0.1, 0.025));
        assert!(parse_tsv("", 0, 0).words.is_empty());
    }

    #[test]
    fn render_resolution_is_capped() {
        assert_eq!(render_dpi(595.0, 842.0), OCR_DPI);
        let dpi = render_dpi(5000.0, 5000.0);
        assert!(dpi < OCR_DPI);
        let px = (5000.0 / 72.0 * f64::from(dpi)).powi(2);
        assert!(px <= OCR_MAX_PIXELS, "{px}");
    }

    #[test]
    fn a_hanging_process_is_killed() {
        if !cfg!(unix) {
            return;
        }
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let start = Instant::now();
        let err = run_with_timeout(cmd, Duration::from_millis(200), &|| false).unwrap_err();
        assert!(matches!(err, IngestError::Ocr(_)), "{err}");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    /// A stand-in tesseract that records its input image path and hangs.
    #[cfg(unix)]
    #[test]
    fn cancelled_recognition_kills_tesseract_and_removes_its_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("input-path.txt");
        let script = dir.path().join("fake-tesseract");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$1\" > '{}'\nexec sleep 30\n",
                record.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let t = Tesseract {
            path: script,
            languages: vec!["eng".into()],
        };
        let img = image::GrayImage::new(20, 20);
        let start = Instant::now();
        let record2 = record.clone();
        // Cancel once the fake tesseract is running (it wrote its record).
        let err = t
            .recognize(&img, 300.0, "eng", Duration::from_secs(60), &|| {
                std::fs::read_to_string(&record2).is_ok_and(|s| s.ends_with('\n'))
            })
            .unwrap_err();
        assert!(matches!(err, IngestError::Stopped), "{err}");
        assert!(start.elapsed() < Duration::from_secs(10));
        let input = PathBuf::from(std::fs::read_to_string(&record).unwrap().trim());
        assert!(input.ends_with("page.pgm"), "{}", input.display());
        assert!(!input.exists());
        assert!(
            !input.parent().unwrap().exists(),
            "temporary directory left behind"
        );
    }

    #[test]
    fn a_cancelled_process_is_killed() {
        if !cfg!(unix) {
            return;
        }
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let start = Instant::now();
        let cancel_at = start + Duration::from_millis(100);
        let err = run_with_timeout(cmd, Duration::from_secs(60), &|| {
            Instant::now() >= cancel_at
        })
        .unwrap_err();
        assert!(matches!(err, IngestError::Stopped), "{err}");
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
