/**
 * Link documents: web manuals and videos saved as a link, with
 * timestamps ("Descaling — 03:12") and an optional saved copy. The parsing
 * mirrors `manualhive_core::links`; the server checks everything again.
 */
import type { LinkTimestamp, TimestampInput } from './api/types';

/** Longest timestamp the server accepts: 99:59:59. */
const MAX_SECONDS = 99 * 3600 + 59 * 60 + 59;

/** `"3:12"`, `"03:12"`, `"1:02:03"` or `"75"` → seconds; null when not a time. */
export function parseTimestamp(value: string): number | null {
	const s = value.trim();
	if (!s || s.length > 12) return null;
	const parts = s.split(':');
	if (parts.length > 3 || parts.some((p) => !/^\d{1,6}$/.test(p))) return null;
	const n = parts.map(Number);
	let total: number;
	if (n.length === 1) total = n[0];
	else if (n.length === 2 && n[1] < 60) total = n[0] * 60 + n[1];
	else if (n.length === 3 && n[1] < 60 && n[2] < 60) total = n[0] * 3600 + n[1] * 60 + n[2];
	else return null;
	return total <= MAX_SECONDS ? total : null;
}

/** `192` → `"3:12"`, `3723` → `"1:02:03"`. */
export function formatTimestamp(seconds: number): string {
	const h = Math.floor(seconds / 3600);
	const m = Math.floor(seconds / 60) % 60;
	const s = seconds % 60;
	const ss = String(s).padStart(2, '0');
	return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
}

const stripWord = (w: string) => w.replace(/^[()[\],]+|[()[\],]+$/g, '');
const trimLabel = (s: string) => s.replace(/^[\s\-–—:•·|*]+|[\s\-–—:•·|*]+$/g, '');

/**
 * `"Descaling — 03:12"`, `"03:12 Descaling"` or `"Descaling 3:12"` → label
 * and seconds; the time is the first or the last word. Null otherwise.
 */
export function parseTimestampLine(line: string): { label: string; seconds: number } | null {
	const l = line.trim();
	const words = l.split(/\s+/).filter(Boolean);
	if (!words.length) return null;
	const first = words[0];
	const last = words[words.length - 1];
	const fromLast = parseTimestamp(stripWord(last));
	if (fromLast !== null)
		return { label: trimLabel(l.slice(0, l.length - last.length)), seconds: fromLast };
	const fromFirst = parseTimestamp(stripWord(first));
	if (fromFirst !== null) return { label: trimLabel(l.slice(first.length)), seconds: fromFirst };
	return null;
}

/**
 * The timestamps textarea: one per line, blank lines ignored. `bad` holds
 * the 1-based numbers of lines without a time.
 */
export function parseTimestampLines(text: string): { timestamps: TimestampInput[]; bad: number[] } {
	const timestamps: TimestampInput[] = [];
	const bad: number[] = [];
	text.split(/\r?\n/).forEach((line, i) => {
		if (!line.trim()) return;
		const ts = parseTimestampLine(line);
		if (ts) timestamps.push({ label: ts.label, seconds: ts.seconds });
		else bad.push(i + 1);
	});
	return { timestamps, bad };
}

/** Timestamps back into textarea lines ("Descaling — 3:12"). */
export function timestampLines(list: LinkTimestamp[]): string {
	return list.map((t) => (t.label ? `${t.label} — ${t.time}` : t.time)).join('\n');
}

/** True for YouTube, Vimeo and direct video files (as the server decides). */
export function looksLikeVideo(url: string): boolean {
	let u: URL;
	try {
		u = new URL(url.trim());
	} catch {
		return false;
	}
	const host = u.hostname.toLowerCase();
	const is = (d: string) => host === d || host.endsWith('.' + d);
	if (is('youtube.com') || is('youtu.be') || is('youtube-nocookie.com') || is('vimeo.com'))
		return true;
	return /\.(mp4|webm|m4v|mov|ogv)$/i.test(u.pathname);
}

/**
 * A bookmarklet that opens this Manual Hive's import screen with the current
 * page's address and title filled in. `importUrl` is the absolute URL of the
 * import screen (works under a Home Assistant ingress prefix too). Nothing
 * is saved until the user confirms there, so the bookmarklet cannot be used
 * for cross-site requests.
 */
export function bookmarklet(importUrl: string): string {
	const target = JSON.stringify(importUrl);
	const code =
		`(function(){var u=${target};` +
		`window.open(u+'?url='+encodeURIComponent(location.href)+'&title='+encodeURIComponent(document.title),'_blank','noopener');})();`;
	return 'javascript:' + encodeURI(code);
}
