// Read-aloud: the browser's speech synthesis reads the highlighted
// passage or the current page's text, in the page's language.

import type { LangRun } from './api/types';

/** The language of page `page` from a document's language map, else `fallback`. */
export function pageLanguage(map: LangRun[], page: number, fallback: string | null): string | null {
	const run = map.find((r) => r.lang && page >= r.from && page <= r.to);
	return run?.lang ?? fallback;
}

/**
 * `text` as pieces of at most `max` characters, cut at sentence ends (else
 * at spaces): browsers stop long utterances after a while, and stopping
 * or pausing reacts sooner between pieces.
 */
export function speechChunks(text: string, max = 220): string[] {
	const clean = text.replace(/\s+/g, ' ').trim();
	if (!clean) return [];
	const sentences = clean.match(/[^.!?。！？]+[.!?。！？]*\s*/g) ?? [clean];
	const out: string[] = [];
	let cur = '';
	const push = (s: string) => {
		const t = s.trim();
		if (t) out.push(t);
	};
	for (const s of sentences) {
		if ((cur + s).length <= max) {
			cur += s;
			continue;
		}
		push(cur);
		if (s.length <= max) {
			cur = s;
			continue;
		}
		// A very long sentence: cut at spaces.
		let rest = s;
		while (rest.length > max) {
			const cut = rest.lastIndexOf(' ', max);
			const at = cut > max / 2 ? cut : max;
			push(rest.slice(0, at));
			rest = rest.slice(at);
		}
		cur = rest;
	}
	push(cur);
	return out;
}

/** A voice for `lang` ("de" matches "de-DE"), preferring the default one. */
export function voiceFor(
	voices: Pick<SpeechSynthesisVoice, 'lang' | 'default'>[],
	lang: string | null
): number {
	if (!lang) return -1;
	const want = lang.toLowerCase();
	const matches = voices
		.map((v, i) => ({ v, i }))
		.filter(({ v }) => {
			const l = v.lang.toLowerCase().replace('_', '-');
			return l === want || l.startsWith(want + '-');
		});
	return (matches.find(({ v }) => v.default) ?? matches[0])?.i ?? -1;
}
