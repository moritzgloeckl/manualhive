// @ts-nocheck -- service-worker globals; the DOM typings of this project would type `self` as a window.
// Manual Hive service worker: caches the app shell, and answers from the
// offline copies of favorite devices when the network is gone.
// scripts/build-sw.js prepends `VERSION`, `PRECACHE` (paths relative to the
// scope) and `route` (sw/policy.js). The worker never stores API responses
// itself: the page fills the offline cache for favorites and deletes it on
// sign-out (src/lib/offline.ts); downloads and the rest of the API are not
// touched (see policy.js).

const CACHE_PREFIX = 'manualhive-shell-';
/** Same name as `OFFLINE_CACHE` in src/lib/offline.ts. */
const OFFLINE_CACHE = 'manualhive-offline';
const CACHE = CACHE_PREFIX + VERSION;
const precached = new Set(PRECACHE);

const scope = () => self.registration.scope;
const absolute = (path) => new URL(path, scope()).href;

self.addEventListener('install', (event) => {
	event.waitUntil(
		(async () => {
			const cache = await caches.open(CACHE);
			// '' is the app root: the shell page.
			await cache.addAll(['', ...PRECACHE].map(absolute));
			await self.skipWaiting();
		})()
	);
});

self.addEventListener('activate', (event) => {
	event.waitUntil(
		(async () => {
			for (const key of await caches.keys()) {
				if (key.startsWith(CACHE_PREFIX) && key !== CACHE) await caches.delete(key);
			}
			await self.clients.claim();
		})()
	);
});

self.addEventListener('fetch', (event) => {
	const req = event.request;
	const how = route(scope(), req.url, req.method, req.mode, precached);
	if (how === 'cache') {
		event.respondWith(
			(async () => (await caches.match(req, { cacheName: CACHE })) ?? fetch(req))()
		);
	} else if (how === 'shell') {
		event.respondWith(
			(async () => {
				try {
					return await fetch(req);
				} catch (e) {
					const shell = await caches.match(absolute(''), { cacheName: CACHE });
					if (shell) return shell;
					throw e;
				}
			})()
		);
	} else if (how === 'offline' || how === 'page') {
		event.respondWith(
			(async () => {
				try {
					return await fetch(req);
				} catch (e) {
					const copy = await caches.match(req.url, {
						cacheName: OFFLINE_CACHE,
						// The viewer's route carries its page in the query.
						ignoreSearch: how === 'page'
					});
					if (copy) return copy;
					throw e;
				}
			})()
		);
	}
	// 'network': not handled; the browser fetches it as if there were no worker.
});
