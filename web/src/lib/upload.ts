import { ApiError, CSRF_HEADER, spaceHeaders } from './api/client';
import type { UploadResult } from './api/types';

/** The XMLHttpRequest surface the uploader uses (a fake in tests). */
export interface UploadXhr {
	open(method: string, url: string): void;
	setRequestHeader(name: string, value: string): void;
	send(body: FormData): void;
	abort(): void;
	readonly status: number;
	readonly responseText: string;
	withCredentials: boolean;
	upload: {
		onprogress: ((e: { loaded: number; total: number; lengthComputable: boolean }) => void) | null;
	};
	onload: (() => void) | null;
	onerror: (() => void) | null;
	onabort: (() => void) | null;
}

export interface UploadOptions {
	/** Called with the fraction (0..1) of the request body sent. */
	onProgress?: (fraction: number) => void;
	signal?: AbortSignal;
	/** Creates the request (default: a real XMLHttpRequest). */
	xhr?: () => UploadXhr;
}

/**
 * Uploads one file to `POST /api/documents` with upload progress (fetch has
 * no portable upload progress, XMLHttpRequest does). Resolves with the
 * server's result (which may list the file under `rejected`); rejects with
 * an `ApiError` (status 0 for network failures) or an `AbortError`.
 */
export function uploadFile(
	url: string,
	file: File,
	opts: UploadOptions = {}
): Promise<UploadResult> {
	return new Promise((resolve, reject) => {
		if (opts.signal?.aborted) {
			reject(new DOMException('aborted', 'AbortError'));
			return;
		}
		const xhr = opts.xhr ? opts.xhr() : (new XMLHttpRequest() as unknown as UploadXhr);
		const onAbort = () => xhr.abort();
		opts.signal?.addEventListener('abort', onAbort, { once: true });
		const done = () => opts.signal?.removeEventListener('abort', onAbort);
		xhr.open('POST', url);
		xhr.withCredentials = true;
		xhr.setRequestHeader(CSRF_HEADER, '1');
		xhr.setRequestHeader('accept', 'application/json');
		for (const [k, v] of Object.entries(spaceHeaders())) xhr.setRequestHeader(k, v);
		xhr.upload.onprogress = (e) => {
			if (e.lengthComputable && e.total > 0) opts.onProgress?.(Math.min(1, e.loaded / e.total));
		};
		xhr.onload = () => {
			done();
			let data: unknown = undefined;
			try {
				data = xhr.responseText ? JSON.parse(xhr.responseText) : undefined;
			} catch {
				// handled below
			}
			if (xhr.status >= 200 && xhr.status < 300 && data && typeof data === 'object') {
				opts.onProgress?.(1);
				resolve(data as UploadResult);
				return;
			}
			const err = (data ?? {}) as { error?: unknown; message?: unknown };
			reject(
				new ApiError(
					xhr.status,
					typeof err.error === 'string' ? err.error : 'http_error',
					typeof err.message === 'string' ? err.message : `HTTP ${xhr.status}`
				)
			);
		};
		xhr.onerror = () => {
			done();
			reject(new ApiError(0, 'network', 'upload failed'));
		};
		xhr.onabort = () => {
			done();
			reject(new DOMException('aborted', 'AbortError'));
		};
		const form = new FormData();
		form.append('file', file, file.name);
		xhr.send(form);
	});
}

/** File types the server accepts (by magic bytes; this only guides the picker). */
export const ACCEPT =
	'.pdf,.jpg,.jpeg,.png,.webp,.tif,.tiff,application/pdf,image/jpeg,image/png,image/webp,image/tiff';

/** "1.2 MB"-style sizes. */
export function formatSize(bytes: number): string {
	if (bytes < 1024) return `${bytes} B`;
	const units = ['KB', 'MB', 'GB'];
	let v = bytes / 1024;
	let i = 0;
	while (v >= 1024 && i < units.length - 1) {
		v /= 1024;
		i++;
	}
	return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${units[i]}`;
}
