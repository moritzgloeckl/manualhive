export interface Health {
	status: string;
	version: string;
}

/**
 * Resolve an API path against the app base, so requests work when the app is
 * served under a prefix (e.g. Home Assistant Ingress).
 */
export function apiUrl(base: string, path: string): string {
	const b = base.endsWith('/') ? base.slice(0, -1) : base;
	const p = path.startsWith('/') ? path : `/${path}`;
	return `${b}/api${p}`;
}

export function isHealth(value: unknown): value is Health {
	if (typeof value !== 'object' || value === null) return false;
	const v = value as Record<string, unknown>;
	return typeof v.status === 'string' && typeof v.version === 'string';
}

export async function fetchHealth(base: string, fetcher: typeof fetch = fetch): Promise<Health> {
	const res = await fetcher(apiUrl(base, '/health'), { headers: { accept: 'application/json' } });
	if (!res.ok) throw new Error(`health check failed: HTTP ${res.status}`);
	const body: unknown = await res.json();
	if (!isHealth(body)) throw new Error('health check failed: unexpected response');
	return body;
}
