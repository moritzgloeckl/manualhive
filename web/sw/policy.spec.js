import { describe, expect, it } from 'vitest';
import { route } from './policy.js';

const precached = new Set(['_app/immutable/entry/start.js', 'favicon.svg', 'manifest.webmanifest']);

describe('service worker routing', () => {
	for (const scope of ['https://h.example/', 'https://ha.local/api/hassio_ingress/tok/']) {
		/** @param {string} path @param {string} [method] @param {string} [mode] */
		const r = (path, method = 'GET', mode = 'cors') =>
			route(scope, scope + path, method, mode, precached);

		it(`serves only precached build files from the cache (${scope})`, () => {
			expect(r('_app/immutable/entry/start.js')).toBe('cache');
			expect(r('favicon.svg', 'GET', 'no-cors')).toBe('cache');
			expect(r('_app/immutable/entry/start.js?x=1')).toBe('network');
			expect(r('_app/immutable/other.js')).toBe('network');
			expect(r('pdfjs/cmaps/Adobe-Japan1-UCS2.bcmap')).toBe('network');
		});

		it(`never handles other API calls, stickers or unsafe methods (${scope})`, () => {
			for (const p of [
				'api/backup/abc',
				'api/handover/jobs/abc/file',
				'api/outbound',
				'api/users',
				'api/search?q=x',
				'api',
				'go/ABCD',
				'favicon.svg'
			]) {
				const m = p === 'favicon.svg' ? 'POST' : 'GET';
				expect(r(p, m), p).toBe('network');
				expect(r(p, m, 'navigate'), p).toBe('network');
			}
			for (const p of ['api/me', 'api/favorites', 'api/devices/1']) {
				expect(r(p, 'POST'), p).toBe('network');
				expect(r(p, 'DELETE'), p).toBe('network');
			}
			expect(r('_app/immutable/entry/start.js', 'POST')).toBe('network');
		});

		it(`answers offline favorites' reads from the offline copy (${scope})`, () => {
			for (const p of [
				'api/me',
				'api/setup',
				'api/favorites',
				'api/locations',
				'api/devices',
				'api/devices/1',
				'api/devices/1/notes',
				'api/labels?device=1',
				'api/documents/7',
				'api/documents/7/pdf',
				'api/documents/7/pages/3',
				'api/documents/7/pages/3/thumb'
			]) {
				expect(r(p), p).toBe('offline');
			}
			expect(r('api/documents', 'GET')).toBe('network');
			expect(r('api/mean')).toBe('network');
		});

		it(`falls back to the shell for the app root, offline copies for devices and the viewer (${scope})`, () => {
			expect(r('', 'GET', 'navigate')).toBe('shell');
			expect(r('?q=e24', 'GET', 'navigate')).toBe('shell');
			expect(r('index.html', 'GET', 'navigate')).toBe('shell');
			expect(r('view/1', 'GET', 'navigate')).toBe('page');
			expect(r('view/1?page=2', 'GET', 'navigate')).toBe('page');
			expect(r('device/12', 'GET', 'navigate')).toBe('page');
			expect(r('device/12/sticker', 'GET', 'navigate')).toBe('network');
			expect(r('login', 'GET', 'navigate')).toBe('network');
			// Share links are never the app's shell or a cached copy.
			expect(r('s/AAAA', 'GET', 'navigate')).toBe('network');
			expect(r('s/AAAA/manual/3?from=21', 'GET', 'navigate')).toBe('network');
			expect(r('s/AAAA/manual/3/page/1')).toBe('network');
		});
	}

	it('ignores everything outside the scope', () => {
		const scope = 'https://ha.local/api/hassio_ingress/tok/';
		for (const url of [
			'https://ha.local/',
			'https://ha.local/api/hassio_ingress/other/favicon.svg',
			'https://evil.example/api/hassio_ingress/tok/favicon.svg'
		]) {
			expect(route(scope, url, 'GET', 'navigate', precached), url).toBe('network');
		}
	});
});
