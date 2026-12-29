import { goto } from '$app/navigation';
import { resolve } from '$app/paths';
import { ApiError } from './api/client';
import { appPath, session } from './session.svelte';
import { t } from './i18n';

/** A message for the reader: friendly for network/server failures, else the server's text. */
export function errorMessage(e: unknown, fallback: string = t.errors.generic): string {
	if (e instanceof ApiError) {
		if (e.status === 0) return t.errors.network;
		if (e.status >= 500) return t.errors.server;
		return e.message || fallback;
	}
	return fallback;
}

/**
 * On a 401 (session expired or signed out elsewhere) forgets the session and
 * sends the browser to the login page. Returns true when it did.
 */
export function handleUnauthorized(e: unknown): boolean {
	if (!(e instanceof ApiError) || e.status !== 401) return false;
	// Signing out on purpose: the sign-out itself goes to the login page.
	if (session.leaving) return true;
	session.signedOut();
	const path = appPath(location.pathname, resolve('/'));
	// Already on the login page (a late request after signing out): stay, and
	// never nest `next=/login?next=…`.
	if (path === '/login') return true;
	const here = path + location.search + location.hash;
	void goto(resolve('/login') + `?next=${encodeURIComponent(here)}`, { replace: true });
	return true;
}
