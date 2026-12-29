import type { DocumentStatus, Progress } from './api/types';

/** What the import screen shows for a document's processing state. */
export interface StatusView {
	phase: 'waiting' | 'reading' | 'ocr' | 'analyzing' | 'ready' | 'failed' | 'no_engine';
	/** Overall progress 0..1, or null when unknown. */
	fraction: number | null;
	/** Pages done in the current phase, and of how many. */
	done: number;
	total: number;
}

const ZERO: Progress = { queued: 0, running: 0, done: 0, failed: 0 };

function finished(p: Progress): number {
	return p.done + p.failed;
}

/** True once nothing will change any more. */
export function isSettled(st: DocumentStatus): boolean {
	return st.status === 'ready' || st.status === 'failed';
}

/** Whether `next` shows any progress over `prev` (for poll backoff). */
export function statusChanged(prev: DocumentStatus, next: DocumentStatus): boolean {
	return (
		prev.status !== next.status ||
		prev.pages !== next.pages ||
		prev.jobs.done !== next.jobs.done ||
		prev.jobs.failed !== next.jobs.failed ||
		prev.jobs.running !== next.jobs.running
	);
}

/**
 * Summarises a status: the phase that is under way (page text, then OCR,
 * then analysis), its page counts, and an overall fraction. Every page runs
 * all three stages, so the overall total is known once the page count is.
 */
export function viewStatus(st: DocumentStatus): StatusView {
	if (st.status === 'ready') return { phase: 'ready', fraction: 1, done: 0, total: 0 };
	if (st.status === 'failed') return { phase: 'failed', fraction: null, done: 0, total: 0 };
	if (!st.pdfium_available) return { phase: 'no_engine', fraction: null, done: 0, total: 0 };
	const pages = st.page_count ?? 0;
	if (!pages) return { phase: 'waiting', fraction: null, done: 0, total: 0 };
	const text = st.stages.page_text ?? ZERO;
	const ocr = st.stages.ocr ?? ZERO;
	const analyze = st.stages.analyze ?? ZERO;
	// Prepare + three stages per page.
	const all = 1 + 3 * pages;
	const fraction = Math.min(
		1,
		(finished(st.stages.prepare ?? ZERO) + finished(text) + finished(ocr) + finished(analyze)) / all
	);
	// The phase still in progress that is furthest behind decides the label;
	// OCR is the slow one, so it is named whenever it is busy.
	if (ocr.running > 0) return { phase: 'ocr', fraction, done: finished(ocr), total: pages };
	if (finished(text) < pages)
		return { phase: 'reading', fraction, done: finished(text), total: pages };
	if (finished(ocr) < pages) return { phase: 'ocr', fraction, done: finished(ocr), total: pages };
	return { phase: 'analyzing', fraction, done: finished(analyze), total: pages };
}
