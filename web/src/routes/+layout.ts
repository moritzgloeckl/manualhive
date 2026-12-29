// Single-page app: no server-side rendering. Individual pages opt into prerendering.
import { error, redirect } from '@sveltejs/kit';
import { resolve } from '$app/paths';
import { api, ApiError } from '#lib/api/index.ts';
import { errorMessage } from '#lib/errors.ts';
import { claimOffline, offlineSupported, syncOffline } from '#lib/offline.ts';
import { appPath, canOpen, guard, session } from '#lib/session.svelte.ts';
import type { LayoutLoad } from './$types';

export const ssr = false;
export const prerender = false;

async function loadSession(): Promise<void> {
	const a = api();
	const status = await a.setupStatus();
	if (status.needs_setup) {
		session.user = null;
		session.needsSetup = true;
		session.loaded = true;
		return;
	}
	try {
		const me = await a.me();
		session.signedIn(me.user, me.auth.method, me.auth.reader_device === true);
		session.setSpaces(me.spaces ?? []);
		// The home-network reader leaves offline copies alone: they belong
		// to whoever signs in on this browser (and are cleared on sign-out
		// or when someone else signs in).
		if (me.auth.method === 'lan') return;
		// Offline copies of another user (or kept before a sign-out that
		// could not reach this page) are dropped; the rest follow the
		// favorites list (in the background).
		await claimOffline(me.user.id);
		if (offlineSupported() && navigator.onLine) {
			void syncOffline({
				userId: me.user.id,
				favorites: () => a.favorites(),
				load: (id) => a.device(id),
				c: a.client,
				root: resolve('/')
			}).catch(() => undefined);
		}
	} catch (e) {
		if (e instanceof ApiError && e.status === 401) session.signedOut();
		else throw e;
	}
}

/** Loads the session once, then sends the browser to setup/login as needed. */
export const load: LayoutLoad = async ({ route, url }) => {
	if (!session.loaded) {
		try {
			await loadSession();
		} catch (e) {
			error(503, errorMessage(e));
		}
	}
	// Signed in on the login or setup page: the spaces come with /api/me.
	if (session.user && !session.spacesLoaded) {
		try {
			session.setSpaces((await api().me()).spaces ?? []);
		} catch {
			session.setSpaces([]);
		}
	}
	// The hash is client-only (no SSR), so it can be kept for after login.
	const here = appPath(url.pathname, resolve('/')) + url.search + location.hash;
	const target = guard(
		route.id,
		{ needsSetup: session.needsSetup, signedIn: session.user !== null, lan: session.lan },
		here
	);
	if (target) redirect(307, resolve('/') + target.slice(1));
	// Management screens: the layout shows a friendly 403 (inside the app
	// shell) for roles that may not use them; the page itself does not load.
	return { forbidden: session.user !== null && !canOpen(route.id, session.user.role) };
};
