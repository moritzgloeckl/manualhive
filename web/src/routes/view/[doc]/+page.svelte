<script lang="ts">
	import { onMount, untrack } from 'svelte';
	import { afterNavigate, goto, pushState, replaceState } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api, ApiError, isAbort } from '#lib/api/index.ts';
	import type {
		Annotation,
		DocumentDetail,
		Favorite,
		MatchBox,
		Note,
		PageData,
		Pin,
		SearchHit,
		TocEntry,
		WordBox
	} from '#lib/api/types.ts';
	import AnnotationList from '#lib/components/AnnotationList.svelte';
	import {
		excerpt,
		hasFormatControl,
		lineRects,
		MAX_NOTE_CHARS,
		quoteOf,
		wordRange,
		wordText
	} from '#lib/annotations.ts';
	import Icon from '#lib/components/Icon.svelte';
	import PageNotes from '#lib/components/PageNotes.svelte';
	import ReadAloud from '#lib/components/ReadAloud.svelte';
	import { pageLanguage } from '#lib/readaloud.ts';
	import PdfPage from '#lib/components/PdfPage.svelte';
	import Snippet from '#lib/components/Snippet.svelte';
	import PaperlessNotice from '#lib/components/PaperlessNotice.svelte';
	import SourceNotice from '#lib/components/SourceNotice.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { aiOriginLabel } from '#lib/aitext.ts';
	import { debouncedSearch } from '#lib/debounce.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { docTitle as titleOf } from '#lib/titles.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { formatLanguageMap, otherLanguagePages } from '#lib/languages.ts';
	import type { PDFDocumentProxy } from '#lib/pdf.ts';
	import { session } from '#lib/session.svelte.ts';
	import {
		clampPage,
		clampZoom,
		keyAction,
		matchNav,
		MAX_ZOOM,
		MIN_ZOOM,
		parseViewerHash,
		sameTarget,
		viewerHash,
		zoomIn,
		zoomOut,
		type ViewerTarget
	} from '#lib/viewer.ts';

	/** Widest a page is drawn at zoom 1 (CSS px). */
	const FIT_MAX = 900;

	let doc = $state<DocumentDetail | null>(null);
	let error = $state('');
	let notFound = $state(false);
	let target = $state<ViewerTarget>(parseViewerHash(location.hash));

	let pdf = $state<PDFDocumentProxy | null>(null);
	let pdfError = $state(false);
	let toc = $state<TocEntry[]>([]);
	let pins = $state<Pin[]>([]);
	let notes = $state<Note[]>([]);
	let favorite = $state<Favorite | null>(null);
	let highlights = $state<MatchBox[]>([]);
	let matchesFor = $state('');

	let zoom = $state(1);
	let scrollerWidth = $state(0);
	/** Phone layout (no rails): contents and page tools open as sheets. */
	let phone = $state(false);
	/** Phones: the find field (and its results) is shown. */
	let findOpen = $state(false);
	let contentsSheet = $state<HTMLDialogElement | null>(null);
	let toolsSheet = $state<HTMLDialogElement | null>(null);
	let contentsOpen = $state(false);
	let toolsOpen = $state(false);
	/** Height of the viewer bar, for the sticky rails below it. */
	let barHeight = $state(0);
	/** The page asked for in the link when it does not exist. */
	let clampedFrom = $state<number | null>(null);

	let findQuery = $state('');
	let findHits = $state<SearchHit[] | null>(null);
	/** Hits of the find term in other documents. */
	let otherHits = $state<SearchHit[]>([]);
	let findBusy = $state(false);
	let findError = $state('');
	/** Enter in the find field: go to the next match once the results are in. */
	let jumpOnResult = false;
	let gotoValue = $state('');

	let pageData = $state<PageData | null>(null);
	let textOpen = $state(false);

	let pinOpen = $state(false);
	let pinTitle = $state('');
	let pinDevice = $state<number | null>(null);
	let pinBusy = $state(false);
	let pinError = $state('');
	let announce = $state('');
	let favBusy = $state(false);

	// Highlights and sticky notes, loaded per page.
	let marks = $state<Annotation[]>([]);
	let canAnnotate = $state(false);
	let marksError = $state('');
	/** Adding a highlight or a sticky note. */
	let mode = $state<'none' | 'highlight' | 'note'>('none');
	/** Highlight mode: the page's words (null while loading). */
	let modeWords = $state<WordBox[] | null>(null);
	let selection = $state<[number, number] | null>(null);
	const DEFAULT_POINT = { x: 0.94, y: 0.04 };
	let notePoint = $state({ ...DEFAULT_POINT });
	let draft = $state('');
	let draftPrivate = $state(false);
	let annBusy = $state(false);
	let annError = $state('');
	let barHeading = $state<HTMLElement | null>(null);
	const modeText = $derived(modeWords ? wordText(modeWords) : null);
	const previewRects = $derived(
		modeWords && selection ? lineRects(modeWords, selection[0], selection[1]) : []
	);
	const selectedQuote = $derived(
		modeWords && selection ? quoteOf(modeWords, selection[0], selection[1]) : ''
	);

	const id = $derived(Number(page.params.doc));
	const title = $derived(doc ? titleOf(doc, doc.devices[0]?.name) : t.viewer.title);
	const pageCount = $derived(pdf?.numPages ?? doc?.page_count ?? null);
	const pageNo = $derived(clampPage(target.page, pageCount));
	const available = $derived(Math.min(Math.max(scrollerWidth - 16, 200), FIT_MAX));
	const pageNotes = $derived(notes.filter((n) => n.page_no === pageNo));
	const pagePins = $derived(pins.filter((p) => p.page_no === pageNo));
	const deviceName = (deviceId: number) => doc?.devices.find((d) => d.id === deviceId)?.name ?? '';
	const matchPages = $derived(
		findHits && findQuery.trim() === target.search
			? [...new Set(findHits.map((h) => h.page))].sort((a, b) => a - b)
			: []
	);
	const nav = $derived(matchNav(matchPages, pageNo));
	// "My language only": pages in other languages leave the page list
	// (shown dimmed on request); in-document search skips them server-side.
	const preferred = $derived(session.user?.language_only ?? null);
	const otherPages = $derived(
		doc ? otherLanguagePages(doc.language_map ?? [], preferred) : new Set<number>()
	);
	let showOtherPages = $state(false);
	const listedPages = $derived(
		pageCount
			? Array.from({ length: pageCount }, (_, i) => i + 1).filter(
					(n) => showOtherPages || n === pageNo || !otherPages.has(n)
				)
			: []
	);
	const languageMap = $derived(doc ? formatLanguageMap(doc.language_map ?? []) : '');
	let findHidden = $state(0);
	/** Devices this page can still be pinned to. */
	const pinnable = $derived(
		doc ? doc.devices.filter((d) => !pagePins.some((p) => p.device_id === d.id)) : []
	);
	/** The viewer was reached from another page of the app (history.back() stays in it). */
	let cameFromApp = $state(false);
	afterNavigate(({ from, type }) => {
		// (After a popstate it is unknown whether an entry lies before this one.)
		if (from && type !== 'popstate') cameFromApp = true;
	});
	const fallbackHref = $derived(session.canEdit ? resolve('/inbox') : resolve('/'));
	/** Linked from Paperless-ngx: the file comes through the proxy, no thumbnails. */
	const linked = $derived(doc?.kind === 'paperless');
	const fileUrl = $derived(
		doc ? (linked ? api().paperlessFileUrl(doc.id) : api().documentFileUrl(doc.id)) : ''
	);
	// --------------------------------------------------------------- loading --

	let generation = 0;

	async function load(docId: number) {
		const gen = ++generation;
		error = '';
		notFound = false;
		doc = null;
		pdf = null;
		pdfError = false;
		const a = api();
		try {
			const [d, tocList, pinList, noteList, favs] = await Promise.all([
				a.document(docId),
				a.toc(docId).catch(() => [] as TocEntry[]),
				a.documentPins(docId),
				a.notes(docId),
				a.favorites()
			]);
			if (gen !== generation) return;
			if (d.kind === 'link') {
				// Web manuals and videos have their own page.
				void goto(resolve('/link/[doc]', { doc: String(docId) }), { replaceState: true });
				return;
			}
			doc = d;
			toc = tocList;
			pins = pinList;
			notes = noteList;
			favorite = favs.find((f) => f.document_id === docId) ?? null;
			pinDevice = d.devices[0]?.id ?? null;
			recordVisit();
			void openDocument(docId, gen, d.kind === 'paperless');
		} catch (e) {
			if (gen !== generation || handleUnauthorized(e)) return;
			if (e instanceof ApiError && (e.status === 404 || e.status === 400)) notFound = true;
			else error = errorMessage(e, t.viewer.loadError);
		}
	}

	let closePdf: (() => void) | null = null;

	async function openDocument(docId: number, gen: number, paperless = false) {
		closePdf?.();
		closePdf = null;
		try {
			const { openPdf } = await import('#lib/pdf.ts');
			if (gen !== generation) return;
			const lowData =
				matchMedia('(pointer: coarse)').matches || matchMedia('(max-width: 40rem)').matches;
			const url = paperless ? api().paperlessFileUrl(docId) : api().documentPdfUrl(docId);
			const task = openPdf(url, { lowData });
			closePdf = () => task.destroy();
			const proxy = await task.promise;
			if (gen !== generation) return;
			pdf = proxy;
		} catch (e) {
			if (gen !== generation) return;
			console.warn('pdf.js could not open the document', e);
			pdfError = true;
		}
	}

	$effect(() => {
		const docId = id;
		untrack(() => void load(docId));
	});

	function recordVisit() {
		if (!doc) return;
		api()
			.recordRecent({ document_id: doc.id, page_no: pageNo })
			.catch(() => {});
	}

	// A link to a page past the end shows the last page: say so, and make
	// the address match what is shown.
	$effect(() => {
		const asked = target.page;
		const shown = pageNo;
		if (!pageCount || asked === shown) return;
		untrack(() => {
			clampedFrom = asked;
			target = { page: shown, search: target.search };
			void replaceState(location.pathname + location.search + viewerHash(shown, target.search), {});
		});
	});

	// Highlights for the hash's search term on the current page, from the
	// stored word boxes (server-side matching, same rules as search).
	$effect(() => {
		const docId = id;
		const n = pageNo;
		const q = target.search;
		const ready = doc !== null;
		highlights = [];
		matchesFor = '';
		if (!ready || !q) return;
		const ctrl = new AbortController();
		api()
			.matches(docId, n, q, ctrl.signal)
			.then((r) => {
				highlights = r.matches;
				matchesFor = `${docId}:${n}:${q}`;
			})
			.catch((e: unknown) => {
				if (isAbort(e)) return;
				if (!handleUnauthorized(e)) matchesFor = `${docId}:${n}:${q}`;
			});
		return () => ctrl.abort();
	});

	// The page's text (for screen readers and copying), loaded when opened.
	$effect(() => {
		const docId = id;
		const n = pageNo;
		pageData = null;
		if (!textOpen || !doc) return;
		const ctrl = new AbortController();
		api()
			.page(docId, n, ctrl.signal)
			.then((p) => (pageData = p))
			.catch(() => {});
		return () => ctrl.abort();
	});

	// Highlights and sticky notes of the page shown (not for the home
	// network's guest: they are the household's own working notes).
	$effect(() => {
		const docId = id;
		const n = pageNo;
		const ready = doc !== null;
		marks = [];
		marksError = '';
		if (!ready || session.lan) return;
		const ctrl = new AbortController();
		api()
			.annotations(docId, n, ctrl.signal)
			.then((r) => {
				marks = r.annotations;
				canAnnotate = r.can_create;
			})
			.catch((e: unknown) => {
				if (isAbort(e) || handleUnauthorized(e)) return;
				marksError = t.annotations.loadError;
			});
		return () => ctrl.abort();
	});

	// Another page ends adding (its words and point belong to the old page).
	$effect(() => {
		void pageNo;
		untrack(() => {
			if (mode !== 'none') cancelMode();
		});
	});

	// Highlight mode: the page's words, to select from.
	$effect(() => {
		const docId = id;
		const n = pageNo;
		if (mode !== 'highlight') return;
		modeWords = null;
		const ctrl = new AbortController();
		api()
			.page(docId, n, ctrl.signal)
			.then((p) => (modeWords = p.words))
			.catch((e: unknown) => {
				if (isAbort(e) || handleUnauthorized(e)) return;
				modeWords = [];
			});
		return () => ctrl.abort();
	});

	// ------------------------------------------------------------ navigation --

	/** Shows page `n` (and search term `q`); `push` adds a history entry. */
	function go(n: number, q: string = target.search, push = false) {
		const next: ViewerTarget = { page: clampPage(n, pageCount), search: q.trim() };
		// A highlighted figure stays while its page and search stay.
		if (next.page === target.page && next.search === target.search) return;
		clampedFrom = null;
		target = next;
		const url = location.pathname + location.search + viewerHash(next.page, next.search);
		if (push) void pushState(url, {});
		else void replaceState(url, {});
		if (push) recordVisit();
	}

	function step(delta: number) {
		go(pageNo + delta);
	}

	function onKey(e: KeyboardEvent) {
		if (e.key === 'Escape' && mode !== 'none' && !e.defaultPrevented) {
			cancelMode();
			return;
		}
		if (e.defaultPrevented || e.altKey || e.ctrlKey || e.metaKey) return;
		const el = e.target as HTMLElement | null;
		if (el?.closest('input, textarea, select, [contenteditable="true"]')) return;
		const action = keyAction(e.key);
		if (!action) return;
		e.preventDefault();
		switch (action) {
			case 'next':
				return step(1);
			case 'prev':
				return step(-1);
			case 'first':
				return go(1);
			case 'last':
				return go(pageCount ?? pageNo);
			case 'zoomIn':
				zoom = zoomIn(zoom);
				return;
			case 'zoomOut':
				zoom = zoomOut(zoom);
				return;
			case 'zoomReset':
				zoom = 1;
		}
	}

	onMount(() => {
		const onHash = () => {
			const next = parseViewerHash(location.hash);
			// Our own rewrites (and the hashchange that follows a popstate for
			// the same hash) change nothing: keep any page-clamped notice.
			if (sameTarget(next, target)) return;
			clampedFrom = null;
			target = next;
			// A link with another search term: find that instead.
			if (next.search !== findQuery.trim()) {
				findQuery = next.search;
				if (next.search) finder.flush(next.search);
				else finder.update('');
			}
		};
		const mq = matchMedia('(max-width: 899.98px)');
		const onWide = () => {
			phone = mq.matches;
		};
		onWide();
		window.addEventListener('hashchange', onHash);
		window.addEventListener('popstate', onHash);
		mq.addEventListener('change', onWide);
		if (target.search) {
			findQuery = target.search;
			finder.flush(findQuery);
		}
		return () => {
			window.removeEventListener('hashchange', onHash);
			window.removeEventListener('popstate', onHash);
			mq.removeEventListener('change', onWide);
			finder.cancel();
			closePdf?.();
		};
	});

	// ------------------------------------------------------------ pinch zoom --

	// Plain bookkeeping for the gesture, not reactive state.
	// eslint-disable-next-line svelte/prefer-svelte-reactivity
	const pointers = new Map<number, { x: number; y: number }>();
	let pinchStart = 0;
	let pinchZoom = 1;
	let pinchScale = $state(1);
	/** The zoom shown (and announced), pinch included. */
	const shownZoom = $derived(Math.round(zoom * pinchScale * 100));
	let scroller = $state<HTMLElement | null>(null);

	// Two-finger pinch on the page area: scale while pinching, re-render at
	// the new zoom when the fingers lift. (Listeners, not attributes: this is
	// a gesture shortcut for the zoom buttons, not a control of its own.)
	$effect(() => {
		const el = scroller;
		if (!el) return;
		const opts = { passive: true };
		el.addEventListener('pointerdown', pointerDown, opts);
		el.addEventListener('pointermove', pointerMove, opts);
		el.addEventListener('pointerup', pointerUp, opts);
		el.addEventListener('pointercancel', pointerUp, opts);
		return () => {
			el.removeEventListener('pointerdown', pointerDown);
			el.removeEventListener('pointermove', pointerMove);
			el.removeEventListener('pointerup', pointerUp);
			el.removeEventListener('pointercancel', pointerUp);
		};
	});

	const distance = () => {
		const [a, b] = [...pointers.values()];
		return Math.hypot(a.x - b.x, a.y - b.y);
	};

	function pointerDown(e: PointerEvent) {
		if (e.pointerType !== 'touch') return;
		pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
		if (pointers.size === 2) {
			pinchStart = distance();
			pinchZoom = zoom;
		}
	}

	function pointerMove(e: PointerEvent) {
		if (!pointers.has(e.pointerId)) return;
		pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
		if (pointers.size === 2 && pinchStart > 0) {
			const z = clampZoom((pinchZoom * distance()) / pinchStart);
			pinchScale = z / zoom;
		}
	}

	function pointerUp(e: PointerEvent) {
		if (!pointers.delete(e.pointerId)) return;
		if (pointers.size < 2 && pinchStart > 0) {
			zoom = clampZoom(zoom * pinchScale);
			pinchScale = 1;
			pinchStart = 0;
		}
	}

	// ------------------------------------------------------------------ find --

	const finder = debouncedSearch(250, {
		run: async (q, signal) => {
			const a = api();
			const [own, all] = await Promise.all([
				a.search(q, { document: id, limit: 50 }, signal),
				// "In other places" is a bonus: its failure must not fail Find.
				a.search(q, { limit: 20 }, signal).catch(() => null)
			]);
			return { own, all };
		},
		onStart: () => {
			findBusy = true;
			findError = '';
		},
		onResult: (q, { own, all }) => {
			findBusy = false;
			findHits = [...own.hits].sort((a, b) => a.page - b.page);
			findHidden = own.hidden_other_languages ?? 0;
			otherHits = (all?.hits ?? []).filter((h) => h.document.id !== id).slice(0, 8);
			if (q !== findQuery.trim()) return;
			// Highlight the term on the page shown; Enter moves on to a match.
			if (q !== target.search) go(pageNo, q);
			if (jumpOnResult) {
				jumpOnResult = false;
				const pages = [...new Set(findHits.map((h) => h.page))].sort((a, b) => a - b);
				const dest = matchNav(pages, pageNo).next ?? pages[0];
				if (dest !== undefined && dest !== pageNo) go(dest, q, true);
			}
		},
		onError: (_q, e) => {
			findBusy = false;
			if (!handleUnauthorized(e)) findError = errorMessage(e, t.viewer.findError);
		},
		onClear: () => {
			findBusy = false;
			findHits = null;
			findHidden = 0;
			otherHits = [];
			jumpOnResult = false;
			if (target.search) go(pageNo, '');
		}
	});

	function closeSheets() {
		contentsSheet?.close();
		toolsSheet?.close();
	}

	/** Shows page `n` from a list (contents, thumbnails, matches). */
	function pick(n: number, q: string = target.search) {
		go(n, q, true);
		closeSheets();
		if (phone) findOpen = false;
	}

	function openHit(hit: SearchHit) {
		pick(hit.page, findQuery.trim());
	}

	function submitFind(e: SubmitEvent) {
		e.preventDefault();
		const q = findQuery.trim();
		if (!q) return;
		if (findHits && q === target.search) {
			const dest = nav.next ?? matchPages[0];
			if (dest !== undefined && dest !== pageNo) go(dest, q, true);
			return;
		}
		jumpOnResult = true;
		finder.flush(q);
	}

	function clearFind() {
		findQuery = '';
		finder.update('');
		if (target.search) go(pageNo, '');
	}

	function submitGoto(e: SubmitEvent) {
		e.preventDefault();
		const n = Number.parseInt(gotoValue, 10);
		if (Number.isFinite(n)) pick(n);
	}

	// -------------------------------------------------------- favorite & pins --

	async function toggleFavorite() {
		if (!doc) return;
		favBusy = true;
		try {
			if (favorite) {
				await api().removeFavorite(favorite.id);
				favorite = null;
			} else {
				favorite = await api().addFavorite({ document_id: doc.id });
			}
		} catch (e) {
			if (!handleUnauthorized(e)) announce = errorMessage(e);
		} finally {
			favBusy = false;
		}
	}

	/** The title of the TOC entry this page belongs to (a pin title suggestion). */
	function sectionTitle(n: number): string {
		let best = '';
		for (const entry of toc) {
			if (entry.page_no !== null && entry.page_no <= n) best = entry.title;
		}
		return best;
	}

	function openPinForm() {
		pinTitle = sectionTitle(pageNo);
		pinError = '';
		pinOpen = true;
	}

	async function savePin(e: SubmitEvent) {
		e.preventDefault();
		if (!doc || pinDevice === null) return;
		if (!pinTitle.trim()) {
			pinError = t.viewer.pinTitleRequired;
			return;
		}
		pinBusy = true;
		pinError = '';
		try {
			const pin = await api().createPin(pinDevice, {
				document_id: doc.id,
				page_no: pageNo,
				title: pinTitle.trim()
			});
			pins = [...pins, pin];
			pinOpen = false;
			announce = fmt(t.viewer.pinDone, { device: deviceName(pin.device_id) });
		} catch (e) {
			if (!handleUnauthorized(e)) pinError = errorMessage(e);
		} finally {
			pinBusy = false;
		}
	}

	async function removePin(pin: Pin) {
		try {
			await api().deletePin(pin.id);
			pins = pins.filter((p) => p.id !== pin.id);
		} catch (e) {
			if (!handleUnauthorized(e)) announce = errorMessage(e);
		}
	}

	// ------------------------------------------------------------ annotations --

	function startMode(kind: 'highlight' | 'note') {
		closeSheets();
		mode = kind;
		selection = null;
		draft = '';
		draftPrivate = false;
		annError = '';
		notePoint = { ...DEFAULT_POINT };
		// Bring the bar into view and to the screen reader's attention.
		setTimeout(() => barHeading?.focus(), 0);
	}

	function cancelMode() {
		mode = 'none';
		selection = null;
		modeWords = null;
		annError = '';
		document.getSelection()?.removeAllRanges();
	}

	/** The selection on the page chose words. */
	function pageSelect(r: [number, number] | null) {
		if (r) selection = r;
	}

	function placeNote(p: { x: number; y: number }) {
		notePoint = p;
	}

	/** The selection in the page-text field chose words. */
	function fieldSelect(e: Event) {
		const el = e.currentTarget as HTMLTextAreaElement;
		if (!modeText) return;
		const r = wordRange(modeText, el.selectionStart, el.selectionEnd);
		if (r || el.selectionStart !== el.selectionEnd) selection = r;
	}

	function checkDraft(required: boolean): string | null {
		const text = draft.trim();
		if (required && !text) return t.annotations.noteRequired;
		if (Array.from(text).length > MAX_NOTE_CHARS)
			return fmt(t.annotations.tooLong, { max: MAX_NOTE_CHARS });
		if (hasFormatControl(text)) return t.annotations.hiddenChars;
		return null;
	}

	async function saveMark(e: SubmitEvent) {
		e.preventDefault();
		if (!doc) return;
		const problem = checkDraft(mode === 'note');
		if (problem) {
			annError = problem;
			return;
		}
		const sel = selection;
		if (mode === 'highlight' && !sel) {
			annError = t.annotations.nothingSelected;
			return;
		}
		annBusy = true;
		annError = '';
		try {
			const body = draft.trim();
			const mark =
				mode === 'highlight' && sel
					? await api().createAnnotation(doc.id, {
							kind: 'highlight',
							page_no: pageNo,
							from: sel[0],
							to: sel[1],
							quote: selectedQuote,
							body,
							private: draftPrivate
						})
					: await api().createAnnotation(doc.id, {
							kind: 'note',
							page_no: pageNo,
							x: notePoint.x,
							y: notePoint.y,
							body,
							private: draftPrivate
						});
			marks = [...marks, mark];
			cancelMode();
			announce = t.annotations.created;
		} catch (err) {
			if (!handleUnauthorized(err)) annError = errorMessage(err);
		} finally {
			annBusy = false;
		}
	}

	function marksChanged(change: { mark?: Annotation; removed?: number }) {
		if (change.removed !== undefined) {
			marks = marks.filter((m) => m.id !== change.removed);
			announce = t.annotations.deleted;
		}
		const mark = change.mark;
		if (mark) marks = marks.map((m) => (m.id === mark.id ? mark : m));
	}

	function notesChanged(change: { note?: Note; removed?: number }) {
		if (change.removed !== undefined) notes = notes.filter((n) => n.id !== change.removed);
		const note = change.note;
		if (note) {
			notes = notes.some((n) => n.id === note.id)
				? notes.map((n) => (n.id === note.id ? note : n))
				: [...notes, note];
		}
	}
</script>

<svelte:window onkeydown={onKey} />

<svelte:head>
	<title>{fmt(t.viewer.page, { page: pageNo })} · {title} · {t.app.name}</title>
</svelte:head>

{#snippet backPlain()}
	<!-- No device to go back to (phones have no app bars here): back in the
	     history if the app came here, else to the start page. -->
	<a
		class="back"
		href={fallbackHref}
		aria-label={t.viewer.backPlain}
		data-testid="viewer-back"
		onclick={(e) => {
			if (cameFromApp) {
				e.preventDefault();
				history.back();
			}
		}}
	>
		<Icon name="back" size={18} />
	</a>
{/snippet}

{#snippet prevBtn()}
	<button
		type="button"
		class="btn icon"
		onclick={() => step(-1)}
		disabled={pageNo <= 1}
		aria-label={t.viewer.prev}
		title={t.viewer.prev}
	>
		<Icon name="back" size={18} />
	</button>
{/snippet}

{#snippet nextBtn()}
	<button
		type="button"
		class="btn icon"
		onclick={() => step(1)}
		disabled={pageCount !== null && pageNo >= pageCount}
		aria-label={t.viewer.next}
		title={t.viewer.next}
	>
		<Icon name="chev" size={18} />
	</button>
{/snippet}

{#snippet pageIndicator()}
	<span class="pageinfo" aria-live="polite" data-testid="page-indicator">
		{pageCount
			? fmt(t.viewer.pageOf, { page: pageNo, count: pageCount })
			: fmt(t.viewer.page, { page: pageNo })}
	</span>
{/snippet}

{#snippet zoomBtns()}
	<button
		type="button"
		class="btn icon"
		onclick={() => (zoom = zoomOut(zoom))}
		disabled={zoom <= MIN_ZOOM}
		aria-label={t.viewer.zoomOut}
		title={t.viewer.zoomOut}
	>
		<Icon name="minus" size={18} />
	</button>
	<button
		type="button"
		class="zoomlevel"
		onclick={() => (zoom = 1)}
		title={t.viewer.zoomReset}
		aria-label="{fmt(t.viewer.zoomLevel, { percent: shownZoom })}, {t.viewer.zoomReset}"
	>
		{shownZoom}%
	</button>
	<button
		type="button"
		class="btn icon"
		onclick={() => (zoom = zoomIn(zoom))}
		disabled={zoom >= MAX_ZOOM}
		aria-label={t.viewer.zoomIn}
		title={t.viewer.zoomIn}
	>
		<Icon name="plus" size={18} />
	</button>
{/snippet}

{#snippet star(withLabel: boolean)}
	{#if !session.lan}
		<button
			type="button"
			class="btn icon star"
			aria-pressed={favorite !== null}
			onclick={toggleFavorite}
			disabled={favBusy}
			title={favorite ? t.viewer.unfavorite : t.viewer.favorite}
		>
			<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
				<path
					d="m12 3.5 2.6 5.3 5.9.9-4.3 4.1 1 5.8L12 16.9l-5.2 2.7 1-5.8-4.3-4.1 5.9-.9z"
					stroke-width="1.7"
					stroke-linejoin="round"
				/>
			</svg>
			<span class={withLabel ? '' : 'visually-hidden'}>{t.viewer.favorite}</span>
		</button>
	{/if}
{/snippet}

{#snippet contents()}
	<section class="rail-sec" aria-labelledby="toc-h">
		<h2 id="toc-h" class="rail-h">{t.viewer.contents}</h2>
		{#if toc.length}
			<ul class="toc">
				{#each toc as entry (entry.id)}
					<li style:padding-left="{Math.min(entry.level, 4) * 0.7}rem">
						{#if entry.page_no !== null}
							<button
								type="button"
								class="link"
								aria-current={entry.page_no === pageNo ? 'page' : undefined}
								onclick={() => pick(entry.page_no!)}
							>
								<span class="toc-title">{entry.title}</span>
								<span class="pg">{entry.page_no}</span>
							</button>
						{:else}
							<span class="plain">{entry.title}</span>
						{/if}
					</li>
				{/each}
			</ul>
		{:else}
			<p class="muted small-text">{t.viewer.noToc}</p>
		{/if}
	</section>
	<section class="rail-sec" aria-labelledby="pages-h">
		<h2 id="pages-h" class="rail-h">{t.viewer.pages}</h2>
		<form class="goto" onsubmit={submitGoto}>
			<label for="goto">{t.viewer.goToPage}</label>
			<input
				id="goto"
				type="number"
				inputmode="numeric"
				min="1"
				max={pageCount ?? undefined}
				bind:value={gotoValue}
			/>
			<button type="submit" class="btn small">{t.viewer.go}</button>
		</form>
		{#if languageMap}
			<p class="lang-map small-text" data-testid="language-map">
				{fmt(t.viewer.languages, { map: languageMap })}
			</p>
		{/if}
		{#if otherPages.size}
			<p class="lang-hidden small-text" data-testid="other-pages">
				{#if showOtherPages}
					<button
						type="button"
						class="btn btn-ghost small"
						onclick={() => (showOtherPages = false)}
					>
						{t.viewer.hideOtherPages}
					</button>
				{:else}
					{plural(otherPages.size, t.viewer.otherPagesHiddenOne, t.viewer.otherPagesHidden)}
					<button type="button" class="btn btn-ghost small" onclick={() => (showOtherPages = true)}>
						{t.viewer.showOtherPages}
					</button>
				{/if}
			</p>
		{/if}
		{#if pageCount && doc}
			<ul class="thumbs" data-testid="page-list">
				{#each listedPages as n (n)}
					<li>
						<button
							type="button"
							class="thumb"
							class:other={otherPages.has(n)}
							aria-current={n === pageNo ? 'page' : undefined}
							onclick={() => pick(n)}
						>
							{#if !linked}
								<img src={api().thumbUrl(doc.id, n)} alt="" loading="lazy" />
							{/if}
							<span>{fmt(t.viewer.page, { page: n })}</span>
						</button>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
{/snippet}

{#snippet hitList()}
	{#if findError}
		<p class="alert" role="alert">{findError}</p>
	{:else if findBusy && !findHits}
		<StateMessage kind="loading" />
	{:else if findHits && findHits.length === 0}
		<p class="muted small-text" role="status">{fmt(t.viewer.findNone, { q: findQuery.trim() })}</p>
		{#if findHidden}
			<p class="muted small-text">
				{plural(findHidden, t.viewer.findHiddenOne, t.viewer.findHidden)}
			</p>
		{/if}
	{:else if findHits}
		<ul class="hits" aria-label={t.viewer.findResults}>
			{#each findHits as hit (hit.page)}
				<li>
					<button
						type="button"
						class="hit"
						aria-current={hit.page === pageNo ? 'page' : undefined}
						onclick={() => openHit(hit)}
					>
						<span class="pageref">{fmt(t.viewer.pageShort, { page: hit.page })}</span>
						<Snippet snippet={hit.snippet} />
						{#if aiOriginLabel(hit)}
							<span class="ai-origin" data-testid="ai-match">{aiOriginLabel(hit)}</span>
						{/if}
					</button>
				</li>
			{/each}
		</ul>
		{#if findHidden}
			<p class="muted small-text">
				{plural(findHidden, t.viewer.findHiddenOne, t.viewer.findHidden)}
			</p>
		{/if}
	{/if}
{/snippet}

{#snippet elsewhere()}
	{#if findHits && findQuery.trim()}
		<section class="rail-sec" aria-labelledby="other-h">
			<h2 id="other-h" class="rail-h">{fmt(t.viewer.otherPlaces, { q: findQuery.trim() })}</h2>
			{#if otherHits.length}
				<ul class="others">
					{#each otherHits as hit (`${hit.document.id}:${hit.page}`)}
						<li>
							<a
								class="other"
								href={resolve('/view/[doc]', { doc: String(hit.document.id) }) +
									viewerHash(hit.page, findQuery.trim())}
							>
								<span class="other-top">
									<span class="other-name">{hit.devices[0]?.name ?? hit.document.title}</span>
									<span class="pageref">{fmt(t.device.pinPage, { page: hit.page })}</span>
								</span>
								<Snippet snippet={hit.snippet} />
								{#if aiOriginLabel(hit)}
									<span class="ai-origin" data-testid="ai-match">{aiOriginLabel(hit)}</span>
								{/if}
							</a>
						</li>
					{/each}
				</ul>
			{:else}
				<p class="muted small-text">{t.viewer.otherNone}</p>
			{/if}
		</section>
	{/if}
{/snippet}

{#snippet pinBlock()}
	{#if doc}
		<section class="rail-sec" aria-labelledby="pins-h">
			<h2 id="pins-h" class="rail-h">{t.viewer.thisPage}</h2>
			{#each pagePins as pin (pin.id)}
				{@const label =
					doc.devices.length > 1
						? fmt(t.viewer.pinnedOn, { device: deviceName(pin.device_id), title: pin.title })
						: fmt(t.viewer.pinned, { title: pin.title })}
				{#if session.canEdit}
					<button
						type="button"
						class="pinned"
						aria-pressed="true"
						data-testid="page-pin"
						onclick={() => removePin(pin)}
					>
						<Icon name="pin" size={17} />
						<span class="pinned-text">{label}</span>
						<span class="unpin"><span aria-hidden="true" class="dot">·</span>{t.viewer.unpin}</span>
					</button>
				{:else}
					<p class="pinned" data-testid="page-pin">
						<Icon name="pin" size={17} />
						<span class="pinned-text">{label}</span>
					</p>
				{/if}
			{/each}
			{#if session.canEdit}
				{#if !doc.devices.length}
					<p class="muted small-text">{t.viewer.pinNeedsDevice}</p>
				{:else if pinOpen}
					<form class="pinform" onsubmit={savePin}>
						{#if pinError}<p class="alert" role="alert">{pinError}</p>{/if}
						<div class="field">
							<label for="pin-title">{t.viewer.pinTitle}</label>
							<input
								id="pin-title"
								type="text"
								maxlength="120"
								bind:value={pinTitle}
								aria-describedby="pin-help"
							/>
							<span class="help" id="pin-help">{t.viewer.pinTitleHelp}</span>
						</div>
						{#if pinnable.length > 1}
							<div class="field">
								<label for="pin-device">{t.viewer.pinDevice}</label>
								<select id="pin-device" bind:value={pinDevice}>
									{#each pinnable as d (d.id)}
										<option value={d.id}>{d.name}</option>
									{/each}
								</select>
							</div>
						{/if}
						<div class="actions">
							<button type="submit" class="btn btn-primary" disabled={pinBusy}>
								{t.viewer.pinSave}
							</button>
							<button type="button" class="btn" onclick={() => (pinOpen = false)}>
								{t.viewer.pinCancel}
							</button>
						</div>
					</form>
				{:else if pinnable.length}
					<button type="button" class="pinned off" aria-pressed="false" onclick={openPinForm}>
						<Icon name="pin" size={17} />
						<span class="pinned-text">{t.viewer.pinThisPage}</span>
					</button>
				{/if}
			{/if}
			{#if pagePins.length || (session.canEdit && doc.devices.length)}
				<p class="help small-text">{t.viewer.pinHelp}</p>
			{/if}
			{#if announce}<p class="ok small-text">{announce}</p>{/if}
		</section>
		<div class="rail-sec">
			<PageNotes
				docId={doc.id}
				{pageNo}
				notes={pageNotes}
				canEdit={session.canEdit}
				onchange={notesChanged}
			/>
		</div>
		{#if !session.lan}
			<div class="rail-sec">
				<AnnotationList
					{marks}
					canCreate={canAnnotate && !linked}
					loadError={marksError}
					onstart={startMode}
					onchange={marksChanged}
				/>
			</div>
		{/if}
	{/if}
{/snippet}

{#snippet annotateBar()}
	{#if mode !== 'none'}
		<section class="annobar" aria-labelledby="annobar-h" data-testid="annotate-bar">
			<h2 id="annobar-h" tabindex="-1" bind:this={barHeading}>
				{mode === 'highlight' ? t.annotations.highlight : t.annotations.addSticky}
			</h2>
			{#if mode === 'highlight'}
				{#if modeWords === null}
					<StateMessage kind="loading" />
				{:else if !modeWords.length || !modeText}
					<p class="muted">{t.annotations.noText}</p>
				{:else}
					<p class="help small-text" id="anno-help">{t.annotations.selectHelp}</p>
					<label for="anno-text">{t.annotations.selectInText}</label>
					<textarea
						id="anno-text"
						class="selectfield"
						readonly
						rows="4"
						value={modeText.text}
						aria-describedby="anno-help"
						data-testid="select-text"
						onselect={fieldSelect}
						onkeyup={fieldSelect}
						onpointerup={fieldSelect}></textarea>
					<p class="selected" role="status" data-testid="selected-quote">
						{selection
							? fmt(t.annotations.selected, { quote: excerpt(selectedQuote, 120) })
							: t.annotations.nothingSelected}
					</p>
				{/if}
			{:else}
				<p class="help small-text">{t.annotations.placeHelp}</p>
			{/if}
			{#if annError}<p class="alert" role="alert">{annError}</p>{/if}
			<form onsubmit={saveMark}>
				<div class="field">
					<label for="anno-body">
						{mode === 'note' ? t.annotations.noteText : t.annotations.comment}
					</label>
					<textarea
						id="anno-body"
						rows="2"
						maxlength={MAX_NOTE_CHARS}
						bind:value={draft}
						data-testid="annotation-body"></textarea>
				</div>
				<label class="check">
					<input type="checkbox" bind:checked={draftPrivate} aria-describedby="anno-private" />
					{t.annotations.private}
				</label>
				<p class="help small-text" id="anno-private">{t.annotations.privateHelp}</p>
				<div class="actions">
					<button
						type="submit"
						class="btn btn-primary"
						disabled={annBusy || (mode === 'highlight' && !selection)}
						data-testid="save-annotation"
					>
						{mode === 'highlight' ? t.annotations.saveHighlight : t.annotations.saveNote}
					</button>
					<button type="button" class="btn" onclick={cancelMode}>{t.annotations.cancel}</button>
				</div>
			</form>
		</section>
	{/if}
{/snippet}

{#snippet belowPage()}
	<div class="below">
		{#if doc}
			{@const docId = doc.id}
			{@const shown = pageNo}
			<ReadAloud
				pageText={async () => (await api().page(docId, shown)).text}
				lang={pageLanguage(doc.language_map ?? [], shown, pageData?.lang ?? null)}
				resetKey="{docId}:{shown}"
			/>
		{/if}
		<details class="pagetext" bind:open={textOpen}>
			<summary>{t.viewer.pageText}</summary>
			{#if pageData}
				{#if pageData.ocr}<p class="muted">{t.viewer.pageTextOcr}</p>{/if}
				{#if pageData.text.trim()}
					<p class="text">{pageData.text}</p>
				{:else}
					<p class="muted">{t.viewer.pageTextEmpty}</p>
				{/if}
			{:else}
				<StateMessage kind="loading" />
			{/if}
		</details>
		<p class="open">
			<a href="{fileUrl}#page={pageNo}">{t.viewer.openPdf}</a>
		</p>
		{#if doc && session.canEdit}
			<p class="open">
				<a href={resolve('/view/[doc]/ai', { doc: String(doc.id) })} data-testid="ai-review-link">
					{t.aiText.review}
				</a>
			</p>
		{/if}
	</div>
{/snippet}

<div
	class="viewer"
	class:phone
	data-testid="viewer"
	data-doc={id}
	data-page={pageNo}
	style:--bar-h="{barHeight}px"
>
	{#if notFound}
		{#if phone}<header class="vbar">{@render backPlain()}</header>{/if}
		<div class="container"><StateMessage kind="empty" title={t.viewer.notFound} /></div>
	{:else if error}
		{#if phone}<header class="vbar">{@render backPlain()}</header>{/if}
		<div class="container">
			<StateMessage kind="error" message={error} onretry={() => load(id)} />
		</div>
	{:else if !doc}
		{#if phone}<header class="vbar">{@render backPlain()}</header>{/if}
		<div class="container"><StateMessage kind="loading" /></div>
	{:else}
		{@const device = doc.devices[0] ?? null}
		<header class="vbar" bind:clientHeight={barHeight}>
			{#if device}
				<a
					class="back"
					href={resolve('/device/[id]', { id: String(device.id) })}
					aria-label={fmt(t.viewer.back, { device: device.name })}
				>
					<Icon name="back" size={18} />
					<span class="back-name">{device.name}</span>
				</a>
			{:else if phone}
				{@render backPlain()}
			{/if}
			{#if phone}
				<div class="vtitles">
					<h1 class="vtitle">{title}</h1>
					{@render pageIndicator()}
				</div>
			{:else}
				<h1 class="vtitle">{title}</h1>
			{/if}

			{#if !phone}
				<div class="group nav">
					{@render prevBtn()}
					{@render pageIndicator()}
					{@render nextBtn()}
				</div>
				<div class="group zoom">{@render zoomBtns()}</div>
			{/if}

			{#if phone}
				<div class="group phone-tools">
					<button
						type="button"
						class="btn icon"
						class:marked={target.search !== ''}
						aria-expanded={findOpen}
						aria-controls="find-form"
						onclick={() => (findOpen = !findOpen)}
					>
						<Icon name="search" size={19} />
						<span class="visually-hidden">{t.viewer.find}</span>
					</button>
					<button
						type="button"
						class="btn icon"
						aria-haspopup="dialog"
						aria-expanded={contentsOpen}
						onclick={() => {
							contentsSheet?.showModal();
							contentsOpen = true;
						}}
					>
						<Icon name="list" size={19} />
						<span class="visually-hidden">{t.viewer.contents}</span>
					</button>
					<button
						type="button"
						class="btn icon"
						class:marked={pagePins.length > 0 || pageNotes.length > 0 || marks.length > 0}
						aria-haspopup="dialog"
						aria-expanded={toolsOpen}
						onclick={() => {
							toolsSheet?.showModal();
							toolsOpen = true;
						}}
					>
						<Icon name="page" size={19} />
						<span class="visually-hidden">{t.viewer.thisPage}</span>
					</button>
				</div>
			{/if}

			{#if !phone || findOpen}
				<form id="find-form" class="find" role="search" onsubmit={submitFind}>
					<label for="find" class="visually-hidden">{t.viewer.findLabel}</label>
					<span class="find-box">
						<Icon name="search" size={16} />
						<input
							id="find"
							type="search"
							autocomplete="off"
							placeholder={t.viewer.findPlaceholder}
							bind:value={findQuery}
							oninput={() => finder.update(findQuery)}
						/>
						{#if findQuery.trim() && findHits && !findBusy}
							<span class="find-count" data-testid="find-count">
								{#if nav.count === 0}
									{t.viewer.findNoMatch}
								{:else if nav.index}
									{fmt(t.viewer.findPosition, { index: nav.index, count: nav.count })}
								{:else}
									{plural(nav.count, t.viewer.findPagesOne, t.viewer.findPages)}
								{/if}
							</span>
						{/if}
						{#if findQuery}
							<button
								type="button"
								class="matchbtn clearbtn"
								onclick={clearFind}
								aria-label={t.viewer.clearFind}
								title={t.viewer.clearFind}
							>
								<Icon name="close" size={15} />
							</button>
						{/if}
						<button
							type="button"
							class="matchbtn"
							disabled={nav.prev === null}
							onclick={() => nav.prev !== null && go(nav.prev, target.search, true)}
							aria-label={t.viewer.prevMatch}
							title={t.viewer.prevMatch}
						>
							<Icon name="up" size={16} />
						</button>
						<button
							type="button"
							class="matchbtn"
							disabled={nav.next === null}
							onclick={() => nav.next !== null && go(nav.next, target.search, true)}
							aria-label={t.viewer.nextMatch}
							title={t.viewer.nextMatch}
						>
							<Icon name="down" size={16} />
						</button>
					</span>
					{#if phone}
						<div class="phone-hits">
							{@render hitList()}
						</div>
					{/if}
				</form>
			{/if}

			{#if !phone}
				{@render star(false)}
				<a class="btn download" href={fileUrl} download>
					<Icon name="download" size={17} />{t.viewer.download}
				</a>
			{/if}
		</header>

		<div class="body">
			{#if !phone}
				<aside class="rail left" aria-label={t.viewer.sidebar}>
					{@render contents()}
				</aside>
			{/if}

			<div class="center">
				{#if doc.status !== 'ready' && doc.status !== 'failed'}
					<p class="info" role="status">{t.viewer.processing}</p>
				{/if}
				<SourceNotice {doc} />
				{#if linked}
					<PaperlessNotice {doc} onconverted={() => load(id)} />
				{/if}
				{#if clampedFrom !== null}
					<p class="info notice" role="status" data-testid="page-clamped">
						{fmt(t.viewer.pageClamped, { asked: clampedFrom, page: pageNo })}
					</p>
				{/if}
				{#if target.search}
					<p class="searchinfo" class:visually-hidden={phone} data-testid="search-info">
						<span class="badge">{fmt(t.viewer.searchFor, { q: target.search })}</span>
						{#if matchesFor}
							<span class="muted">
								{highlights.length
									? plural(highlights.length, t.viewer.matchesOnPageOne, t.viewer.matchesOnPage)
									: t.viewer.noMatchesOnPage}
							</span>
						{/if}
						<button type="button" class="btn btn-ghost small" onclick={clearFind}>
							{t.viewer.clearSearch}
						</button>
					</p>
				{/if}

				{@render annotateBar()}

				{#if pdfError}
					<div class="card pdferror" role="alert">
						<p>{t.viewer.pdfError}</p>
						<a class="btn btn-primary" href="{fileUrl}#page={pageNo}">{t.viewer.openPdf}</a>
					</div>
				{/if}

				<!-- A zoomed page scrolls: keyboard users must be able to focus it to scroll (WCAG 2.1.1). -->
				<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
				<div
					class="scroller"
					role="region"
					aria-label={t.viewer.pageView}
					tabindex="0"
					bind:clientWidth={scrollerWidth}
					bind:this={scroller}
				>
					<div
						class="pinch"
						style:transform={pinchScale !== 1 ? `scale(${pinchScale})` : undefined}
					>
						<PdfPage
							{pdf}
							{pageNo}
							{zoom}
							{available}
							thumbUrl={linked ? '' : api().thumbUrl(doc.id, pageNo)}
							{highlights}
							{marks}
							selectWords={mode === 'highlight' ? modeWords : null}
							preview={previewRects}
							onselectwords={pageSelect}
							placing={mode === 'note'}
							pending={mode === 'note' ? notePoint : null}
							onplace={placeNote}
							figure={target.figure && target.page === pageNo ? target.figure : null}
							figureLabel={t.viewer.figureHighlight}
							label={fmt(t.viewer.pageImage, { page: pageNo, title })}
							scrollKey={matchesFor || (target.figure ? `fig:${pageNo}` : '')}
							onscrolled={() => {
								// Phones: the page scrolls inside its own box; keep the bar in view.
								if (phone) window.scrollTo(0, 0);
							}}
							onerror={(e) => {
								console.warn('page render failed', e);
								pdfError = true;
							}}
						/>
					</div>
				</div>

				{#if phone}
					<div class="float">
						{@render prevBtn()}
						{@render zoomBtns()}
						{@render nextBtn()}
					</div>
				{/if}

				<p class="visually-hidden" role="status">{announce}</p>

				{#if !phone}{@render belowPage()}{/if}
			</div>

			{#if !phone}
				<aside class="rail right" aria-label={t.viewer.thisPage}>
					{@render pinBlock()}
					{#if findQuery.trim() && (findHits || findBusy || findError)}
						<section class="rail-sec" aria-labelledby="inside-h">
							<h2 id="inside-h" class="rail-h">
								{fmt(t.viewer.inThisDocument, { q: findQuery.trim() })}
							</h2>
							{@render hitList()}
						</section>
					{/if}
					{@render elsewhere()}
				</aside>
			{/if}
		</div>

		{#if phone}
			<dialog
				class="sheet"
				bind:this={contentsSheet}
				aria-labelledby="contents-sheet-h"
				onclose={() => (contentsOpen = false)}
			>
				<div class="sheet-head">
					<h2 id="contents-sheet-h">{title}</h2>
					<button type="button" class="btn icon" onclick={() => contentsSheet?.close()}>
						<Icon name="close" size={20} />
						<span class="visually-hidden">{t.viewer.close}</span>
					</button>
				</div>
				{@render contents()}
			</dialog>
			<dialog
				class="sheet"
				bind:this={toolsSheet}
				aria-labelledby="tools-sheet-h"
				onclose={() => (toolsOpen = false)}
			>
				<div class="sheet-head">
					<h2 id="tools-sheet-h">{fmt(t.viewer.page, { page: pageNo })}</h2>
					<button type="button" class="btn icon" onclick={() => toolsSheet?.close()}>
						<Icon name="close" size={20} />
						<span class="visually-hidden">{t.viewer.close}</span>
					</button>
				</div>
				<div class="sheet-fav">{@render star(true)}</div>
				{@render pinBlock()}
				{@render elsewhere()}
				{@render belowPage()}
			</dialog>
		{/if}
	{/if}
</div>

<style>
	.ai-origin {
		display: block;
		margin-top: 2px;
		font-size: 13px;
		font-style: italic;
		color: var(--mh-text-2);
		overflow-wrap: anywhere;
	}
	.viewer {
		width: 100%;
	}

	.annobar {
		margin: 0 auto 12px;
		max-width: 900px;
		padding: 12px 16px;
		background: var(--mh-surface);
		border: 2px solid #0b57d0;
		border-radius: var(--mh-radius-sm, 8px);
	}

	.annobar h2 {
		font-size: 1.05rem;
		margin: 0 0 6px;
	}

	.annobar .selectfield,
	.annobar textarea {
		font: inherit;
		width: 100%;
		padding: 0.5rem 0.7rem;
		border: 1px solid var(--mh-field-line);
		border-radius: var(--mh-radius-sm, 8px);
		background: var(--mh-surface);
		color: var(--mh-text);
	}

	.annobar .selected {
		margin: 6px 0;
		overflow-wrap: anywhere;
	}

	.annobar .check {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		min-height: 2.75rem;
	}

	.annobar .check input {
		width: 1.25rem;
		height: 1.25rem;
	}

	.annobar .actions {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
	}

	.container {
		padding: 24px 40px;
	}

	/* ------------------------------------------------------------- the bar */
	.vbar {
		position: sticky;
		top: 0;
		z-index: 3;
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 8px 10px;
		padding: 10px 16px;
		background: var(--mh-surface);
		border-bottom: 1px solid var(--mh-line);
	}

	.back {
		display: inline-flex;
		align-items: center;
		gap: 4px;
		min-height: var(--mh-tap);
		padding-right: 14px;
		border-right: 1px solid var(--mh-line);
		color: var(--mh-text);
		font-size: 14.5px;
		font-weight: 500;
		text-decoration: none;
		max-width: 12rem;
	}

	.back:hover .back-name {
		text-decoration: underline;
	}

	.back-name {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.vtitle {
		margin: 0;
		font-size: 15px;
		font-weight: 600;
		line-height: 1.3;
		letter-spacing: 0;
		/* Takes what is left of the row (wrapping only below 6rem). */
		flex: 1 1 0;
		min-width: 6rem;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.group {
		display: flex;
		align-items: center;
		gap: 6px;
	}

	.btn.icon {
		width: var(--mh-tap);
		padding: 0;
		flex: none;
	}

	.btn.icon :global(svg) {
		margin: 0 auto;
	}

	.pageinfo {
		min-width: 6.5rem;
		text-align: center;
		font-size: 14px;
		font-variant-numeric: tabular-nums;
	}

	.zoomlevel {
		min-width: 3.5rem;
		min-height: var(--mh-tap);
		border: 0;
		background: none;
		color: var(--mh-muted);
		font: inherit;
		font-size: 14px;
		font-variant-numeric: tabular-nums;
		cursor: pointer;
		border-radius: var(--mh-radius-sm);
	}

	.zoomlevel:hover {
		color: var(--mh-text);
		background: var(--mh-line-2);
	}

	.star {
		margin-left: auto;
	}

	.star svg {
		width: 18px;
		height: 18px;
		fill: none;
		stroke: var(--mh-honey-deep);
	}

	.star[aria-pressed='true'] svg {
		fill: var(--mh-honey);
	}

	.star[aria-pressed='true'] {
		border-color: var(--mh-honey-deep);
	}

	.find {
		flex: 0 1 15rem;
		min-width: 12rem;
	}

	.find + .star {
		margin-left: 0;
	}

	.find-box {
		display: flex;
		align-items: center;
		gap: 4px;
		min-height: var(--mh-tap);
		padding: 0 4px 0 10px;
		background: var(--mh-surface);
		border: 1px solid var(--mh-field-line);
		border-radius: var(--mh-radius-sm);
		color: var(--mh-muted);
	}

	.find-box:focus-within {
		border-color: var(--mh-honey-deep);
		box-shadow: 0 0 0 3px var(--mh-honey-soft);
	}

	.find-box input {
		flex: 1;
		min-width: 0;
		min-height: 0;
		border: 0;
		padding: 6px 4px;
		background: none;
		color: var(--mh-text);
		font: inherit;
		font-size: 14.5px;
		font-weight: 500;
		box-shadow: none;
	}

	/* The box shows the focus ring (focus-within) instead of the input. */
	.find-box input:focus-visible {
		outline: none;
	}

	.find-count {
		flex: none;
		font-size: 13px;
		color: var(--mh-muted);
		font-variant-numeric: tabular-nums;
		white-space: nowrap;
		padding: 0 4px;
	}

	.matchbtn {
		flex: none;
		display: grid;
		place-items: center;
		width: 32px;
		height: 32px;
		border: 0;
		border-radius: 6px;
		background: var(--mh-line-2);
		color: var(--mh-text);
		cursor: pointer;
	}

	.matchbtn:hover:not(:disabled) {
		background: var(--mh-honey-soft);
	}

	.matchbtn:disabled {
		color: var(--mh-faint);
		cursor: default;
	}

	.download {
		flex: none;
	}

	/* ---------------------------------------------------------- the body */
	.body {
		display: grid;
		grid-template-columns: 216px minmax(0, 1fr);
		grid-template-areas:
			'left page'
			'left right';
		align-items: start;
	}

	.rail {
		background: var(--mh-surface);
	}

	.rail.left {
		grid-area: left;
		position: sticky;
		top: var(--bar-h);
		max-height: calc(100vh - var(--bar-h));
		overflow-y: auto;
		align-self: start;
		padding: 16px 12px;
		border-right: 1px solid var(--mh-line);
		min-height: calc(100vh - var(--bar-h));
	}

	.rail.right {
		grid-area: right;
		padding: 16px 20px 24px;
		border-top: 1px solid var(--mh-line);
	}

	@media (min-width: 1280px) {
		.body {
			grid-template-columns: 216px minmax(0, 1fr) 296px;
			grid-template-areas: 'left page right';
		}

		.rail.right {
			position: sticky;
			top: var(--bar-h);
			max-height: calc(100vh - var(--bar-h));
			min-height: calc(100vh - var(--bar-h));
			overflow-y: auto;
			border-top: 0;
			border-left: 1px solid var(--mh-line);
		}
	}

	.center {
		grid-area: page;
		min-width: 0;
		padding: 20px 24px 32px;
		background: var(--mh-canvas);
		min-height: calc(100vh - var(--bar-h));
	}

	.rail-sec + .rail-sec {
		margin-top: 22px;
	}

	.rail-h,
	.rail-sec :global(#notes-h) {
		margin: 0 0 8px;
		font-size: 13px;
		font-weight: 600;
		line-height: 1.3;
		letter-spacing: 0;
		color: var(--mh-muted);
	}

	.small-text {
		font-size: 13px;
	}

	ul {
		list-style: none;
		margin: 0;
		padding: 0;
	}

	.link {
		display: flex;
		justify-content: space-between;
		align-items: baseline;
		gap: 8px;
		width: 100%;
		min-height: 32px;
		padding: 6px 10px;
		border: 0;
		border-radius: var(--mh-radius-sm);
		background: none;
		color: var(--mh-text);
		font: inherit;
		font-size: 14px;
		text-align: left;
		cursor: pointer;
	}

	.link:hover {
		background: var(--mh-line-2);
	}

	.link[aria-current='page'] {
		background: var(--mh-honey-soft);
		font-weight: 600;
	}

	.pg {
		flex: none;
		font-size: 12.5px;
		color: var(--mh-faint);
		font-variant-numeric: tabular-nums;
	}

	.link[aria-current='page'] .pg {
		color: var(--mh-honey-deep);
		font-weight: 700;
	}

	.plain {
		display: block;
		padding: 6px 10px;
		font-size: 14px;
		color: var(--mh-muted);
	}

	.goto {
		display: flex;
		align-items: center;
		gap: 6px;
		margin-bottom: 10px;
		font-size: 13px;
	}

	.goto label {
		color: var(--mh-muted);
	}

	.goto input {
		width: 4.2rem;
		min-height: 32px;
		padding: 4px 6px;
	}

	.goto .btn.small {
		min-height: 32px;
	}

	.thumbs {
		display: grid;
		grid-template-columns: repeat(3, minmax(0, 1fr));
		gap: 10px 8px;
	}

	.thumb {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 4px;
		width: 100%;
		padding: 0;
		border: 0;
		background: none;
		color: var(--mh-muted);
		font: inherit;
		font-size: 12px;
		cursor: pointer;
	}

	.thumb img {
		width: 100%;
		aspect-ratio: 1 / 1.35;
		object-fit: contain;
		background: var(--mh-paper);
		border: 1px solid var(--mh-line);
		border-radius: 3px;
	}

	.thumb:hover img {
		border-color: var(--mh-field-line);
	}

	/* A page in another language, listed on request. */
	.thumb.other img {
		opacity: 0.45;
	}

	.lang-map {
		margin: 0 0 6px;
		color: var(--mh-muted);
		font-family: var(--mh-mono);
	}

	.lang-hidden {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 4px 8px;
		margin: 0 0 8px;
		color: var(--mh-muted);
	}

	.thumb[aria-current='page'] img {
		outline: 2px solid var(--mh-honey-deep);
		outline-offset: 2px;
	}

	.thumb[aria-current='page'] {
		color: var(--mh-honey-deep);
		font-weight: 700;
	}

	/* Page numbers only: the word "Page" stays for screen readers. */
	.thumb span {
		font-variant-numeric: tabular-nums;
	}

	.hits,
	.others {
		display: flex;
		flex-direction: column;
		gap: 2px;
	}

	.hit,
	.other {
		display: block;
		width: 100%;
		padding: 8px 10px;
		border: 0;
		border-radius: var(--mh-radius-sm);
		background: none;
		color: var(--mh-text-2);
		font: inherit;
		font-size: 13.5px;
		line-height: 1.45;
		text-align: left;
		text-decoration: none;
		cursor: pointer;
	}

	.hit:hover,
	.other:hover {
		background: var(--mh-line-2);
	}

	.hit[aria-current='page'] {
		background: var(--mh-honey-soft);
		box-shadow: inset 3px 0 0 var(--mh-honey-deep);
	}

	.hit .pageref {
		margin-right: 6px;
	}

	.other-top {
		display: flex;
		justify-content: space-between;
		gap: 8px;
	}

	.other-name {
		font-weight: 600;
		color: var(--mh-text);
	}

	.pinned {
		display: flex;
		align-items: center;
		gap: 8px;
		width: 100%;
		min-height: 44px;
		margin: 0 0 6px;
		padding: 8px 12px;
		border: 1px solid var(--mh-honey-line);
		border-radius: var(--mh-radius-sm);
		background: var(--mh-honey-soft);
		color: var(--mh-text);
		font: inherit;
		font-size: 14px;
		font-weight: 600;
		text-align: left;
	}

	button.pinned {
		cursor: pointer;
	}

	.pinned :global(svg) {
		color: var(--mh-honey-deep);
	}

	.pinned-text {
		flex: 1;
		min-width: 0;
	}

	.unpin .dot {
		margin-right: 6px;
	}

	.unpin {
		flex: none;
		color: var(--mh-honey-deep);
		font-weight: 600;
	}

	button.pinned:hover .unpin {
		text-decoration: underline;
	}

	.pinned.off {
		background: var(--mh-surface);
		border-color: var(--mh-field-line);
	}

	.pinned.off:hover {
		background: var(--mh-honey-soft);
	}

	.help {
		margin: 0;
		color: var(--mh-muted);
	}

	.ok {
		color: var(--mh-ok);
		font-weight: 600;
	}

	.pinform .actions {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
	}

	.rail-sec :global(.notes .note) {
		border-left-width: 1px;
	}

	.notice {
		padding: 10px 14px;
		border-radius: var(--mh-radius-sm);
		background: var(--mh-honey-soft);
		color: var(--mh-text);
		font-weight: 600;
	}

	.info,
	.searchinfo {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 6px 12px;
		max-width: 900px;
		margin: 0 auto 12px;
		font-size: 14px;
	}

	.scroller {
		overflow: auto;
		touch-action: pan-x pan-y;
		padding: 8px;
	}

	.pinch {
		display: flex;
		justify-content: center;
		width: max-content;
		min-width: 100%;
		transform-origin: center top;
	}

	.pdferror {
		max-width: 900px;
		margin: 0 auto 16px;
	}

	.below {
		max-width: 900px;
		margin: 16px auto 0;
	}

	.pagetext summary {
		cursor: pointer;
		font-weight: 600;
		min-height: var(--mh-tap);
		display: flex;
		align-items: center;
	}

	.text {
		white-space: pre-wrap;
	}

	.open {
		margin: 8px 0 0;
		font-size: 14px;
	}

	/* ------------------------------------------------------------ phones */
	/* The viewer takes the whole screen (the app hides its bars here) and the
	   page scrolls in its own box under one compact bar. */
	.viewer.phone {
		display: flex;
		flex-direction: column;
		height: 100vh;
		height: 100dvh;
	}

	.viewer.phone .vbar {
		position: static;
		flex: none;
		flex-wrap: wrap;
		gap: 4px;
		padding: 4px 6px;
	}

	.viewer.phone .back {
		padding: 0;
		border: 0;
		width: 44px;
		justify-content: center;
	}

	.viewer.phone .back-name {
		display: none;
	}

	.vtitles {
		flex: 1;
		min-width: 0;
		display: flex;
		flex-direction: column;
	}

	.vtitles .vtitle {
		flex: none;
		min-width: 0;
		font-size: 14.5px;
	}

	.vtitles .pageinfo {
		min-width: 0;
		text-align: left;
		font-size: 12.5px;
		color: var(--mh-muted);
	}

	.viewer.phone .phone-tools {
		gap: 0;
	}

	.viewer.phone .phone-tools .btn {
		border-color: transparent;
		background: none;
	}

	.viewer.phone .phone-tools .btn.marked {
		color: var(--mh-honey-deep);
		background: var(--mh-honey-soft);
	}

	.center {
		position: relative;
	}

	/* Page and zoom buttons float over the bottom of the page. */
	.float {
		position: absolute;
		left: 50%;
		bottom: calc(12px + env(safe-area-inset-bottom));
		transform: translateX(-50%);
		z-index: 2;
		display: flex;
		align-items: center;
		gap: 2px;
		padding: 4px;
		border: 1px solid var(--mh-line);
		border-radius: 999px;
		background: var(--mh-surface);
		box-shadow: 0 4px 16px rgb(0 0 0 / 0.16);
	}

	.float .btn {
		border-color: transparent;
		background: none;
		border-radius: 999px;
	}

	.float .zoomlevel {
		min-width: 3.4rem;
		min-height: 44px;
	}

	.sheet-fav {
		margin-bottom: 14px;
	}

	.sheet-fav .star {
		width: auto;
		padding: 0 14px;
		gap: 8px;
		margin: 0;
	}

	.viewer.phone .find {
		flex: 1 1 100%;
		min-width: 0;
		margin: 0;
	}

	.viewer.phone .matchbtn {
		width: 44px;
		height: 44px;
	}

	.phone-hits {
		max-height: 40vh;
		overflow-y: auto;
		margin-top: 6px;
	}

	.viewer.phone .body {
		display: flex;
		align-items: stretch;
		flex: 1;
		min-height: 0;
	}

	.viewer.phone .center {
		flex: 1;
		display: flex;
		flex-direction: column;
		min-height: 0;
		padding: 0;
	}

	.viewer.phone .info,
	.viewer.phone .pdferror {
		flex: none;
		margin: 8px 0;
	}

	.viewer.phone .scroller {
		flex: 1;
		min-height: 0;
		padding: 0 0 72px;
	}

	.viewer.phone .info,
	.viewer.phone .pdferror {
		padding: 0 12px;
	}

	.clearbtn {
		background: none;
	}

	.sheet .below {
		margin-top: 22px;
	}

	.sheet {
		position: fixed;
		inset: auto 0 0 0;
		width: 100%;
		max-width: none;
		max-height: 85vh;
		margin: 0;
		padding: 8px 16px 24px;
		overflow-y: auto;
		border: 0;
		border-radius: 16px 16px 0 0;
		background: var(--mh-surface);
		color: var(--mh-text);
		box-shadow: 0 -8px 30px rgb(0 0 0 / 0.18);
	}

	.sheet::backdrop {
		background: rgb(0 0 0 / 0.35);
	}

	.sheet-head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 8px;
		margin-bottom: 8px;
	}

	.sheet-head h2 {
		margin: 0;
		font: var(--mh-h2);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.sheet .link,
	.sheet .hit,
	.sheet .other,
	.sheet .goto input,
	.sheet .goto .btn.small {
		min-height: 44px;
	}

	.sheet .thumbs {
		grid-template-columns: repeat(4, minmax(0, 1fr));
	}

	@media (pointer: coarse) {
		.matchbtn {
			width: 44px;
			height: 44px;
		}

		.link,
		.hit,
		.other,
		.goto input,
		.goto .btn.small {
			min-height: 44px;
		}
	}
</style>
