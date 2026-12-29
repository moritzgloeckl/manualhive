import { describe, expect, it } from 'vitest';
import { ApiError, Client, CSRF_HEADER, queryString } from './client';
import { endpoints } from './endpoints';

interface Call {
	url: string;
	init: RequestInit;
}

function fakeFetch(respond: (call: Call) => Response | Promise<Response>) {
	const calls: Call[] = [];
	const fetcher = ((url: string, init: RequestInit) => {
		const call = { url, init };
		calls.push(call);
		return Promise.resolve(respond(call));
	}) as unknown as typeof fetch;
	return { calls, fetcher };
}

const json = (body: unknown, status = 200) =>
	new Response(JSON.stringify(body), {
		status,
		headers: { 'content-type': 'application/json' }
	});

function headers(call: Call): Record<string, string> {
	return call.init.headers as Record<string, string>;
}

describe('queryString', () => {
	it('encodes and skips empty values', () => {
		expect(queryString({ q: 'E24 drain', device: 3, x: undefined, y: null })).toBe(
			'?q=E24+drain&device=3'
		);
		expect(queryString({})).toBe('');
		expect(queryString(undefined)).toBe('');
	});
});

describe('Client', () => {
	it('resolves URLs against a prefixed base', () => {
		const c = new Client('/api/hassio_ingress/abc123/');
		expect(c.url('/search', { q: 'descale' })).toBe(
			'/api/hassio_ingress/abc123/api/search?q=descale'
		);
	});

	it('GETs without the CSRF header and parses JSON', async () => {
		const { calls, fetcher } = fakeFetch(() => json({ needs_setup: true }));
		const api = endpoints(new Client('/', fetcher));
		await expect(api.setupStatus()).resolves.toEqual({ needs_setup: true });
		expect(calls).toHaveLength(1);
		expect(calls[0].url).toBe('/api/setup');
		expect(calls[0].init.method).toBe('GET');
		expect(headers(calls[0])[CSRF_HEADER]).toBeUndefined();
		expect(calls[0].init.credentials).toBe('same-origin');
	});

	it('sends the CSRF header and a JSON body on unsafe requests', async () => {
		const user = { id: 1, username: 'ada', role: 'admin' };
		const { calls, fetcher } = fakeFetch(() => json({ user }));
		const api = endpoints(new Client('', fetcher));
		const res = await api.login('ada', 'correct horse');
		expect(res.user.username).toBe('ada');
		const call = calls[0];
		expect(call.url).toBe('/api/auth/login');
		expect(call.init.method).toBe('POST');
		expect(headers(call)[CSRF_HEADER]).toBe('1');
		expect(headers(call)['content-type']).toBe('application/json');
		expect(JSON.parse(call.init.body as string)).toEqual({
			username: 'ada',
			password: 'correct horse'
		});
	});

	it('handles 204 without a body', async () => {
		const { calls, fetcher } = fakeFetch(() => new Response(null, { status: 204 }));
		const api = endpoints(new Client('', fetcher));
		await expect(api.logout()).resolves.toBeUndefined();
		expect(headers(calls[0])[CSRF_HEADER]).toBe('1');
	});

	it('passes search parameters and the abort signal', async () => {
		const { calls, fetcher } = fakeFetch(() =>
			json({ query: 'E24', total: 0, limit: 20, offset: 0, indexing: false, hits: [], groups: [] })
		);
		const api = endpoints(new Client('.', fetcher));
		const ctrl = new AbortController();
		await api.search('E24', { device: 7 }, ctrl.signal);
		expect(calls[0].url).toBe('./api/search?q=E24&device=7');
		expect(calls[0].init.signal).toBe(ctrl.signal);
	});

	it('builds the viewer endpoints (pins, notes, matches, in-document search)', async () => {
		const { calls, fetcher } = fakeFetch((c) =>
			c.init.method === 'DELETE' ? new Response(null, { status: 204 }) : json({})
		);
		const api = endpoints(new Client('./', fetcher));
		await api.matches(4, 2, 'E24 drain');
		await api.search('E24', { document: 4, limit: 50 });
		await api.createPin(3, { document_id: 4, page_no: 2, title: 'Error codes' });
		await api.updatePin(9, { title: 'Codes' });
		await api.reorderPins(3, [9, 8]);
		await api.deletePin(9);
		await api.notes(4, 2);
		await api.createNote(4, 2, 'Two tablets');
		await api.updateNote(5, 'Three');
		expect(calls.map((c) => `${c.init.method ?? ''} ${c.url}`)).toEqual([
			'GET ./api/documents/4/pages/2/matches?q=E24+drain',
			'GET ./api/search?q=E24&document=4&limit=50',
			'POST ./api/devices/3/pins',
			'PATCH ./api/pins/9',
			'PUT ./api/devices/3/pins/order',
			'DELETE ./api/pins/9',
			'GET ./api/documents/4/notes?page=2',
			'POST ./api/documents/4/notes',
			'PUT ./api/notes/5'
		]);
		expect(JSON.parse(calls[2].init.body as string)).toEqual({
			document_id: 4,
			page_no: 2,
			title: 'Error codes'
		});
		expect(JSON.parse(calls[4].init.body as string)).toEqual({ ids: [9, 8] });
		expect(headers(calls[3])[CSRF_HEADER]).toBe('1');
		expect(api.documentPdfUrl(4)).toBe('./api/documents/4/pdf');
		expect(api.thumbUrl(4, 2)).toBe('./api/documents/4/pages/2/thumb');
	});

	it('turns error bodies into ApiError', async () => {
		const { fetcher } = fakeFetch(() =>
			json({ error: 'unauthorized', message: 'wrong username or password' }, 401)
		);
		const api = endpoints(new Client('', fetcher));
		const err = await api.login('ada', 'nope').catch((e: unknown) => e);
		expect(err).toBeInstanceOf(ApiError);
		expect(err).toMatchObject({
			status: 401,
			code: 'unauthorized',
			message: 'wrong username or password'
		});
	});

	it('copes with non-JSON error bodies', async () => {
		const { fetcher } = fakeFetch(() => new Response('Bad Gateway', { status: 502 }));
		const err = await new Client('', fetcher).get('/me').catch((e: unknown) => e);
		expect(err).toMatchObject({ status: 502, code: 'http_error', message: 'HTTP 502' });
	});

	it('reports network failures as status 0', async () => {
		const fetcher = (() => Promise.reject(new TypeError('Failed to fetch'))) as typeof fetch;
		const err = await new Client('', fetcher).get('/me').catch((e: unknown) => e);
		expect(err).toMatchObject({ status: 0, code: 'network' });
	});

	it('rethrows aborts unchanged', async () => {
		const fetcher = (() =>
			Promise.reject(new DOMException('aborted', 'AbortError'))) as typeof fetch;
		const err = await new Client('', fetcher).get('/search').catch((e: unknown) => e);
		expect(err).toBeInstanceOf(DOMException);
		expect((err as DOMException).name).toBe('AbortError');
	});
});
