import { describe, it, expect } from 'vitest';
import { apiUrl, fetchHealth, isHealth } from './health';

describe('apiUrl', () => {
	it('joins relative and absolute bases', () => {
		expect(apiUrl('', '/health')).toBe('/api/health');
		expect(apiUrl('.', 'health')).toBe('./api/health');
		expect(apiUrl('../..', '/health')).toBe('../../api/health');
		expect(apiUrl('/api/hassio_ingress/abc/', '/health')).toBe(
			'/api/hassio_ingress/abc/api/health'
		);
	});
});

describe('isHealth', () => {
	it('validates the shape', () => {
		expect(isHealth({ status: 'ok', version: '0.1.0' })).toBe(true);
		expect(isHealth({ status: 'ok' })).toBe(false);
		expect(isHealth(null)).toBe(false);
	});
});

describe('fetchHealth', () => {
	it('returns parsed health', async () => {
		const fake = ((url: string) => {
			expect(url).toBe('./api/health');
			return Promise.resolve(
				new Response(JSON.stringify({ status: 'ok', version: '1.2.3' }), { status: 200 })
			);
		}) as unknown as typeof fetch;
		await expect(fetchHealth('.', fake)).resolves.toEqual({ status: 'ok', version: '1.2.3' });
	});

	it('throws on HTTP errors', async () => {
		const fake = (() =>
			Promise.resolve(new Response('nope', { status: 500 }))) as unknown as typeof fetch;
		await expect(fetchHealth('.', fake)).rejects.toThrow('HTTP 500');
	});
});
