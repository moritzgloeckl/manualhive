/** Small form checks shared by the management screens (messages come from the caller). */

/** True for an absolute http(s) URL with a host. */
export function isWebUrl(value: string): boolean {
	const v = value.trim();
	if (!/^https?:\/\//i.test(v)) return false;
	try {
		const u = new URL(v);
		return (u.protocol === 'http:' || u.protocol === 'https:') && u.hostname.length > 0;
	} catch {
		return false;
	}
}

/** True for an empty value or a real calendar date `YYYY-MM-DD`. */
export function isDateOrEmpty(value: string): boolean {
	const v = value.trim();
	if (!v) return true;
	const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(v);
	if (!m) return false;
	const [y, mo, d] = [Number(m[1]), Number(m[2]), Number(m[3])];
	const date = new Date(Date.UTC(y, mo - 1, d));
	return date.getUTCFullYear() === y && date.getUTCMonth() === mo - 1 && date.getUTCDate() === d;
}

/** Trimmed text, or null when empty (for optional API fields). */
export function orNull(value: string | null | undefined): string | null {
	const v = (value ?? '').trim();
	return v ? v : null;
}

/** Password length in characters (not UTF-16 units), as the server counts. */
export function passwordLength(value: string): number {
	return [...value].length;
}

export const MIN_PASSWORD = 8;
