// Offline favorites: favorite devices, their pinned pages and those
// pages' PDFs are kept in the Cache Storage cache `OFFLINE_CACHE`, which
// the service worker (web/sw/) falls back to when the network is gone.
//
// - The page itself fills the cache (the worker only reads it): API
//   responses as the app requests them, the PDFs of pinned pages (without
//   `Accept-Ranges`, so pdf.js reads them whole offline) and the server's
//   app shell for the device and viewer routes (with their own CSP).
// - A manifest in localStorage records which URLs belong to which device,
//   their size, and whose cache it is (the user id).
// - Budget: at most `DEFAULT_BUDGET`, and at most half of the browser's
//   storage quota; PDFs that do not fit are left out (the device is then
//   "partly" available offline).
// - Removing a favorite evicts what only it needed; on app load the copies
//   are synced with the favorites list (`syncOffline`); signing out (or
//   another user signing in) deletes the whole cache. The home-network
//   reader neither reads nor clears them.

import type { DeviceDetail, Favorite } from './api/types';

export const OFFLINE_CACHE = 'manualhive-offline';
const MANIFEST_KEY = 'manualhive-offline';
/** Default storage budget for offline copies. */
export const DEFAULT_BUDGET = 512 * 1024 * 1024;

export interface OfflineEntry {
	deviceId: number;
	/** Every URL this device's offline copy uses (absolute). */
	urls: string[];
	bytes: number;
	updatedAt: number;
	/** False when PDFs were left out for lack of space. */
	complete: boolean;
}

export interface OfflineManifest {
	userId: number;
	devices: Record<string, OfflineEntry>;
}

/** Builds `/api/...` URLs (the API client's `url`). */
export interface UrlBuilder {
	url(path: string, query?: Record<string, string | number | boolean | null | undefined>): string;
}

export interface OfflinePlan {
	/** JSON (and image) responses the device page and viewer request. */
	json: string[];
	/** PDFs of pinned pages: the viewer's PDF URL per document. */
	pdfs: string[];
	/** App routes (device page, viewer) whose shell must load offline. */
	pages: string[];
}

/** Splits a textarea into trimmed, non-empty lines. */
export function splitLines(s: string): string[] {
	return s
		.split(/[\n,]/)
		.map((l) => l.trim())
		.filter((l) => l.length > 0);
}

/**
 * What a device's offline copy holds: the requests the app shell, the
 * device page and the viewer (for each pinned document) make, as built by
 * the API client `c`; `root` is the app root path (ends with `/`).
 */
export function offlinePlan(device: DeviceDetail, c: UrlBuilder, root: string): OfflinePlan {
	const id = device.id;
	const json = new Set<string>([
		// Layout and app shell.
		c.url('/setup'),
		c.url('/me'),
		c.url('/locations'),
		c.url('/devices'),
		c.url('/favorites'),
		// Device page.
		c.url(`/devices/${id}`),
		c.url('/labels', { device: id }),
		c.url(`/devices/${id}/notes`),
		c.url(`/devices/${id}/consumables`),
		c.url(`/devices/${id}/log`),
		c.url(`/devices/${id}/tasks`),
		c.url(`/devices/${id}/task-suggestions`),
		c.url(`/devices/${id}/attachments`)
	]);
	if (device.photo_sha256) {
		json.add(c.url(`/devices/${id}/photo`, { v: device.photo_sha256.slice(0, 12) }));
	}
	for (const doc of device.documents) {
		if (doc.kind !== 'link' && doc.status === 'ready')
			json.add(c.url(`/documents/${doc.id}/chapters`));
	}
	const pdfs = new Set<string>();
	const pages = new Set<string>([`${root}device/${id}`]);
	for (const pin of device.pins) {
		const d = pin.document_id;
		for (const p of [
			`/documents/${d}`,
			`/documents/${d}/toc`,
			`/documents/${d}/pins`,
			`/documents/${d}/notes`,
			`/documents/${d}/pages/${pin.page_no}`,
			`/documents/${d}/pages/${pin.page_no}/thumb`
		]) {
			json.add(c.url(p));
		}
		pdfs.add(c.url(`/documents/${d}/pdf`));
		pages.add(`${root}view/${d}`);
	}
	return { json: [...json], pdfs: [...pdfs], pages: [...pages] };
}

/** URLs still needed by `manifest` (all devices except `except`). */
export function urlsInUse(manifest: OfflineManifest, except?: number): Set<string> {
	const used = new Set<string>();
	for (const e of Object.values(manifest.devices)) {
		if (e.deviceId === except) continue;
		for (const u of e.urls) used.add(u);
	}
	return used;
}

/** Bytes used by every device but `except`. */
export function bytesInUse(manifest: OfflineManifest, except?: number): number {
	return Object.values(manifest.devices)
		.filter((e) => e.deviceId !== except)
		.reduce((n, e) => n + e.bytes, 0);
}

/** The budget: `DEFAULT_BUDGET`, at most half of the quota when known. */
export function budgetFor(quota: number | undefined): number {
	return quota && quota > 0 ? Math.min(DEFAULT_BUDGET, Math.floor(quota / 2)) : DEFAULT_BUDGET;
}

// --------------------------------------------------------------- browser --

/** Whether this browser can keep offline copies (Cache Storage, secure context). */
export function offlineSupported(): boolean {
	return typeof window !== 'undefined' && 'caches' in window && window.isSecureContext;
}

function storage(): Storage | null {
	try {
		return window.localStorage;
	} catch {
		return null;
	}
}

export function readManifest(): OfflineManifest | null {
	const raw = storage()?.getItem(MANIFEST_KEY);
	if (!raw) return null;
	try {
		const m = JSON.parse(raw) as OfflineManifest;
		return typeof m.userId === 'number' && m.devices && typeof m.devices === 'object' ? m : null;
	} catch {
		return null;
	}
}

function writeManifest(m: OfflineManifest | null) {
	const s = storage();
	if (!s) return;
	if (m) s.setItem(MANIFEST_KEY, JSON.stringify(m));
	else s.removeItem(MANIFEST_KEY);
}

/** The offline copy of `deviceId`, if there is one. */
export function offlineEntry(deviceId: number): OfflineEntry | null {
	return readManifest()?.devices[String(deviceId)] ?? null;
}

/** Deletes every offline copy (signing out; another user signing in). */
export async function clearOffline(): Promise<void> {
	writeManifest(null);
	if (typeof window !== 'undefined' && 'caches' in window) {
		try {
			await caches.delete(OFFLINE_CACHE);
		} catch {
			// Nothing to delete.
		}
	}
}

/** Drops copies that belong to another user than `userId`. */
export async function claimOffline(userId: number): Promise<void> {
	const m = readManifest();
	if (m && m.userId !== userId) await clearOffline();
}

/** Asks the browser not to evict the offline copies under storage pressure. */
export async function requestPersistence(): Promise<boolean> {
	try {
		return (await navigator.storage?.persist?.()) ?? false;
	} catch {
		return false;
	}
}

async function budget(): Promise<number> {
	try {
		const est = await navigator.storage?.estimate?.();
		return budgetFor(est?.quota);
	} catch {
		return DEFAULT_BUDGET;
	}
}

const absolute = (u: string) => new URL(u, location.href).href;

async function fetchOk(url: string): Promise<Response | null> {
	try {
		const res = await fetch(url, { credentials: 'same-origin', cache: 'no-store' });
		return res.ok ? res : null;
	} catch {
		return null;
	}
}

/**
 * (Re)builds the offline copy of a device for user `userId`. `load` fetches
 * the device (the API client's `device`), `c` builds API URLs, `root` is
 * the app root path. Returns the new entry.
 */
export async function saveOffline(
	deviceId: number,
	opts: {
		userId: number;
		load: (id: number) => Promise<DeviceDetail>;
		c: UrlBuilder;
		root: string;
	}
): Promise<OfflineEntry> {
	await claimOffline(opts.userId);
	void requestPersistence();
	const device = await opts.load(deviceId);
	const plan = offlinePlan(device, opts.c, opts.root);
	const cache = await caches.open(OFFLINE_CACHE);
	const manifest = readManifest() ?? { userId: opts.userId, devices: {} };
	const limit = (await budget()) - bytesInUse(manifest, deviceId);
	const urls: string[] = [];
	let bytes = 0;
	let complete = true;

	const keep = async (url: string, res: Response) => {
		const body = await res.blob();
		const headers = new Headers();
		const type = res.headers.get('content-type');
		if (type) headers.set('content-type', type);
		const csp = res.headers.get('content-security-policy');
		if (csp) headers.set('content-security-policy', csp);
		headers.set('content-length', String(body.size));
		await cache.put(absolute(url), new Response(body, { status: 200, headers }));
		urls.push(absolute(url));
		bytes += body.size;
	};

	for (const url of [...plan.json, ...plan.pages]) {
		const res = await fetchOk(url);
		if (res) await keep(url, res);
	}
	// PDFs another favorite keeps already are shared, not fetched again
	// (their bytes count for that favorite); a PDF that does not fit is
	// only deleted when no other favorite uses it.
	const shared = urlsInUse(manifest, deviceId);
	for (const url of plan.pdfs) {
		const abs = absolute(url);
		if (shared.has(abs) && (await cache.match(abs))) {
			urls.push(abs);
			continue;
		}
		const res = await fetchOk(url);
		if (!res) {
			complete = false;
			continue;
		}
		const size = Number(res.headers.get('content-length') ?? '0');
		if (bytes + size > limit) {
			complete = false;
			await res.body?.cancel();
			if (!urlsInUse(readManifest() ?? manifest, deviceId).has(abs)) await cache.delete(abs);
			continue;
		}
		await keep(url, res);
		if (bytes > limit) {
			// The length was unknown and it did not fit after all.
			urls.pop();
			if (!urlsInUse(readManifest() ?? manifest, deviceId).has(abs)) await cache.delete(abs);
			complete = false;
		}
	}
	const entry: OfflineEntry = { deviceId, urls, bytes, updatedAt: Date.now(), complete };
	// Re-read: another device may have been saved meanwhile.
	const latest = readManifest() ?? manifest;
	const stale = latest.devices[String(deviceId)]?.urls ?? [];
	latest.devices[String(deviceId)] = entry;
	writeManifest(latest);
	const used = urlsInUse(latest);
	for (const u of stale) if (!used.has(u)) await cache.delete(u);
	return entry;
}

/** Removes the offline copy of `deviceId` (and what only it used). */
export async function removeOffline(deviceId: number): Promise<void> {
	const m = readManifest();
	const entry = m?.devices[String(deviceId)];
	if (!m || !entry) return;
	delete m.devices[String(deviceId)];
	if (!Object.keys(m.devices).length) {
		await clearOffline();
		return;
	}
	writeManifest(m);
	const used = urlsInUse(m);
	try {
		const cache = await caches.open(OFFLINE_CACHE);
		for (const u of entry.urls) if (!used.has(u)) await cache.delete(u);
	} catch {
		// The cache is gone already.
	}
}

/** Device ids among `favorites`. */
export function favoriteDevices(favorites: Favorite[]): number[] {
	return favorites.flatMap((f) => (f.device_id === null ? [] : [f.device_id]));
}

/** What [`syncOffline`] does: devices to cache and devices to evict. */
export function syncPlan(
	manifest: OfflineManifest | null,
	favorites: number[]
): { save: number[]; evict: number[] } {
	const have = new Set(Object.values(manifest?.devices ?? {}).map((e) => e.deviceId));
	const want = new Set(favorites);
	return {
		save: [...want].filter((id) => !have.has(id)),
		evict: [...have].filter((id) => !want.has(id))
	};
}

/**
 * Brings the offline copies in line with the favorites list of user
 * `userId` (on app load, signed in and online): favorites without a copy
 * are cached, copies of devices that are no longer favorites are evicted
 * (e.g. after unstarring on another device or in another tab).
 */
export async function syncOffline(opts: {
	userId: number;
	favorites: () => Promise<Favorite[]>;
	load: (id: number) => Promise<DeviceDetail>;
	c: UrlBuilder;
	root: string;
}): Promise<void> {
	await claimOffline(opts.userId);
	const plan = syncPlan(readManifest(), favoriteDevices(await opts.favorites()));
	for (const id of plan.evict) await removeOffline(id);
	for (const id of plan.save) {
		try {
			await saveOffline(id, opts);
		} catch {
			// Not reachable now (deleted, offline): the next load retries.
		}
	}
}
