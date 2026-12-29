import { apiUrl } from './health';

/** Header that marks requests as coming from our UI (server-side CSRF check). */
export const CSRF_HEADER = 'X-ManualHive-CSRF';

/** Header naming the space the user switched to; absent: all their spaces. */
export const SPACE_HEADER = 'X-ManualHive-Space';

let chosenSpace: number | null = null;

/** Narrows lists (and where new things land) to one space; `null`: all spaces. */
export function setSpaceHeader(id: number | null): void {
	chosenSpace = id;
}

/** The headers every API request carries for the chosen space. */
export function spaceHeaders(): Record<string, string> {
	return chosenSpace === null ? {} : { [SPACE_HEADER]: String(chosenSpace) };
}

/** A failed API call: HTTP status (0 = network failure) and the server's error code. */
export class ApiError extends Error {
	readonly status: number;
	readonly code: string;
	/** A document the error refers to (e.g. the existing copy of a duplicate). */
	readonly documentId: number | null;

	constructor(status: number, code: string, message: string, documentId: number | null = null) {
		super(message);
		this.name = 'ApiError';
		this.status = status;
		this.code = code;
		this.documentId = documentId;
	}
}

export type Query = Record<string, string | number | boolean | null | undefined>;

export interface RequestOptions {
	method?: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE';
	/** JSON-encoded unless it is `FormData`. */
	body?: unknown;
	query?: Query;
	signal?: AbortSignal;
}

/** Builds `?a=1&b=2`, skipping null/undefined values. */
export function queryString(query: Query | undefined): string {
	if (!query) return '';
	const params = new URLSearchParams();
	for (const [k, v] of Object.entries(query)) {
		if (v === undefined || v === null) continue;
		params.append(k, String(v));
	}
	const s = params.toString();
	return s ? `?${s}` : '';
}

const SAFE = new Set(['GET', 'HEAD']);

/**
 * A small JSON client for `/api`, relative to the app base so it works under a
 * path prefix. Unsafe methods carry the CSRF header; the session is the
 * HttpOnly cookie the browser sends along.
 */
export class Client {
	readonly base: string;
	private readonly fetcher: typeof fetch;

	constructor(base: string, fetcher: typeof fetch = (...args) => fetch(...args)) {
		this.base = base;
		this.fetcher = fetcher;
	}

	url(path: string, query?: Query): string {
		return apiUrl(this.base, path) + queryString(query);
	}

	async request<T>(path: string, opts: RequestOptions = {}): Promise<T> {
		const method = opts.method ?? 'GET';
		const headers: Record<string, string> = { accept: 'application/json', ...spaceHeaders() };
		if (!SAFE.has(method)) headers[CSRF_HEADER] = '1';
		let body: BodyInit | undefined;
		if (opts.body instanceof FormData) {
			body = opts.body;
		} else if (opts.body !== undefined) {
			headers['content-type'] = 'application/json';
			body = JSON.stringify(opts.body);
		}
		let res: Response;
		try {
			res = await this.fetcher(this.url(path, opts.query), {
				method,
				headers,
				body,
				credentials: 'same-origin',
				signal: opts.signal
			});
		} catch (e) {
			if (e instanceof DOMException && e.name === 'AbortError') throw e;
			throw new ApiError(0, 'network', e instanceof Error ? e.message : String(e));
		}
		if (res.status === 204) return undefined as T;
		const text = await res.text();
		let data: unknown = undefined;
		if (text) {
			try {
				data = JSON.parse(text);
			} catch {
				if (res.ok) throw new ApiError(res.status, 'bad_response', 'unexpected response');
			}
		}
		if (!res.ok) {
			const err = (data ?? {}) as { error?: unknown; message?: unknown; document_id?: unknown };
			throw new ApiError(
				res.status,
				typeof err.error === 'string' ? err.error : 'http_error',
				typeof err.message === 'string' ? err.message : `HTTP ${res.status}`,
				typeof err.document_id === 'number' ? err.document_id : null
			);
		}
		return data as T;
	}

	get<T>(path: string, query?: Query, signal?: AbortSignal): Promise<T> {
		return this.request<T>(path, { query, signal });
	}

	post<T>(path: string, body?: unknown): Promise<T> {
		return this.request<T>(path, { method: 'POST', body });
	}

	put<T>(path: string, body?: unknown): Promise<T> {
		return this.request<T>(path, { method: 'PUT', body });
	}

	patch<T>(path: string, body?: unknown): Promise<T> {
		return this.request<T>(path, { method: 'PATCH', body });
	}

	delete<T>(path: string): Promise<T> {
		return this.request<T>(path, { method: 'DELETE' });
	}
}

/** True for aborted fetches (a newer search replaced this one). */
export function isAbort(e: unknown): boolean {
	return e instanceof DOMException && e.name === 'AbortError';
}
