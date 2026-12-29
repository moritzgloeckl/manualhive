import { describe, expect, it } from 'vitest';
import { appPath, guard, roleAllows, safeNext } from './session.svelte';

describe('guard', () => {
	it('lets the home-network reader reach the sign-in page', () => {
		const lan = { needsSetup: false, signedIn: true, lan: true };
		expect(guard('/login', lan, '/login')).toBeNull();
		expect(guard('/', lan, '/')).toBeNull();
		expect(guard('/login', { needsSetup: false, signedIn: true }, '/login')).toBe('/');
	});

	const fresh = { needsSetup: true, signedIn: false };
	const out = { needsSetup: false, signedIn: false };
	const inn = { needsSetup: false, signedIn: true };

	it('sends everything to setup on a fresh install', () => {
		expect(guard('/', fresh, '/')).toBe('/setup');
		expect(guard('/login', fresh, '/login')).toBe('/setup');
		expect(guard('/setup', fresh, '/setup')).toBeNull();
	});

	it('sends signed-out users to login, keeping where they were', () => {
		expect(guard('/', out, '/')).toBe('/login');
		expect(guard('/view/[doc]', out, '/view/4#page=2&search=E24')).toBe(
			'/login?next=%2Fview%2F4%23page%3D2%26search%3DE24'
		);
		expect(guard('/login', out, '/login')).toBeNull();
		expect(guard('/setup', out, '/setup')).toBe('/login');
		expect(guard(null, out, '/nope')).toBe('/login?next=%2Fnope');
	});

	it('keeps signed-in users away from login and setup', () => {
		expect(guard('/login', inn, '/login')).toBe('/');
		expect(guard('/setup', inn, '/setup')).toBe('/');
		expect(guard('/', inn, '/')).toBeNull();
		expect(guard('/device/[id]', inn, '/device/3')).toBeNull();
	});
});

describe('safeNext', () => {
	it('only allows app-relative paths', () => {
		expect(safeNext('/view/4#page=2')).toBe('/view/4#page=2');
		expect(safeNext(null)).toBe('/');
		expect(safeNext('https://evil.example/')).toBe('/');
		expect(safeNext('//evil.example/')).toBe('/');
		expect(safeNext('/\\evil.example')).toBe('/');
		expect(safeNext('view')).toBe('/');
	});

	it('refuses control characters and anything that leaves the origin', () => {
		expect(safeNext('/\t/evil.example')).toBe('/');
		expect(safeNext('/\n/evil.example')).toBe('/');
		expect(safeNext('/view/1\u0000')).toBe('/');
		expect(safeNext('/\u0085x')).toBe('/');
		expect(safeNext('/ /evil.example')).toBe('/ /evil.example');
		expect(safeNext('/\\/evil.example')).toBe('/');
		expect(safeNext('/view/4#page=2&search=drain%20pump')).toBe(
			'/view/4#page=2&search=drain%20pump'
		);
	});
});

describe('appPath', () => {
	it('strips the base prefix', () => {
		expect(appPath('/api/hassio_ingress/abc/view/4', '/api/hassio_ingress/abc/')).toBe('/view/4');
		expect(appPath('/api/hassio_ingress/abc/', '/api/hassio_ingress/abc/')).toBe('/');
		expect(appPath('/browse', '/')).toBe('/browse');
	});
});

describe('roleAllows', () => {
	it('ranks roles', () => {
		expect(roleAllows('admin', 'editor')).toBe(true);
		expect(roleAllows('editor', 'editor')).toBe(true);
		expect(roleAllows('reader', 'editor')).toBe(false);
	});
});
