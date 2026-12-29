import type { ClientInit } from '@sveltejs/kit/hooks';
import { resolve } from '$app/paths';
import { registerServiceWorker } from '#lib/pwa.ts';

/**
 * Runs once at startup, before the first navigation. The shell's `<link>`
 * hrefs are relative to the URL the app booted at; browsers re-resolve them
 * (e.g. the favicon, the web app manifest) after client-side navigation to a
 * route of another depth, which would point outside a path prefix such as
 * Home Assistant Ingress. Pin them to absolute paths now, while they still
 * resolve correctly.
 */
export const init: ClientInit = () => {
	const pinned = 'link[rel~="icon"], link[rel="apple-touch-icon"], link[rel="manifest"]';
	for (const link of document.head.querySelectorAll<HTMLLinkElement>(pinned)) {
		link.href = new URL(link.href).pathname;
	}
	if (!import.meta.env.DEV) registerServiceWorker(resolve('/'));
};
