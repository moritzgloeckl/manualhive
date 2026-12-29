import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

// The design tokens in app.css must keep text readable (WCAG AA): faint and
// muted text on every surface they sit on, links on the light surfaces, and
// form-field borders at 3:1. Checked for the light and the dark theme.
const css = readFileSync(new URL('../app.css', import.meta.url), 'utf8');

function tokens(block: string): Map<string, string> {
	const out = new Map<string, string>();
	for (const m of block.matchAll(/(--mh-[a-z0-9-]+):\s*(#[0-9a-f]{6})\s*;/gi)) {
		out.set(m[1], m[2].toLowerCase());
	}
	return out;
}

const light = tokens(css.slice(0, css.indexOf('@media (prefers-color-scheme: dark)')));
const dark = new Map([
	...light,
	...tokens(css.slice(css.indexOf('@media (prefers-color-scheme: dark)')))
]);

function luminance(hex: string): number {
	const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255);
	const f = (c: number) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
	return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
}

function contrast(a: string, b: string): number {
	const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p);
	return (x + 0.05) / (y + 0.05);
}

const SURFACES = ['--mh-bg', '--mh-surface', '--mh-sidebar', '--mh-honey-soft', '--mh-row-active'];

describe.each([
	['light', light],
	['dark', dark]
])('%s theme tokens', (_name, t) => {
	const get = (k: string) => {
		const v = t.get(k);
		if (!v) throw new Error(`token ${k} missing`);
		return v;
	};

	it.each(['--mh-text', '--mh-text-2', '--mh-muted', '--mh-faint', '--mh-honey-deep'])(
		'%s reaches 4.5:1 on every surface',
		(fg) => {
			for (const bg of SURFACES) {
				expect(contrast(get(fg), get(bg)), `${fg} on ${bg}`).toBeGreaterThanOrEqual(4.5);
			}
		}
	);

	it('danger, ok and honey labels are readable', () => {
		expect(contrast(get('--mh-danger'), get('--mh-danger-soft'))).toBeGreaterThanOrEqual(4.5);
		expect(contrast(get('--mh-danger'), get('--mh-surface'))).toBeGreaterThanOrEqual(4.5);
		expect(contrast(get('--mh-ok'), get('--mh-surface'))).toBeGreaterThanOrEqual(4.5);
		expect(contrast(get('--mh-on-honey'), get('--mh-honey'))).toBeGreaterThanOrEqual(4.5);
		expect(contrast(get('--mh-on-honey'), get('--mh-mark'))).toBeGreaterThanOrEqual(4.5);
	});

	it('field borders and the focus ring reach 3:1', () => {
		for (const bg of ['--mh-bg', '--mh-surface']) {
			expect(contrast(get('--mh-field-line'), get(bg))).toBeGreaterThanOrEqual(3);
			expect(contrast(get('--mh-honey-deep'), get(bg))).toBeGreaterThanOrEqual(3);
		}
	});
});

describe('focus styles', () => {
	it('draw a honey-deep outline and never remove it on inputs', () => {
		expect(css).toMatch(
			/:focus-visible\s*\{\s*outline:\s*2px solid var\(--mh-honey-deep\);\s*outline-offset:\s*2px;/
		);
		expect(css).not.toMatch(/outline:\s*(none|0)\b/);
	});

	it('load no web fonts', () => {
		expect(css).not.toMatch(/@import|@font-face|fonts\.googleapis/);
	});
});
