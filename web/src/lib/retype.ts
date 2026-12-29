// The "AI text will be deleted" warning: AI never reads
// receipts or warranty papers, so retyping a document to one (in the edit
// dialog, or filing an Inbox document as one) deletes its AI text for good,
// approved and edited text too. The warning shows from the moment such a
// type is chosen until a lookup says the document has no AI text: no gap
// while the lookup runs, and a failed lookup keeps it. Pure functions,
// unit-tested.

import type { DocumentAi } from './api/types';

/** Document types AI never reads. */
export const NEVER_READ_TYPES: readonly string[] = ['receipt', 'warranty'];

/** Whether changing the type `from` → `to` makes the document one AI never reads. */
export function becomesNeverRead(from: string | null | undefined, to: string): boolean {
	return NEVER_READ_TYPES.includes(to) && !NEVER_READ_TYPES.includes(from ?? '');
}

/** Whether the document has AI text that a retype would delete. */
export function hasAiText(d: Pick<DocumentAi, 'pages' | 'outlines' | 'figures'>): boolean {
	return d.pages.length > 0 || d.outlines.length > 0 || d.figures.some((f) => f.model !== null);
}

/**
 * Whether to show the warning. `aiText` is what the lookup found: `null`
 * while it is not known (not looked up yet, still running or failed), so
 * the warning shows by default.
 */
export function warnAiTextLost(
	from: string | null | undefined,
	to: string,
	aiText: boolean | null
): boolean {
	return becomesNeverRead(from, to) && aiText !== false;
}

/** Looks up whether the document has AI text: `null` when the lookup fails. */
export async function lookupAiText(
	fetch: () => Promise<Pick<DocumentAi, 'pages' | 'outlines' | 'figures'>>
): Promise<boolean | null> {
	try {
		return hasAiText(await fetch());
	} catch {
		return null;
	}
}

/**
 * Whether filing a document `from` → `to` with one click may go ahead:
 * when it would become a receipt or warranty paper, the AI
 * text lookup runs first and, unless it finds none, the user must confirm
 * that the AI text is deleted. Other types go ahead without a lookup.
 */
export async function confirmRetype(
	from: string | null | undefined,
	to: string,
	lookup: () => Promise<boolean | null>,
	confirm: () => Promise<boolean>
): Promise<boolean> {
	if (!becomesNeverRead(from, to)) return true;
	if ((await lookup()) === false) return true;
	return confirm();
}

/** A busy flag a component owns (`$state`), read and set through accessors. */
export interface BusyFlag {
	get(): boolean;
	set(v: boolean): void;
}

/**
 * One-click filing with its confirmation: the flag is set
 * before the AI-text lookup and the question, so a second click while
 * either is pending does nothing; cancelling clears it again. `run` (the
 * accept call) keeps the flag until it is done. Returns whether `run` ran.
 */
export async function guardedAccept(
	busy: BusyFlag,
	confirm: () => Promise<boolean>,
	run: () => Promise<void>
): Promise<boolean> {
	if (busy.get()) return false;
	busy.set(true);
	let ok = false;
	try {
		ok = await confirm();
	} finally {
		if (!ok) busy.set(false);
	}
	if (!ok) return false;
	try {
		await run();
	} finally {
		busy.set(false);
	}
	return true;
}
