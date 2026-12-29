/**
 * Nameplate photos → devices: pure helpers for the review screen
 * (selection limits, upload batches, which facts to show).
 */
import type { AiField, AiImportView, DraftFields, NameplateDraft } from './api/types';

/** Most photos chosen at once (the server also takes at most 50 per request). */
export const MAX_PHOTOS = 50;
/** Photos per upload request: small requests keep phones responsive and show progress. */
export const BATCH_SIZE = 5;
/** How often the review list is refreshed while photos are being read (ms). */
export const POLL_MS = 2000;

/** Splits `items` into consecutive groups of at most `size`. */
export function batches<T>(items: readonly T[], size = BATCH_SIZE): T[][] {
	const n = Math.max(1, Math.floor(size));
	const out: T[][] = [];
	for (let i = 0; i < items.length; i += n) out.push(items.slice(i, i + n));
	return out;
}

/** The first `max` files of a selection, and how many were left out. */
export function limitSelection<T>(files: readonly T[], max = MAX_PHOTOS) {
	return { take: files.slice(0, max), dropped: Math.max(0, files.length - max) };
}

/** Whether any draft is still waiting for OCR. */
export function anyPending(drafts: readonly NameplateDraft[]): boolean {
	return drafts.some((d) => d.status === 'pending');
}

/** The editable fields of a draft. */
/** Draft fields as form strings. */
export type FieldForm = { [K in keyof DraftFields]-?: string };

export function fieldsOf(d: NameplateDraft): FieldForm {
	return {
		name: d.name ?? '',
		brand: d.brand ?? '',
		model: d.model ?? '',
		serial: d.serial ?? '',
		production_date: d.production_date ?? '',
		device_type: d.device_type ?? ''
	};
}

/** Trimmed fields, empty ones as null. */
export function cleanFields(f: DraftFields): DraftFields {
	const c = (v: string | null | undefined) => (v && v.trim() ? v.trim() : null);
	return {
		name: c(f.name),
		brand: c(f.brand),
		model: c(f.model),
		serial: c(f.serial),
		production_date: c(f.production_date),
		device_type: c(f.device_type)
	};
}

/** Whether a draft has anything to make a device from. */
export function hasFacts(d: DraftFields): boolean {
	const f = cleanFields(d);
	return !!(f.name || f.brand || f.model || f.serial || f.device_type);
}

/** Merges server drafts into the list shown, keeping local order and drafts being edited. */
export function mergeDrafts(
	shown: readonly NameplateDraft[],
	fresh: readonly NameplateDraft[],
	keep: ReadonlySet<number> = new Set()
): NameplateDraft[] {
	const byId = new Map(fresh.map((d) => [d.id, d]));
	const out: NameplateDraft[] = [];
	for (const d of shown) {
		const f = byId.get(d.id);
		if (!f) continue; // filed or discarded elsewhere
		out.push(keep.has(d.id) ? { ...f, ...pickFields(d) } : f);
		byId.delete(d.id);
	}
	for (const d of fresh) if (byId.has(d.id)) out.push(d);
	return out;
}

function pickFields(d: NameplateDraft) {
	const { name, brand, model, serial, production_date, device_type } = d;
	return { name, brand, model, serial, production_date, device_type };
}

/**
 * The form with the AI's readings filled in where it is empty and
 * the AI offers a fill: values the rules found, numbers the AI could not
 * show in the text (`unverified`) and fields the user typed stay as they are.
 */
export function withAiFills(form: FieldForm, ai: AiImportView | null | undefined): FieldForm {
	if (!ai) return form;
	const out = { ...form };
	const take = (key: 'brand' | 'model' | 'serial' | 'device_type', f: AiField | null) => {
		if (f && f.status === 'fill' && !out[key].trim()) out[key] = f.value;
	};
	take('brand', ai.brand);
	take('model', ai.model);
	take('serial', ai.serial);
	take('device_type', ai.device_type);
	return out;
}
