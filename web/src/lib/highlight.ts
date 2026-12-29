export interface Segment {
	text: string;
	mark: boolean;
}

/**
 * Splits `text` into plain and highlighted segments. `ranges` are half-open
 * `[start, end)` offsets in Unicode code points (as the search API returns
 * them), not UTF-16 units; overlapping or unsorted ranges are merged and
 * out-of-range ones clamped.
 */
export function segments(text: string, ranges: readonly (readonly [number, number])[]): Segment[] {
	const chars = Array.from(text);
	const n = chars.length;
	const sorted = ranges
		.map(([a, b]) => [Math.max(0, Math.min(a, n)), Math.max(0, Math.min(b, n))] as const)
		.filter(([a, b]) => b > a)
		.sort((x, y) => x[0] - y[0]);
	const merged: [number, number][] = [];
	for (const [a, b] of sorted) {
		const last = merged[merged.length - 1];
		if (last && a <= last[1]) last[1] = Math.max(last[1], b);
		else merged.push([a, b]);
	}
	const out: Segment[] = [];
	let pos = 0;
	for (const [a, b] of merged) {
		if (a > pos) out.push({ text: chars.slice(pos, a).join(''), mark: false });
		out.push({ text: chars.slice(a, b).join(''), mark: true });
		pos = b;
	}
	if (pos < n || out.length === 0) out.push({ text: chars.slice(pos).join(''), mark: false });
	return out;
}
