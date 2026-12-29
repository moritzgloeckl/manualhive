//! PDFium access: page count, metadata, bookmarks, per-page text with word
//! boxes, and rendering (thumbnails, page images for OCR).
//!
//! PDFium is bound once per process (pdfium-render keeps global bindings) and
//! is not thread-safe, so all use goes through [`Doc`], which holds a global
//! lock for as long as the document is open. PDFs are hostile input: page
//! counts, outline sizes and render sizes are capped here, and callers run
//! this code on blocking threads with panics caught.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use manualhive_db::ai_figures::FigureBox;
use manualhive_db::pages::{PageInput, TocInput, WordBox};
use pdfium_render::prelude::*;
use serde_json::{Map, Value};

use crate::IngestError;
use crate::words::{CharBox, group_words};

/// The bound PDFium library.
pub struct Engine {
    pdfium: Pdfium,
    path: PathBuf,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").field("path", &self.path).finish()
    }
}

static ENGINE: OnceLock<Result<Engine, String>> = OnceLock::new();
static LOCK: Mutex<()> = Mutex::new(());
/// Interactive threads (thumbnails, page images) waiting for [`LOCK`].
static WAITERS: AtomicUsize = AtomicUsize::new(0);
/// Pipeline workers waiting for [`LOCK`].
static WORKER_WAITERS: AtomicUsize = AtomicUsize::new(0);

/// Takes the global PDFium lock, counting this thread in `waiters`
/// meanwhile.
fn take_lock_counted(waiters: &AtomicUsize) -> MutexGuard<'static, ()> {
    waiters.fetch_add(1, Ordering::SeqCst);
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    waiters.fetch_sub(1, Ordering::SeqCst);
    guard
}

/// Takes the global PDFium lock as an interactive waiter.
fn take_lock() -> MutexGuard<'static, ()> {
    take_lock_counted(&WAITERS)
}

/// The process-wide PDFium engine, loaded on first use from
/// [`crate::find_pdfium`]. The outcome (also a failure) is cached.
pub fn engine() -> Result<&'static Engine, IngestError> {
    ENGINE
        .get_or_init(|| {
            let path = crate::find_pdfium().ok_or_else(|| {
                format!(
                    "the PDFium library was not found (set {} or run scripts/dev-setup.sh)",
                    crate::ENV_PDFIUM
                )
            })?;
            let bindings = Pdfium::bind_to_library(&path)
                .map_err(|e| format!("cannot load PDFium from {}: {e}", path.display()))?;
            Ok(Engine {
                pdfium: Pdfium::new(bindings),
                path,
            })
        })
        .as_ref()
        .map_err(|e| IngestError::PdfiumUnavailable(e.clone()))
}

/// True when PDFium can be loaded.
pub fn available() -> bool {
    engine().is_ok()
}

fn pdf_error(e: PdfiumError) -> IngestError {
    match e {
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError) => {
            IngestError::Pdf("the PDF is password protected".into())
        }
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FormatError) => {
            IngestError::Pdf("not a valid PDF file (or damaged beyond repair)".into())
        }
        PdfiumError::IoError(e) => IngestError::Io(e),
        other => IngestError::Pdf(format!("PDFium: {other:?}")),
    }
}

impl Engine {
    pub fn library_path(&self) -> &Path {
        &self.path
    }

    /// Takes the global PDFium lock (waiting for other users), e.g. to record
    /// that work on a file starts before [`Locked::open`] touches it.
    pub fn lock(&'static self) -> Locked {
        Locked {
            engine: self,
            guard: take_lock(),
        }
    }

    /// Takes the global PDFium lock as a pipeline worker: while waiting,
    /// this thread counts for [`workers_waiting`](Self::workers_waiting),
    /// not for [`contended`](Self::contended).
    pub fn lock_background(&'static self) -> Locked {
        Locked {
            engine: self,
            guard: take_lock_counted(&WORKER_WAITERS),
        }
    }

    /// Whether an interactive thread is waiting for the PDFium lock (e.g. an
    /// on-demand thumbnail): long-running holders should close their
    /// document and [`yield_lock`](Self::yield_lock).
    pub fn contended(&self) -> bool {
        WAITERS.load(Ordering::SeqCst) > 0
    }

    /// Whether another pipeline worker waits for the PDFium lock (taken with
    /// [`lock_background`](Self::lock_background)). Holders yield to them
    /// only every few pages, so two workers do not reopen their files on
    /// every page.
    pub fn workers_waiting(&self) -> bool {
        WORKER_WAITERS.load(Ordering::SeqCst) > 0
    }

    /// After closing a document because the lock is [contended]
    /// (Self::contended) or [workers wait](Self::workers_waiting): waits
    /// (briefly) until the waiting threads got the lock, so the caller does
    /// not simply take it again.
    pub fn yield_lock(&self) {
        let deadline = Instant::now() + Duration::from_millis(100);
        while (WAITERS.load(Ordering::SeqCst) > 0 || WORKER_WAITERS.load(Ordering::SeqCst) > 0)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Opens a PDF file. The returned [`Doc`] holds the global PDFium lock.
    pub fn open(&'static self, path: &Path) -> Result<Doc, IngestError> {
        self.lock().open(path)
    }

    /// Builds a new PDF at `out` from pages of other PDFs, in the order
    /// given (the slim edition). Pages are imported with PDFium
    /// (`FPDF_ImportPages`): their content is copied as it is, so text
    /// stays text and nothing is rasterised.
    ///
    /// **Each source file is imported exactly once**, however many parts
    /// name it: PDFium copies the objects a page uses (fonts, pictures,
    /// inherited `/Resources`) once per import call, so a document split
    /// into several parts (pinned pages between other documents' pages)
    /// would otherwise hold a shared picture once per part. The sources
    /// are imported one after the other, each with all its pages in one
    /// call (opened, copied, closed), into a staging document. When that
    /// order is not the one asked for, the staging document is written
    /// next to `out`, closed, and its pages are copied in the final order
    /// in one more call, so they too are copied once (there is no safe
    /// page move in the PDFium binding, and `unsafe` is forbidden here).
    /// Holds the PDFium lock as a background user for the whole assembly.
    /// `step` is called after each source and once at the end
    /// ([`assembly_steps`] in all). Fails when a page index is outside its
    /// source; errors name the source by its [`AssemblyPart::name`] (its
    /// first part's), never by its path (they reach users).
    ///
    /// **Memory** grows with what is imported, not with the sources: PDFium
    /// reads a source lazily and copies only the objects of the selected
    /// pages, but it holds every copied stream (images included) in memory
    /// until the new document is written, and needs about twice their size
    /// at the peak (measured: one 3 MiB scanned page of a 90 MB source adds
    /// about 7 MiB, all 30 pages about 180 MiB). The staging document is
    /// closed before the final copy, so reordering does not double it.
    /// Callers bound the input (the slim edition caps its sources,
    /// `slim::SOURCE_CAP_BYTES` in the server).
    pub fn assemble(
        &'static self,
        parts: &[AssemblyPart],
        out: &Path,
        mut step: impl FnMut(),
    ) -> Result<usize, IngestError> {
        let _guard = take_lock_counted(&WORKER_WAITERS);
        let plan = AssemblyPlan::new(parts);
        let mut stage = self.pdfium.create_new_pdf().map_err(pdf_error)?;
        for source in &plan.sources {
            let named = |e: IngestError| match e {
                IngestError::Io(e) => IngestError::Pdf(format!("{}: {e}", source.name)),
                IngestError::Pdf(e) => IngestError::Pdf(format!("{}: {e}", source.name)),
                other => other,
            };
            let src = self
                .pdfium
                .load_pdf_from_file(source.path, None)
                .map_err(|e| named(pdf_error(e)))?;
            let count = usize::try_from(src.pages().len()).unwrap_or(0);
            if let Some(bad) = source.pages.iter().find(|&&i| i >= count) {
                return Err(IngestError::Pdf(format!(
                    "page {} is not in {} (it has {count} pages)",
                    bad + 1,
                    source.name
                )));
            }
            let at = stage.pages().len();
            stage
                .pages_mut()
                .copy_pages_from_document(&src, &page_ranges(&source.pages), at)
                .map_err(|e| named(pdf_error(e)))?;
            drop(src);
            step();
        }
        let n = plan.order.len();
        if plan.order.iter().copied().eq(0..n) {
            stage.save_to_file(out).map_err(pdf_error)?;
            drop(stage);
        } else {
            let staged = out.with_extension("stage.pdf");
            let _cleanup = RemoveOnDrop(&staged);
            stage.save_to_file(&staged).map_err(pdf_error)?;
            drop(stage);
            let src = self
                .pdfium
                .load_pdf_from_file(&staged, None)
                .map_err(pdf_error)?;
            let mut dest = self.pdfium.create_new_pdf().map_err(pdf_error)?;
            dest.pages_mut()
                .copy_pages_from_document(&src, &page_ranges(&plan.order), 0)
                .map_err(pdf_error)?;
            drop(src);
            dest.save_to_file(out).map_err(pdf_error)?;
        }
        step();
        Ok(n)
    }

    /// Opens a PDF held in memory (tests, fixtures).
    pub fn open_bytes(&'static self, bytes: Vec<u8>) -> Result<Doc, IngestError> {
        let guard = take_lock();
        let doc = self
            .pdfium
            .load_pdf_from_byte_vec(bytes, None)
            .map_err(pdf_error)?;
        Ok(Doc { doc, _guard: guard })
    }
}

/// Pages of one source PDF for [`Engine::assemble`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssemblyPart {
    pub path: PathBuf,
    /// What errors call it (a document title; never the path, which
    /// would reveal the store's layout to users).
    pub name: String,
    /// 0-based page indexes, in output order.
    pub pages: Vec<usize>,
}

/// How many times [`Engine::assemble`] calls its `step`: once per distinct
/// source with pages, and once at the end.
pub fn assembly_steps(parts: &[AssemblyPart]) -> usize {
    AssemblyPlan::new(parts).sources.len() + 1
}

/// One source file of an assembly with all the pages it gives (each once,
/// in the order first asked for).
struct AssemblySource<'p> {
    path: &'p Path,
    name: &'p str,
    pages: Vec<usize>,
}

/// The sources of an assembly, each once, and the output order as indexes
/// into the staging document (the sources' pages one after the other). A
/// page asked for more than once (in one part or several) is imported once
/// and appears in the output each time it was asked for: the slim edition
/// never asks twice (pinned pages are not repeated), other callers may.
struct AssemblyPlan<'p> {
    sources: Vec<AssemblySource<'p>>,
    order: Vec<usize>,
}

impl<'p> AssemblyPlan<'p> {
    fn new(parts: &'p [AssemblyPart]) -> Self {
        let mut sources: Vec<AssemblySource<'p>> = Vec::new();
        let mut wanted: Vec<(usize, usize)> = Vec::new();
        let mut seen: std::collections::HashMap<(usize, usize), usize> = Default::default();
        for part in parts.iter().filter(|p| !p.pages.is_empty()) {
            let s = match sources.iter().position(|s| s.path == part.path) {
                Some(s) => s,
                None => {
                    sources.push(AssemblySource {
                        path: &part.path,
                        name: &part.name,
                        pages: Vec::new(),
                    });
                    sources.len() - 1
                }
            };
            for &page in &part.pages {
                let source = &mut sources[s];
                seen.entry((s, page)).or_insert_with(|| {
                    source.pages.push(page);
                    source.pages.len() - 1
                });
                wanted.push((s, page));
            }
        }
        let mut base = Vec::with_capacity(sources.len());
        let mut at = 0;
        for s in &sources {
            base.push(at);
            at += s.pages.len();
        }
        let order = wanted
            .iter()
            .map(|&(s, page)| base[s] + seen[&(s, page)])
            .collect();
        AssemblyPlan { sources, order }
    }
}

/// Removes a temporary file when dropped.
struct RemoveOnDrop<'a>(&'a Path);

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
    }
}

/// PDFium's page range string (1-based, e.g. `1-3,7,5`) for 0-based
/// indexes, keeping their order: runs of consecutive pages become ranges.
pub fn page_ranges(pages: &[usize]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < pages.len() {
        let start = pages[i];
        let mut end = start;
        while i + 1 < pages.len() && pages[i + 1] == end + 1 {
            end += 1;
            i += 1;
        }
        out.push(if end == start {
            (start + 1).to_string()
        } else {
            format!("{}-{}", start + 1, end + 1)
        });
        i += 1;
    }
    out.join(",")
}

/// The held PDFium lock, before a document is opened.
pub struct Locked {
    engine: &'static Engine,
    guard: MutexGuard<'static, ()>,
}

impl Locked {
    /// Opens a PDF file, keeping the lock in the returned [`Doc`].
    pub fn open(self, path: &Path) -> Result<Doc, IngestError> {
        let doc = self
            .engine
            .pdfium
            .load_pdf_from_file(path, None)
            .map_err(pdf_error)?;
        Ok(Doc {
            doc,
            _guard: self.guard,
        })
    }
}

/// An open PDF document. Fields drop in order: the document is closed before
/// the lock is released.
pub struct Doc {
    doc: PdfDocument<'static>,
    _guard: MutexGuard<'static, ()>,
}

/// Longest metadata value kept (characters).
const MAX_META_LEN: usize = 1000;
/// Most bookmarks read from one document, and deepest nesting.
pub const MAX_TOC_ENTRIES: usize = 5000;
const MAX_TOC_DEPTH: usize = 16;
const MAX_TITLE_LEN: usize = 500;
/// Largest rendered bitmap (pixels) — bounds memory for hostile page sizes.
pub const MAX_RENDER_PIXELS: i64 = 40_000_000;
/// Largest bitmap a figure crop is drawn into (pixels, about 16 MB).
pub const MAX_CROP_PIXELS: i64 = 4_000_000;
/// Longest side of the page as laid out for a figure crop (pixels): a
/// tiny icon is not zoomed beyond this.
pub const MAX_CROP_ZOOM_SIDE: f64 = 6000.0;

thread_local! {
    static LAST_CROP_PIXELS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The size (pixels) of the bitmap the last [`Doc::render_crop`] of this
/// thread drew into (for tests of its memory bound).
#[doc(hidden)]
pub fn last_crop_bitmap_pixels() -> u64 {
    LAST_CROP_PIXELS.with(std::cell::Cell::get)
}

/// Most text kept per page (bytes).
pub const MAX_PAGE_TEXT_BYTES: usize = 1_000_000;
/// Most page objects looked at for images (hostile PDFs).
pub const MAX_PAGE_OBJECTS: usize = 5000;
/// Resolution of the coordinate mapping (device units per page side).
const MAP_SCALE: i32 = 1_000_000;

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

impl Doc {
    pub fn page_count(&self) -> usize {
        usize::try_from(self.doc.pages().len()).unwrap_or(0)
    }

    /// Document information (Title, Author, Subject, Keywords, Creator,
    /// Producer, CreationDate, ModDate) as a JSON object of non-empty values.
    pub fn metadata(&self) -> Value {
        let mut map = Map::new();
        for tag in self.doc.metadata().iter() {
            let value = tag.value().trim();
            if value.is_empty() {
                continue;
            }
            let key = match tag.tag_type() {
                PdfDocumentMetadataTagType::Title => "Title",
                PdfDocumentMetadataTagType::Author => "Author",
                PdfDocumentMetadataTagType::Subject => "Subject",
                PdfDocumentMetadataTagType::Keywords => "Keywords",
                PdfDocumentMetadataTagType::Creator => "Creator",
                PdfDocumentMetadataTagType::Producer => "Producer",
                PdfDocumentMetadataTagType::CreationDate => "CreationDate",
                PdfDocumentMetadataTagType::ModificationDate => "ModDate",
            };
            map.insert(key.into(), Value::String(truncate(value, MAX_META_LEN)));
        }
        Value::Object(map)
    }

    /// Bookmarks as a flat list in document order with nesting levels
    /// (capped in size and depth; page numbers are 1-based).
    pub fn toc(&self) -> Vec<TocInput> {
        let mut out = Vec::new();
        let pages = self.page_count() as i64;
        // Iterative depth-first walk: (bookmark, level).
        let mut stack: Vec<(PdfBookmark<'_>, usize)> = Vec::new();
        if let Some(root) = self.doc.bookmarks().root() {
            stack.push((root, 0));
        }
        while let Some((mark, level)) = stack.pop() {
            if out.len() >= MAX_TOC_ENTRIES {
                break;
            }
            let title = mark
                .title()
                .map(|t| truncate(t.trim(), MAX_TITLE_LEN))
                .unwrap_or_default();
            let index = match mark.destination() {
                Some(d) => d.page_index().ok(),
                None => mark.action().and_then(|a| {
                    a.as_local_destination_action()?
                        .destination()
                        .ok()?
                        .page_index()
                        .ok()
                }),
            };
            let page_no = index
                .map(|i| i64::from(i) + 1)
                .filter(|p| (1..=pages).contains(p));
            out.push(TocInput {
                level: level as i64,
                title,
                page_no,
            });
            // Push next sibling first so the child is visited first.
            if let Some(next) = mark.next_sibling() {
                stack.push((next, level));
            }
            if level + 1 < MAX_TOC_DEPTH
                && let Some(child) = mark.first_child()
            {
                stack.push((child, level + 1));
            }
            // A malformed outline can loop; the entry cap ends it.
        }
        out
    }

    fn page(&self, index: usize) -> Result<PdfPage<'_>, IngestError> {
        let i = PdfPageIndex::try_from(index).map_err(|_| IngestError::Pdf("page index".into()))?;
        self.doc.pages().get(i).map_err(pdf_error)
    }

    /// Extracts text and word boxes of a page (0-based index). Coordinates are
    /// normalized to 0..1 of the page as displayed (rotation applied), origin
    /// top-left. `page_no` of the result is `index + 1`.
    pub fn extract_page(&self, index: usize) -> Result<PageInput, IngestError> {
        let page = self.page(index)?;
        let width = f64::from(page.width().value);
        let height = f64::from(page.height().value);
        let text = page.text().map_err(pdf_error)?;
        let affine = display_map(&page);

        let mut chars = Vec::new();
        let mut all = String::new();
        // After a hyphenation marker (PDFium's U+0002 at a soft line break,
        // or a soft hyphen) the line break is dropped from the text so the
        // word halves join ("ordnungsge-|mäßen" → "ordnungsgemäßen"); the
        // word boxes stay split by line.
        let mut joining = false;
        for c in text.chars().iter() {
            let Some(ch) = c.unicode_char() else {
                continue;
            };
            if all.len() >= MAX_PAGE_TEXT_BYTES {
                break; // hostile page: keep what we have
            }
            if manualhive_core::text::is_hyphen_marker(ch) {
                joining = true;
                continue;
            }
            if joining && ch.is_whitespace() {
                if ch == '\n' || ch == '\r' {
                    chars.push(CharBox {
                        ch: '\n',
                        rect: None,
                    });
                }
                continue;
            }
            joining = false;
            if ch.is_control() && !matches!(ch, '\n' | '\t') {
                // Other control characters carry no text (and have no box).
                if ch == '\r' {
                    chars.push(CharBox { ch, rect: None });
                }
                continue;
            }
            all.push(ch);
            let rect = if ch.is_whitespace() {
                None
            } else {
                c.tight_bounds().ok().zip(affine).map(|(r, m)| {
                    let corners = [
                        (r.left().value, r.bottom().value),
                        (r.right().value, r.top().value),
                    ];
                    let pts: Vec<(f64, f64)> = corners
                        .iter()
                        .map(|&(x, y)| {
                            let (x, y) = (f64::from(x), f64::from(y));
                            (
                                (m[0] * x + m[1] * y + m[2]) * width,
                                (m[3] * x + m[4] * y + m[5]) * height,
                            )
                        })
                        .collect();
                    let (x0, x1) = (pts[0].0.min(pts[1].0), pts[0].0.max(pts[1].0));
                    let (y0, y1) = (pts[0].1.min(pts[1].1), pts[0].1.max(pts[1].1));
                    [x0, y0, x1, y1]
                })
            };
            chars.push(CharBox { ch, rect });
        }
        let mut words: Vec<WordBox> = group_words(&chars, width, height);
        for w in &mut words {
            if let std::borrow::Cow::Owned(t) = manualhive_core::clean_text(&w.text) {
                w.text = t;
            }
        }
        let all = manualhive_core::clean_text(&all).into_owned();
        let has_text = all.chars().any(|c| !c.is_whitespace());
        Ok(PageInput {
            page_no: index as i64 + 1,
            text: all,
            words,
            lang: None,
            has_text_layer: has_text,
            ocr: false,
            width_pt: Some(width),
            height_pt: Some(height),
        })
    }

    /// Renders a page (0-based) to fit `max_width` × `max_height` pixels,
    /// keeping the aspect ratio. Returns an RGB image.
    pub fn render(
        &self,
        index: usize,
        max_width: u32,
        max_height: u32,
    ) -> Result<image::RgbImage, IngestError> {
        let page = self.page(index)?;
        let (w, h) = (
            f64::from(page.width().value),
            f64::from(page.height().value),
        );
        if !(w > 0.0 && h > 0.0) {
            return Err(IngestError::Pdf("page has no size".into()));
        }
        let scale = (f64::from(max_width) / w).min(f64::from(max_height) / h);
        let pw = ((w * scale).round() as i64).max(1);
        let ph = ((h * scale).round() as i64).max(1);
        if pw * ph > MAX_RENDER_PIXELS {
            return Err(IngestError::Pdf(format!(
                "render size {pw}x{ph} is too large"
            )));
        }
        let cfg = PdfRenderConfig::new()
            .set_fixed_size(pw as i32, ph as i32)
            .render_form_data(true)
            .render_annotations(true);
        let (w, h) = (pw as u32, ph as u32);
        let bytes = draw(&page, w, h, PdfBitmapFormat::BGR, cfg)?;
        rgb_image(bytes, w, h)
    }

    /// The boxes of the page's image objects (0-based index), normalized
    /// to 0..1 of the page as displayed (rotation applied, origin
    /// top-left), in content order. At most [`MAX_PAGE_OBJECTS`] objects
    /// are looked at. Images inside form XObjects are not seen.
    pub fn image_boxes(&self, index: usize) -> Result<Vec<FigureBox>, IngestError> {
        let page = self.page(index)?;
        let Some(m) = display_map(&page) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for (i, object) in page.objects().iter().enumerate() {
            if i >= MAX_PAGE_OBJECTS {
                break;
            }
            if object.object_type() != PdfPageObjectType::Image {
                continue;
            }
            let Ok(q) = object.bounds() else { continue };
            let (l, r) = (f64::from(q.left().value), f64::from(q.right().value));
            let (b, t) = (f64::from(q.bottom().value), f64::from(q.top().value));
            let pts = [(l, b), (r, t)]
                .map(|(x, y)| (m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]));
            let bx = FigureBox {
                x0: pts[0].0.min(pts[1].0),
                y0: pts[0].1.min(pts[1].1),
                x1: pts[0].0.max(pts[1].0),
                y1: pts[0].1.max(pts[1].1),
            };
            if let Some(bx) = bx.clamped() {
                out.push(bx);
            }
        }
        Ok(out)
    }

    /// Renders the part `b` (normalized, see [`image_boxes`](Self::image_boxes))
    /// of a page so that its longer side has about `side` pixels. Only the
    /// part is rendered: the page is laid out at the zoom the part needs
    /// (its longer side at most [`MAX_CROP_ZOOM_SIDE`] pixels), but PDFium
    /// draws only into a bitmap the size of the part, at most
    /// [`MAX_CROP_PIXELS`] (a 24 pt icon on A4 never costs a full-page
    /// render). Returns an RGB image.
    pub fn render_crop(
        &self,
        index: usize,
        b: FigureBox,
        side: u32,
    ) -> Result<image::RgbImage, IngestError> {
        let page = self.page(index)?;
        let (w, h) = (
            f64::from(page.width().value),
            f64::from(page.height().value),
        );
        if !(w > 0.0 && h > 0.0) {
            return Err(IngestError::Pdf("page has no size".into()));
        }
        let (bw, bh) = ((b.x1 - b.x0) * w, (b.y1 - b.y0) * h);
        if !(bw > 0.0 && bh > 0.0) {
            return Err(IngestError::Pdf("empty figure box".into()));
        }
        let scale = (f64::from(side.max(1)) / bw.max(bh))
            .min(MAX_CROP_ZOOM_SIDE / w.max(h))
            .min((MAX_CROP_PIXELS as f64 / (bw * bh)).sqrt());
        // The page as laid out (never allocated).
        let (pw, ph) = ((w * scale).round().max(1.0), (h * scale).round().max(1.0));
        let x = (b.x0 * pw).floor().clamp(0.0, pw - 1.0);
        let y = (b.y0 * ph).floor().clamp(0.0, ph - 1.0);
        let cw = ((b.x1 * pw).ceil() - x).clamp(1.0, pw - x);
        let ch = ((b.y1 * ph).ceil() - y).clamp(1.0, ph - y);
        if cw * ch > MAX_CROP_PIXELS as f64 * 1.01 {
            return Err(IngestError::Pdf(format!(
                "crop size {cw}x{ch} is too large"
            )));
        }
        LAST_CROP_PIXELS.with(|c| c.set((cw * ch) as u64));
        // The page's top-left corner lies at (-x, -y) of the bitmap: PDFium
        // clips the drawing to the bitmap.
        let cfg = PdfRenderConfig::new()
            .set_fixed_size(pw as i32, ph as i32)
            .set_origin(-(x as i32), -(y as i32))
            .render_form_data(true)
            .render_annotations(true);
        let (cw, ch) = (cw as u32, ch as u32);
        let bytes = draw(&page, cw, ch, PdfBitmapFormat::BGR, cfg)?;
        rgb_image(bytes, cw, ch)
    }

    /// Page size in points `(width, height)` (0-based index).
    pub fn page_size(&self, index: usize) -> Result<(f64, f64), IngestError> {
        let page = self.page(index)?;
        Ok((
            f64::from(page.width().value),
            f64::from(page.height().value),
        ))
    }

    /// Renders a page at `dpi` as 8-bit grayscale (for OCR and scan
    /// fixtures). PDFium draws straight into an 8-bit buffer: an A4 page
    /// at 300 dpi costs about 9 MB, not the 100 MB of a colour bitmap and
    /// its conversions.
    pub fn render_gray(&self, index: usize, dpi: f32) -> Result<image::GrayImage, IngestError> {
        let page = self.page(index)?;
        let (w, h) = (
            f64::from(page.width().value),
            f64::from(page.height().value),
        );
        if !(w > 0.0 && h > 0.0) {
            return Err(IngestError::Pdf("page has no size".into()));
        }
        let pw = ((w / 72.0 * f64::from(dpi)).round() as i64).max(1);
        let ph = ((h / 72.0 * f64::from(dpi)).round() as i64).max(1);
        if pw * ph > MAX_RENDER_PIXELS {
            return Err(IngestError::Pdf(format!(
                "render size {pw}x{ph} is too large"
            )));
        }
        let cfg = PdfRenderConfig::new()
            .set_fixed_size(pw as i32, ph as i32)
            .render_form_data(true)
            .render_annotations(true);
        let (pw, ph) = (pw as u32, ph as u32);
        let mut bytes = draw(&page, pw, ph, PdfBitmapFormat::Gray, cfg)?;
        let stride = row_bytes(pw, 1);
        let width = pw as usize;
        if stride != width {
            for y in 1..ph as usize {
                bytes.copy_within(y * stride..y * stride + width, y * width);
            }
        }
        bytes.truncate(width * ph as usize);
        bytes.shrink_to_fit();
        image::GrayImage::from_raw(pw, ph, bytes)
            .ok_or_else(|| IngestError::Pdf("rendered bitmap has the wrong size".into()))
    }
}

/// Bytes of one bitmap row as PDFium lays it out (rounded up to 4).
fn row_bytes(width: u32, bytes_per_pixel: usize) -> usize {
    (width as usize * bytes_per_pixel).div_ceil(4) * 4
}

/// Draws `page` with `cfg` into one buffer of ours (`width` × `height`
/// pixels in `format`, rows of [`row_bytes`]): PDFium writes into it
/// directly, so no copy of the bitmap is ever made.
fn draw(
    page: &PdfPage<'_>,
    width: u32,
    height: u32,
    format: PdfBitmapFormat,
    cfg: PdfRenderConfig,
) -> Result<Vec<u8>, IngestError> {
    let bpp = match format {
        PdfBitmapFormat::Gray => 1,
        PdfBitmapFormat::BGR => 3,
        PdfBitmapFormat::BGRA | PdfBitmapFormat::BGRx => 4,
    };
    // Byte order as PDFium's format names it (BGR), swapped by the caller.
    let cfg = cfg.set_reverse_byte_order(false);
    let mut bytes = vec![0u8; row_bytes(width, bpp) * height as usize];
    {
        let mut bitmap = PdfBitmap::from_bytes(width as i32, height as i32, format, &mut bytes)
            .map_err(pdf_error)?;
        page.render_into_bitmap_with_config(&mut bitmap, &cfg)
            .map_err(pdf_error)?;
    }
    Ok(bytes)
}

/// A BGR buffer from [`draw`] as an RGB image, converted in place.
fn rgb_image(mut bytes: Vec<u8>, width: u32, height: u32) -> Result<image::RgbImage, IngestError> {
    let stride = row_bytes(width, 3);
    let row = width as usize * 3;
    for y in 0..height as usize {
        for x in (0..row).step_by(3) {
            let s = y * stride + x;
            let (b, g, r) = (bytes[s], bytes[s + 1], bytes[s + 2]);
            let d = y * row + x;
            bytes[d] = r;
            bytes[d + 1] = g;
            bytes[d + 2] = b;
        }
    }
    bytes.truncate(row * height as usize);
    image::RgbImage::from_raw(width, height, bytes)
        .ok_or_else(|| IngestError::Pdf("rendered bitmap has the wrong size".into()))
}

/// Affine map from page space (points) to normalized display space (0..1,
/// rotation applied, origin top-left), derived from three points so
/// rotation and crop offsets are honoured: `[a, b, c, d, e, f]` maps
/// `(x, y)` to `(a·x + b·y + c, d·x + e·y + f)`.
fn display_map(page: &PdfPage<'_>) -> Option<[f64; 6]> {
    let cfg = PdfRenderConfig::new().set_fixed_size(MAP_SCALE, MAP_SCALE);
    let map = |x: f32, y: f32| -> Option<(f64, f64)> {
        page.points_to_pixels(PdfPoints::new(x), PdfPoints::new(y), &cfg)
            .ok()
            .map(|(dx, dy)| {
                (
                    f64::from(dx) / f64::from(MAP_SCALE),
                    f64::from(dy) / f64::from(MAP_SCALE),
                )
            })
    };
    match (map(0.0, 0.0), map(1000.0, 0.0), map(0.0, 1000.0)) {
        (Some(o), Some(px), Some(py)) => Some([
            (px.0 - o.0) / 1000.0,
            (py.0 - o.0) / 1000.0,
            o.0,
            (px.1 - o.1) / 1000.0,
            (py.1 - o.1) / 1000.0,
            o.1,
        ]),
        _ => None,
    }
}

/// Encodes an image as PNG.
pub fn encode_png(img: &image::RgbImage) -> Result<Vec<u8>, IngestError> {
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| IngestError::Image(e.to_string()))?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Waits until `f` holds (at most 5 s).
    fn eventually(f: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !f() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    #[test]
    fn page_ranges_keep_the_order() {
        assert_eq!(page_ranges(&[0, 1, 2, 6, 4, 5]), "1-3,7,5-6");
        assert_eq!(page_ranges(&[9]), "10");
        assert_eq!(page_ranges(&[]), "");
        assert_eq!(page_ranges(&[3, 2]), "4,3");
    }

    #[test]
    fn worker_and_interactive_waiters_are_counted_apart() {
        let held = take_lock();
        let worker = std::thread::spawn(|| drop(take_lock_counted(&WORKER_WAITERS)));
        assert!(eventually(|| WORKER_WAITERS.load(Ordering::SeqCst) > 0));
        let interactive = std::thread::spawn(|| drop(take_lock()));
        assert!(eventually(|| WAITERS.load(Ordering::SeqCst) > 0));
        drop(held);
        worker.join().unwrap();
        interactive.join().unwrap();
        assert!(eventually(|| WORKER_WAITERS.load(Ordering::SeqCst) == 0));
    }
}
