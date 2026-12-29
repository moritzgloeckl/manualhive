import type { Document } from './api/types';
import { locale } from './i18n';

/** Warranty days at or below which it counts as ending soon. */
export const WARRANTY_SOON_DAYS = 60;

export interface Warranty {
	state: 'active' | 'expiring' | 'expired';
	/** The end date, formatted in the UI locale. */
	date: string;
	/** Whole days left (negative once expired). */
	days: number;
	/** Whole months left (0 when less than one). */
	months: number;
	/** Share of the warranty period still left, 0..1 (for the bar). */
	left: number;
}

const DAY = 86_400_000;

/** A `YYYY-MM-DD` date as UTC midnight, or null. */
export function parseDay(s: string | null | undefined): number | null {
	const m = /^(\d{4})-(\d{2})-(\d{2})/.exec(s ?? '');
	if (!m) return null;
	return Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3]));
}

/** "Mar 14, 2027" (in the UI locale) for a `YYYY-MM-DD` date (the text itself when not a date). */
export function formatDay(s: string): string {
	const t = parseDay(s);
	if (t === null) return s;
	return new Date(t).toLocaleDateString(locale, {
		day: 'numeric',
		month: 'short',
		year: 'numeric',
		timeZone: 'UTC'
	});
}

/**
 * The warranty state on `today`: active, expiring (within 60 days) or
 * expired. Without a purchase date the bar assumes a two-year warranty.
 */
export function warranty(
	end: string | null,
	purchase: string | null,
	today: Date = new Date()
): Warranty | null {
	const e = parseDay(end);
	if (e === null) return null;
	const now = Date.UTC(today.getFullYear(), today.getMonth(), today.getDate());
	const days = Math.round((e - now) / DAY);
	const p = parseDay(purchase);
	const total = p !== null && p < e ? e - p : 730 * DAY;
	return {
		state: days < 0 ? 'expired' : days <= WARRANTY_SOON_DAYS ? 'expiring' : 'active',
		date: formatDay(end!),
		days,
		months: days > 0 ? Math.floor(days / 30.44) : 0,
		left: Math.max(0, Math.min(1, (e - now) / total))
	};
}

/** When a consumable is next due: its date and the whole days until then. */
export interface Due {
	/** `YYYY-MM-DD` */
	day: string;
	/** Negative once overdue. */
	days: number;
}

/**
 * The next replacement of a consumable replaced on `last` every
 * `intervalDays` (null without both).
 */
export function nextDue(
	last: string | null,
	intervalDays: number | null,
	today: Date = new Date()
): Due | null {
	const l = parseDay(last);
	if (l === null || !intervalDays || intervalDays < 1) return null;
	const due = l + intervalDays * DAY;
	const now = Date.UTC(today.getFullYear(), today.getMonth(), today.getDate());
	return { day: new Date(due).toISOString().slice(0, 10), days: Math.round((due - now) / DAY) };
}

/** Today as `YYYY-MM-DD` in local time. */
export function isoToday(today: Date = new Date()): string {
	const p = (n: number) => String(n).padStart(2, '0');
	return `${today.getFullYear()}-${p(today.getMonth() + 1)}-${p(today.getDate())}`;
}

/**
 * Cents from a typed amount ("12,90", "12.9", "1290"): null when empty or
 * not a non-negative amount with at most two decimals.
 */
export function parseAmount(text: string): number | null {
	const s = text.trim().replace(',', '.');
	if (!/^\d+(\.\d{1,2})?$/.test(s)) return null;
	return Math.round(Number(s) * 100);
}

/** "€649.00" from cents and an ISO currency (plain number without one). */
export function formatPrice(cents: number | null, currency: string | null): string | null {
	if (cents === null) return null;
	const amount = cents / 100;
	if (currency && /^[A-Za-z]{3}$/.test(currency)) {
		try {
			return new Intl.NumberFormat(locale, {
				style: 'currency',
				currency: currency.toUpperCase()
			}).format(amount);
		} catch {
			// Unknown currency code: fall through.
		}
	}
	return new Intl.NumberFormat(locale, { minimumFractionDigits: 2 }).format(amount);
}

/** Custom fields with a value worth showing, as text. */
export function customFields(fields: Record<string, unknown>): [string, string][] {
	return Object.entries(fields)
		.filter(([k]) => k.trim())
		.map(([k, v]): [string, string] => [k, fieldText(v)])
		.filter(([, v]) => v.trim() !== '');
}

function fieldText(v: unknown): string {
	if (v === null || v === undefined) return '';
	if (typeof v === 'string') return v;
	if (typeof v === 'number' || typeof v === 'boolean') return `${v}`;
	return JSON.stringify(v) ?? '';
}

/** The document "Open manual" opens: a ready manual first, else any ready document. */
export function mainDocument(docs: Document[]): Document | null {
	// Web links open elsewhere: the main manual is a stored file.
	const ready = docs.filter((d) => d.status === 'ready' && d.kind !== 'link');
	return ready.find((d) => d.doc_type === 'manual') ?? ready[0] ?? null;
}

/** The warranty chip on device cards: only when it ends soon or has expired. */
export interface WarrantyChip {
	state: 'expiring' | 'expired';
	/** Whole days left (0: ends today; negative once expired). */
	days: number;
}

/** The card chip for a device's warranty (null while active or unknown). */
export function warrantyChip(
	d: { warranty_end: string | null; warranty_start?: string | null; purchase_date: string | null },
	today: Date = new Date()
): WarrantyChip | null {
	const w = warranty(d.warranty_end, d.warranty_start ?? d.purchase_date, today);
	if (!w || w.state === 'active') return null;
	return { state: w.state, days: w.days };
}

/** Whole days from `today` (local date) to a `YYYY-MM-DD` day (negative: past). */
export function daysUntil(day: string, today: Date = new Date()): number | null {
	const d = parseDay(day);
	if (d === null) return null;
	const now = Date.UTC(today.getFullYear(), today.getMonth(), today.getDate());
	return Math.round((d - now) / DAY);
}
