// Slim edition: the request from the options form and the summary
// of a finished one.

import type { SlimJob, SlimRequest, SlimResult } from './api/types';
import { fmt, plural, t } from './i18n';
import { formatSize } from './upload';

/** The languages the form offers: the household's ("en" when none). */
export function languageChoices(household: string[]): string[] {
	const out: string[] = [];
	for (const l of household) {
		const c = l.trim().toLowerCase();
		if (c && !out.includes(c)) out.push(c);
	}
	return out.length ? out : ['en'];
}

/**
 * The request for the chosen languages (left out when they are exactly the
 * household's, so the server uses its own list); null when none is chosen.
 */
export function slimRequest(
	chosen: string[],
	household: string[],
	leaveOutSafety: boolean
): SlimRequest | null {
	if (!chosen.length) return null;
	const all = languageChoices(household);
	const same = chosen.length === all.length && all.every((l) => chosen.includes(l));
	return {
		...(same ? {} : { languages: [...chosen] }),
		leave_out_safety: leaveOutSafety
	};
}

/** Whether polling can stop. */
export const slimSettled = (job: SlimJob): boolean => job.state !== 'running';

/** Progress resets the polling backoff. */
export const slimChanged = (a: SlimJob, b: SlimJob): boolean =>
	a.done !== b.done || a.total !== b.total || a.state !== b.state;

/** Lines describing what a finished slim edition holds and left out. */
export function slimSummary(r: SlimResult): string[] {
	const lines: string[] = [];
	const pinned = r.pages.filter((p) => p.pinned).length;
	if (pinned) lines.push(plural(pinned, t.slim.pinnedOne, t.slim.pinnedMany));
	for (const d of r.documents) {
		lines.push(fmt(t.slim.keptOf, { title: d.title, kept: d.kept, pages: d.pages }));
		if (d.left_out_language)
			lines.push(plural(d.left_out_language, t.slim.otherLanguagesOne, t.slim.otherLanguagesMany));
		if (d.left_out_safety)
			lines.push(plural(d.left_out_safety, t.slim.safetyOne, t.slim.safetyMany));
	}
	for (const d of r.left_out) {
		if (d.reason === 'too_large' && d.bytes !== undefined)
			lines.push(fmt(t.slim.tooLargeSized, { title: d.title, size: formatSize(d.bytes) }));
		else lines.push(fmt(t.slim.leftOut, { title: d.title, reason: t.slim.reasons[d.reason] }));
		if (d.reason === 'too_large' && d.pinned_pages)
			lines.push(plural(d.pinned_pages, t.slim.tooLargePinnedOne, t.slim.tooLargePinnedMany));
	}
	if (r.receipts_left_out)
		lines.push(plural(r.receipts_left_out, t.slim.receiptsOne, t.slim.receiptsMany));
	return lines;
}
