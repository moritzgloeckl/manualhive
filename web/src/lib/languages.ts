// Page languages: names, the per-document language map and the
// "My language only" preference.

import type { LangRun } from './api/types';
import { t } from './i18n';

/** `nb`/`nn`/`no` are one language for filtering (as the server treats them). */
function base(code: string): string {
	const c = code.trim().toLowerCase();
	return c === 'nb' || c === 'nn' ? 'no' : c;
}

/** The English name of a language code ("de" → "German"), or the code. */
export function languageName(code: string): string {
	return (t.languages as Record<string, string>)[base(code)] ?? code.toUpperCase();
}

/** Whether a page in `lang` is hidden by the preference `only`. Pages of
 * unknown language are never hidden. */
export function isOtherLanguage(lang: string | null | undefined, only: string | null): boolean {
	return !!only && !!lang && base(lang) !== base(only);
}

/** "DE p. 1–42 · EN p. 43–84" (runs of unknown language left out), or ''
 * when no page language is known. */
export function formatLanguageMap(runs: LangRun[]): string {
	return runs
		.filter((r) => r.lang)
		.map((r) => {
			const pages = r.from === r.to ? `p. ${r.from}` : `p. ${r.from}–${r.to}`;
			return `${r.lang!.toUpperCase()} ${pages}`;
		})
		.join(' · ');
}

/** Page numbers in another language than `only`. */
export function otherLanguagePages(runs: LangRun[], only: string | null): Set<number> {
	const out = new Set<number>();
	for (const r of runs) {
		if (!isOtherLanguage(r.lang, only)) continue;
		for (let p = r.from; p <= r.to; p++) out.add(p);
	}
	return out;
}
