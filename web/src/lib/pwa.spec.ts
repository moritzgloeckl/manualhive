import { describe, expect, it } from 'vitest';
import { serviceWorkerTarget } from './pwa';

describe('serviceWorkerTarget', () => {
	it('keeps the worker and its scope at the app root', () => {
		expect(serviceWorkerTarget('/')).toEqual({ script: '/sw.js', scope: '/' });
		expect(serviceWorkerTarget('/api/hassio_ingress/abc/')).toEqual({
			script: '/api/hassio_ingress/abc/sw.js',
			scope: '/api/hassio_ingress/abc/'
		});
		expect(serviceWorkerTarget('/prefix')).toEqual({
			script: '/prefix/sw.js',
			scope: '/prefix/'
		});
	});
});
