// Service worker registration (the worker itself is web/sw/, generated into
// build/sw.js by scripts/build-sw.js). Its script and scope are the app root,
// so behind a path prefix (Home Assistant Ingress) it stays inside the prefix.

/** Script URL and scope for the app root `root` (a path ending in `/`). */
export function serviceWorkerTarget(root: string): { script: string; scope: string } {
	const scope = root.endsWith('/') ? root : `${root}/`;
	return { script: `${scope}sw.js`, scope };
}

/**
 * Registers the service worker after the page has loaded. Browsers only
 * offer service workers in secure contexts (HTTPS, localhost); elsewhere,
 * and on any failure, the app simply works without one.
 */
export function registerServiceWorker(root: string): void {
	if (!('serviceWorker' in navigator)) return;
	const { script, scope } = serviceWorkerTarget(root);
	const register = () => {
		navigator.serviceWorker.register(script, { scope, updateViaCache: 'none' }).catch(() => {
			// Without a service worker the app still works (no offline shell).
		});
	};
	if (document.readyState === 'complete') register();
	else window.addEventListener('load', register, { once: true });
}
