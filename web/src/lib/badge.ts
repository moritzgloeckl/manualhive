/** Device icons: a photo beats an emoji beats the monogram. */
import { api } from './api/index';

export type BadgeKind = 'photo' | 'emoji' | 'monogram';

export function badgeKind(opts: { photo?: string | null; emoji?: string | null }): BadgeKind {
	if (opts.photo) return 'photo';
	if (opts.emoji?.trim()) return 'emoji';
	return 'monogram';
}

/** The URL of a device's photo (versioned by its hash so caches refresh), or null. */
export function devicePhoto(d: { id: number; photo_sha256?: string | null } | null | undefined) {
	if (!d?.photo_sha256) return null;
	return api().devicePhotoUrl(d.id, d.photo_sha256);
}

/** The curated icon emojis offered in the device form. */
export const ICON_EMOJIS = [
	'☕',
	'🧺',
	'🍳',
	'❄️',
	'🔥',
	'🌡️',
	'📺',
	'🔌',
	'🚗',
	'🏍️',
	'🚲',
	'🔧',
	'🪚',
	'💡',
	'🧹',
	'🛁',
	'🚿',
	'🖨️',
	'💻',
	'📱',
	'🎮',
	'🎧',
	'🔊',
	'📷',
	'⌚',
	'🧊',
	'🍞',
	'🥤',
	'🧯',
	'🔒',
	'🪴',
	'🐾',
	'🧼',
	'🌀',
	'🔋',
	'🛜',
	'🏠',
	'🚪',
	'🪟',
	'🛏️',
	'🍷',
	'⚙️'
];

/** Mirrors the server check: 1–16 UTF-8 bytes, no ASCII, letters, digits or spaces. */
export function isIconEmoji(v: string): boolean {
	const s = v.trim();
	if (!s) return true;
	if (new TextEncoder().encode(s).length > 16) return false;
	return ![...s].some((c) => c.charCodeAt(0) < 128 || /[\p{L}\p{N}\s\p{Cc}]/u.test(c));
}
