// Share links and technician passes: helpers for the create
// form and the list.

import type {
	ShareLink,
	ShareLinkCreated,
	ShareLinkInput,
	ShareLinkKind,
	ShareLinkRestore,
	ShareTarget
} from './api/types';
import { fmt, locale, plural, t } from './i18n';

/** Expiry choices in days; the server allows 1 to 90. */
export const EXPIRY_DAYS = [1, 3, 7, 14, 30, 90] as const;
export type ExpiryDays = (typeof EXPIRY_DAYS)[number];
/** The preselected expiry. */
export const DEFAULT_DAYS: ExpiryDays = 7;
/** Expiry choices of a technician pass; the server allows 1 to 14. */
export const TECHNICIAN_DAYS = [1, 3, 7, 14] as const;
/** Longest note on a technician pass (characters). */
export const MAX_NOTE_CHARS = 1000;

/** The expiry choices for a kind of link. */
export function expiryChoices(kind: ShareLinkKind): readonly ExpiryDays[] {
	return kind === 'technician' ? TECHNICIAN_DAYS : EXPIRY_DAYS;
}

export interface ShareForm {
	recipient: string;
	days: number;
	includeFiles: boolean;
	allowDownload: boolean;
	/** `share` unless given; `technician` only for a device. */
	kind?: ShareLinkKind;
	/** Technician passes only. */
	note?: string;
}

/**
 * The request body for `target` and the form (a download only with the
 * files; a technician pass only for a device, with its note).
 */
export function shareInput(target: ShareTarget, f: ShareForm): ShareLinkInput {
	const base: ShareLinkInput = {
		recipient: f.recipient.trim(),
		expires_in_days: f.days,
		include_files: f.includeFiles,
		allow_download: f.includeFiles && f.allowDownload
	};
	if ('device' in target && f.kind === 'technician') {
		const note = (f.note ?? '').trim();
		return {
			...base,
			kind: 'technician',
			...(note ? { note } : {}),
			device_id: target.device
		};
	}
	if ('device' in target) return { ...base, device_id: target.device };
	if ('location' in target) return { ...base, location_id: target.location };
	return { ...base, space_id: target.space };
}

/**
 * The address to hand to the guest: the server's (public base URL or the
 * request's address), else the path on this app's own address, else
 * `null` (Home Assistant Ingress: nothing a guest could open).
 */
export function shareUrl(created: ShareLinkCreated, appRoot: string | null): string | null {
	if (created.url) return created.url;
	if (!appRoot || appRoot.includes('/api/hassio_ingress/')) return null;
	return appRoot.replace(/\/+$/, '') + created.path;
}

/** Active links first (newest first), then the others (newest first). */
export function sortLinks(links: ShareLink[]): ShareLink[] {
	return [...links].sort(
		(a, b) => Number(b.status === 'active') - Number(a.status === 'active') || b.id - a.id
	);
}

/**
 * The admin notice after a restore: when it ran and how many active
 * links and passes it revoked. An unreadable time is shown as sent.
 */
export function restoreNotice(r: ShareLinkRestore): string {
	const at = new Date(r.at);
	return fmt(t.shareLinks.restoreNotice, {
		at: Number.isNaN(at.getTime())
			? r.at
			: at.toLocaleString(locale, { dateStyle: 'medium', timeStyle: 'short', timeZone: 'UTC' }) +
				' UTC',
		links: plural(r.share_links, t.shareLinks.restoreLinksOne, t.shareLinks.restoreLinksMany),
		passes: plural(
			r.technician_passes,
			t.shareLinks.restorePassesOne,
			t.shareLinks.restorePassesMany
		)
	});
}
