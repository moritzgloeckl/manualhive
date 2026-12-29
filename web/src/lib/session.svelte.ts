import { setSpaceHeader } from './api/client';
import type { Role, SpaceView, User } from './api/types';

/** Who is signed in. Loaded once by the root layout, updated on login/logout. */
class Session {
	user = $state<User | null>(null);
	/** How the user is signed in (`lan`: reading on the home network without an account). */
	method = $state<string | null>(null);
	/** Signed in with a reader-device passkey: read-only, cannot manage the account. */
	readerDevice = $state(false);
	needsSetup = $state(false);
	loaded = $state(false);
	/** The spaces this user can see; the switcher shows from two on. */
	spaces = $state<SpaceView[]>([]);
	/** The space the user switched to; `null`: all their spaces. */
	space = $state<number | null>(null);
	/** Whether `spaces` was loaded for the signed-in user. */
	spacesLoaded = false;
	/**
	 * True while the user deliberately signs out. Requests still in flight then
	 * get a 401; they must not race the sign-out's own move to the login page.
	 */
	leaving = false;

	/** The home-network virtual reader (LAN-trusted reader mode): read-only, no account. */
	get lan(): boolean {
		return this.user !== null && this.method === 'lan';
	}

	get canEdit(): boolean {
		return this.user !== null && roleAllows(this.user.role, 'editor');
	}

	get isAdmin(): boolean {
		return this.user !== null && roleAllows(this.user.role, 'admin');
	}

	/** Whether the space switcher shows (more than one space). */
	get multiSpace(): boolean {
		return this.spaces.length > 1;
	}

	/** Spaces this user may add things to. */
	get editableSpaces(): SpaceView[] {
		return this.spaces.filter((s) => s.role === 'editor');
	}

	/** Sets the user's spaces and restores their last choice (if still valid). */
	setSpaces(spaces: SpaceView[]) {
		this.spaces = spaces;
		this.spacesLoaded = true;
		const stored = this.user ? readStoredSpace(this.user.id) : null;
		this.chooseSpace(pickSpace(spaces, stored), false);
	}

	/** Switches to one space (`null`: all of them) and remembers it on this browser. */
	chooseSpace(id: number | null, remember = true) {
		this.space = id;
		setSpaceHeader(id);
		if (remember && this.user) storeSpace(this.user.id, id);
	}

	signedIn(user: User, method: string = 'session', readerDevice = false) {
		this.user = user;
		this.method = method;
		this.readerDevice = readerDevice;
		this.needsSetup = false;
		this.loaded = true;
		this.leaving = false;
		this.spacesLoaded = false;
	}

	signedOut() {
		this.spaces = [];
		this.spacesLoaded = false;
		this.space = null;
		setSpaceHeader(null);
		this.user = null;
		this.method = null;
		this.readerDevice = false;
		this.loaded = true;
	}
}

export const session = new Session();

/**
 * The space to show: the stored choice when the user still has that space
 * and more than one space, else all (`null`).
 */
export function pickSpace(spaces: SpaceView[], stored: number | null): number | null {
	if (spaces.length < 2 || stored === null) return null;
	return spaces.some((s) => s.id === stored) ? stored : null;
}

const SPACE_KEY = 'manualhive.space.';

function readStoredSpace(userId: number): number | null {
	try {
		const v = localStorage.getItem(SPACE_KEY + userId);
		const n = v === null ? NaN : Number(v);
		return Number.isInteger(n) && n > 0 ? n : null;
	} catch {
		return null;
	}
}

function storeSpace(userId: number, id: number | null): void {
	try {
		if (id === null) localStorage.removeItem(SPACE_KEY + userId);
		else localStorage.setItem(SPACE_KEY + userId, String(id));
	} catch {
		// Private mode: the choice lasts until reload.
	}
}

const RANK: Record<Role, number> = { reader: 1, editor: 2, admin: 3 };

export function roleAllows(role: Role, required: Role): boolean {
	return RANK[role] >= RANK[required];
}

/** Route-id prefixes and the role they need (first match wins). */
const ROLE_ROUTES: [string, Role][] = [
	['/manage/users', 'admin'],
	['/manage/spaces', 'admin'],
	['/manage/settings', 'admin'],
	['/manage/ledger', 'admin'],
	['/manage/notifications', 'admin'],
	['/manage/finder', 'admin'],
	['/manage/sign-in', 'admin'],
	['/manage', 'editor'],
	['/device/[id]/sticker', 'editor'],
	['/view/[doc]/ai', 'editor'],
	['/import', 'editor'],
	['/inbox', 'editor'],
	['/scan', 'editor'],
	['/nameplates', 'editor'],
	['/find', 'editor']
];

/** The role a route needs beyond being signed in, or null. */
export function requiredRole(routeId: string | null): Role | null {
	if (routeId === null) return null;
	for (const [prefix, role] of ROLE_ROUTES) {
		if (routeId === prefix || routeId.startsWith(prefix + '/')) return role;
	}
	return null;
}

/** Whether `role` may open `routeId`. */
export function canOpen(routeId: string | null, role: Role): boolean {
	const need = requiredRole(routeId);
	return need === null || roleAllows(role, need);
}

/** Routes reachable without a session. */
const PUBLIC = new Set(['/login', '/setup']);

/**
 * Where to send the browser for `routeId`, or null to stay. `here` is the
 * current app-relative location (path, query and hash), kept as `next` so
 * login returns to it (e.g. a sticker link to a viewer page).
 */
export function guard(
	routeId: string | null,
	state: { needsSetup: boolean; signedIn: boolean; lan?: boolean },
	here: string
): string | null {
	if (state.needsSetup) return routeId === '/setup' ? null : '/setup';
	if (routeId === '/setup') return state.signedIn ? '/' : '/login';
	if (!state.signedIn) {
		if (routeId !== null && PUBLIC.has(routeId)) return null;
		return here && here !== '/' ? `/login?next=${encodeURIComponent(here)}` : '/login';
	}
	// Reading on the home network without an account: signing in stays possible.
	if (routeId === '/login') return state.lan ? null : '/';
	return null;
}

/** The app-relative part of `pathname` (`base` is the app's resolved root, ending in `/`). */
export function appPath(pathname: string, base: string): string {
	const prefix = base.endsWith('/') ? base.slice(0, -1) : base;
	if (prefix && pathname.startsWith(prefix)) pathname = pathname.slice(prefix.length);
	return pathname.startsWith('/') ? pathname : `/${pathname}`;
}

/** Any C0 control character, DEL or C1 control character. */
// eslint-disable-next-line no-control-regex
const CONTROL = /[\u0000-\u001f\u007f-\u009f]/;

/**
 * A safe post-login target: an app-relative path that stays on this origin,
 * else `/`. Control characters are refused outright (URL parsers drop tabs
 * and newlines, so `/<TAB>/evil.example` would become `//evil.example`), and
 * the path must resolve to the same origin as a relative URL (catches
 * `//host`, `/\host` and other parser quirks).
 */
export function safeNext(next: string | null): string {
	if (!next || !next.startsWith('/') || CONTROL.test(next)) return '/';
	const origin = 'http://app.invalid';
	try {
		// A one-off parse, not reactive state.
		// eslint-disable-next-line svelte/prefer-svelte-reactivity
		if (new URL(next, origin).origin !== origin) return '/';
	} catch {
		return '/';
	}
	return next;
}
