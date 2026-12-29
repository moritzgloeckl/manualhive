/** A box on a page: normalized 0..1, origin top-left. */
export interface Box {
	x: number;
	y: number;
	w: number;
	h: number;
}

const round4 = (v: number) => String(Math.round(v * 10_000) / 10_000);

/**
 * Fragment of a viewer link: `page=N&search=Q`, plus `fig=x,y,w,h` for the
 * figure a search hit was found in.
 */
export function viewerHash(page: number, search?: string, figure?: Box | null): string {
	const p = new URLSearchParams();
	p.set('page', String(page));
	if (search) p.set('search', search);
	const f = figure ? validBox(figure) : null;
	if (f) p.set('fig', [f.x, f.y, f.w, f.h].map(round4).join(','));
	return `#${p.toString()}`;
}

export interface ViewerTarget {
	page: number;
	search: string;
	/** The figure to highlight on the page, if any. */
	figure?: Box | null;
}

/** `b` if it is a box inside the page with some size, else null. */
function validBox(b: Box): Box | null {
	const { x, y, w, h } = b;
	if (![x, y, w, h].every(Number.isFinite)) return null;
	if (x < 0 || y < 0 || w <= 0 || h <= 0 || x + w > 1.0001 || y + h > 1.0001) return null;
	return { x, y, w: Math.min(w, 1 - x), h: Math.min(h, 1 - y) };
}

/** Parses `x,y,w,h` (normalized); anything else is null. */
export function parseFigure(raw: string | null): Box | null {
	if (!raw) return null;
	const parts = raw.split(',');
	if (parts.length !== 4 || parts.some((v) => !/^\d*\.?\d+$/.test(v.trim()))) return null;
	const [x, y, w, h] = parts.map(Number);
	return validBox({ x, y, w, h });
}

/** Parses `#page=N&search=Q&fig=x,y,w,h`; a missing or invalid page is 1. */
export function parseViewerHash(hash: string): ViewerTarget {
	const p = new URLSearchParams(hash.replace(/^#/, ''));
	const raw = p.get('page') ?? '';
	const n = /^\d+$/.test(raw.trim()) ? Number.parseInt(raw, 10) : NaN;
	const figure = parseFigure(p.get('fig'));
	return {
		page: Number.isSafeInteger(n) && n >= 1 ? n : 1,
		search: (p.get('search') ?? '').trim(),
		...(figure ? { figure } : {})
	};
}

/** Whether two targets show the same thing. */
export function sameTarget(a: ViewerTarget, b: ViewerTarget): boolean {
	const fa = a.figure ?? null;
	const fb = b.figure ?? null;
	const sameFig =
		fa === fb ||
		(fa !== null &&
			fb !== null &&
			round4(fa.x) === round4(fb.x) &&
			round4(fa.y) === round4(fb.y) &&
			round4(fa.w) === round4(fb.w) &&
			round4(fa.h) === round4(fb.h));
	return a.page === b.page && a.search === b.search && sameFig;
}

/** `page` limited to `1..count` (no upper limit while the count is unknown). */
export function clampPage(page: number, count: number | null): number {
	const p = Math.max(1, Math.floor(page) || 1);
	return count && count > 0 ? Math.min(p, count) : p;
}

/** Zoom factors relative to "fit width". */
export const ZOOM_STEPS = [0.5, 0.75, 1, 1.25, 1.5, 2, 3, 4] as const;
export const MIN_ZOOM = ZOOM_STEPS[0];
export const MAX_ZOOM = ZOOM_STEPS[ZOOM_STEPS.length - 1];

export function clampZoom(z: number): number {
	if (!Number.isFinite(z)) return 1;
	return Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, z));
}

/** The next larger zoom step. */
export function zoomIn(z: number): number {
	return ZOOM_STEPS.find((s) => s > z + 1e-6) ?? MAX_ZOOM;
}

/** The next smaller zoom step. */
export function zoomOut(z: number): number {
	return [...ZOOM_STEPS].reverse().find((s) => s < z - 1e-6) ?? MIN_ZOOM;
}

export interface RenderSize {
	/** Size of the page on screen in CSS pixels. */
	cssWidth: number;
	cssHeight: number;
	/** Canvas backing-store size in device pixels. */
	pixelWidth: number;
	pixelHeight: number;
}

/**
 * How large to draw a page of `pageWidth × pageHeight` (any unit): `zoom`
 * times the available width, with a canvas of at most `maxPixels` device
 * pixels (phones limit canvas memory).
 */
export function renderSize(
	available: number,
	zoom: number,
	pageWidth: number,
	pageHeight: number,
	dpr = 1,
	maxPixels = 16_000_000
): RenderSize {
	const ratio = pageWidth > 0 && pageHeight > 0 ? pageHeight / pageWidth : Math.SQRT2;
	const cssWidth = Math.max(100, Math.round(Math.max(available, 100) * clampZoom(zoom)));
	const cssHeight = Math.round(cssWidth * ratio);
	let scale = Math.max(1, dpr);
	if (cssWidth * cssHeight * scale * scale > maxPixels) {
		scale = Math.sqrt(maxPixels / (cssWidth * cssHeight));
	}
	return {
		cssWidth,
		cssHeight,
		pixelWidth: Math.max(1, Math.floor(cssWidth * scale)),
		pixelHeight: Math.max(1, Math.floor(cssHeight * scale))
	};
}

const pct = (v: number) => `${(Math.round(v * 100_000) / 1000).toString()}%`;

/**
 * Inline style placing a highlight over a word box (normalized 0..1, origin
 * top-left) on a page element of any size, slightly padded and clamped to
 * the page.
 */
export function boxStyle(b: Box, pad = 0.003): string {
	const x = Math.max(0, b.x - pad);
	const y = Math.max(0, b.y - pad);
	const w = Math.min(1 - x, b.w + 2 * pad);
	const h = Math.min(1 - y, b.h + 2 * pad);
	return `left:${pct(x)};top:${pct(y)};width:${pct(Math.max(0, w))};height:${pct(Math.max(0, h))}`;
}

export type KeyAction = 'next' | 'prev' | 'first' | 'last' | 'zoomIn' | 'zoomOut' | 'zoomReset';

/** Viewer keyboard shortcuts (ignored while typing in a field). */
export function keyAction(key: string): KeyAction | null {
	switch (key) {
		case 'ArrowRight':
		case 'PageDown':
		case 'n':
		case 'j':
			return 'next';
		case 'ArrowLeft':
		case 'PageUp':
		case 'p':
		case 'k':
			return 'prev';
		case 'Home':
			return 'first';
		case 'End':
			return 'last';
		case '+':
		case '=':
			return 'zoomIn';
		case '-':
			return 'zoomOut';
		case '0':
			return 'zoomReset';
		default:
			return null;
	}
}

export interface MatchNav {
	/** 1-based position of `current` among the match pages, or 0 when it has none. */
	index: number;
	count: number;
	prev: number | null;
	next: number | null;
}

/** Where page `current` stands among the (sorted, distinct) pages with a match. */
export function matchNav(pages: readonly number[], current: number): MatchNav {
	const i = pages.indexOf(current);
	return {
		index: i + 1,
		count: pages.length,
		prev: [...pages].reverse().find((p) => p < current) ?? null,
		next: pages.find((p) => p > current) ?? null
	};
}
