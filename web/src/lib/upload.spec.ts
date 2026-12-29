import { describe, expect, it } from 'vitest';
import { ApiError, CSRF_HEADER } from './api/client';
import { formatSize, uploadFile, type UploadXhr } from './upload';

/** An XMLHttpRequest stand-in the test drives by hand. */
class FakeXhr implements UploadXhr {
	method = '';
	url = '';
	headers: Record<string, string> = {};
	body: FormData | null = null;
	status = 0;
	responseText = '';
	withCredentials = false;
	aborted = false;
	upload: UploadXhr['upload'] = { onprogress: null };
	onload: (() => void) | null = null;
	onerror: (() => void) | null = null;
	onabort: (() => void) | null = null;

	open(method: string, url: string) {
		this.method = method;
		this.url = url;
	}
	setRequestHeader(name: string, value: string) {
		this.headers[name] = value;
	}
	send(body: FormData) {
		this.body = body;
	}
	abort() {
		this.aborted = true;
		this.onabort?.();
	}
	progress(loaded: number, total: number) {
		this.upload.onprogress?.({ loaded, total, lengthComputable: true });
	}
	respond(status: number, body: unknown) {
		this.status = status;
		this.responseText = typeof body === 'string' ? body : JSON.stringify(body);
		this.onload?.();
	}
}

function setup() {
	const xhr = new FakeXhr();
	const file = new File(['%PDF-1.4 test'], 'Bosch_SMV4HCX48E.pdf', { type: 'application/pdf' });
	return { xhr, file, factory: () => xhr };
}

describe('uploadFile', () => {
	it('posts the file as multipart with the CSRF header and reports progress', async () => {
		const { xhr, file, factory } = setup();
		const fractions: number[] = [];
		const p = uploadFile('/base/api/documents', file, {
			xhr: factory,
			onProgress: (f) => fractions.push(f)
		});
		expect(xhr.method).toBe('POST');
		expect(xhr.url).toBe('/base/api/documents');
		expect(xhr.headers[CSRF_HEADER]).toBe('1');
		expect(xhr.withCredentials).toBe(true);
		const sent = xhr.body?.get('file') as File;
		expect(sent.name).toBe('Bosch_SMV4HCX48E.pdf');
		xhr.progress(25, 100);
		xhr.progress(100, 100);
		const result = { documents: [{ id: 7, created: true }], rejected: [] };
		xhr.respond(201, result);
		await expect(p).resolves.toEqual(result);
		expect(fractions).toEqual([0.25, 1, 1]);
	});

	it('turns error responses into ApiErrors', async () => {
		const { xhr, file, factory } = setup();
		const p = uploadFile('/api/documents', file, { xhr: factory });
		xhr.respond(413, { error: 'payload_too_large', message: 'upload exceeds the limit of 1 MiB' });
		const err = await p.catch((e: unknown) => e);
		expect(err).toBeInstanceOf(ApiError);
		expect(err).toMatchObject({ status: 413, code: 'payload_too_large' });

		const s2 = setup();
		const p2 = uploadFile('/api/documents', s2.file, { xhr: s2.factory });
		s2.xhr.respond(502, 'Bad gateway');
		await expect(p2).rejects.toMatchObject({ status: 502, code: 'http_error' });

		const s3 = setup();
		const p3 = uploadFile('/api/documents', s3.file, { xhr: s3.factory });
		s3.xhr.onerror?.();
		await expect(p3).rejects.toMatchObject({ status: 0, code: 'network' });
	});

	it('aborts with the signal', async () => {
		const { xhr, file, factory } = setup();
		const c = new AbortController();
		const p = uploadFile('/api/documents', file, { xhr: factory, signal: c.signal });
		c.abort();
		await expect(p).rejects.toMatchObject({ name: 'AbortError' });
		expect(xhr.aborted).toBe(true);
		// Already aborted: nothing is sent.
		const s2 = setup();
		await expect(
			uploadFile('/api/documents', s2.file, { xhr: s2.factory, signal: c.signal })
		).rejects.toMatchObject({ name: 'AbortError' });
		expect(s2.xhr.body).toBeNull();
	});
});

describe('formatSize', () => {
	it('uses readable units', () => {
		expect(formatSize(512)).toBe('512 B');
		expect(formatSize(1536)).toBe('1.5 KB');
		expect(formatSize(25 * 1024 * 1024)).toBe('25 MB');
	});
});
