// Request routing of the service worker. Plain JavaScript without imports:
// scripts/build-sw.js inlines this file (minus `export`) into build/sw.js,
// and sw/policy.spec.js tests it.

/**
 * API reads an offline copy of a favorite device can answer: the
 * session and shell data, devices, labels and a document's metadata,
 * pages and PDF. Everything else under the API is never touched.
 */
const OFFLINE_API = /^api\/(setup|me|locations|devices|favorites|labels|documents\/\d+)(\/|$)/;

/** App routes an offline copy keeps the server's shell for. */
const OFFLINE_PAGE = /^(device|view)\/\d+\/?$/;

/**
 * What the service worker does with a request:
 * - `network`: nothing (the browser handles it; never cached). Every
 *   unsafe method, sticker links, downloads, the rest of the API, anything
 *   outside the worker's scope.
 * - `cache`: a precached build file (hashed, immutable); served from the
 *   cache, falling back to the network.
 * - `shell`: a navigation to the app root; network first, the precached
 *   shell when offline.
 * - `offline`: a GET of the API that an offline favorite may hold
 *   ([`OFFLINE_API`]); network first, the offline copy (if any) when the
 *   network fails. The worker never writes that cache: the page fills it
 *   for favorites (src/lib/offline.ts) and empties it on sign-out.
 * - `page`: a navigation to a device page or the viewer; network first,
 *   the offline copy of that route's shell when the network fails.
 *
 * @param {string} scope Absolute URL of the worker's scope (ends with `/`).
 * @param {string} url Absolute request URL.
 * @param {string} method HTTP method.
 * @param {string} mode Request mode (`navigate` for page loads).
 * @param {Set<string>} precached Precached paths relative to the scope.
 * @returns {'network' | 'cache' | 'shell' | 'offline' | 'page'}
 */
export function route(scope, url, method, mode, precached) {
	if (method !== 'GET' || !url.startsWith(scope)) return 'network';
	const rest = url.slice(scope.length);
	const path = rest.split(/[?#]/, 1)[0];
	if (path === 'api' || path.startsWith('api/') || path.startsWith('go/')) {
		return mode !== 'navigate' && OFFLINE_API.test(path) ? 'offline' : 'network';
	}
	if (mode === 'navigate') {
		if (path === '' || path === 'index.html') return 'shell';
		return OFFLINE_PAGE.test(path) ? 'page' : 'network';
	}
	if (rest === path && precached.has(path)) return 'cache';
	return 'network';
}
