// Helpers for AI-written page text: the search label of a hit found
// in AI text and the review page's diffs. Pure functions, unit-tested.

import type {
	AiDocumentText,
	AiFigure,
	AiFigureContent,
	AiLegendEntry,
	AiOutlineSection,
	AiPageContent,
	AiPageText,
	SearchHit,
	ShownProposal
} from './api/types';
import { fmt, t } from './i18n';

/** "Found in the AI summary of p. 34" for a hit found in AI text, else null. */
export function aiOriginLabel(hit: Pick<SearchHit, 'ai' | 'page'>): string | null {
	if (!hit.ai) return null;
	const template = t.search.aiMatch[hit.ai.kind] ?? t.search.aiMatch.summary;
	return fmt(template, { page: hit.page });
}

export interface DiffPart {
	kind: 'same' | 'added' | 'removed';
	text: string;
}

/** Word-level diff of `before` → `after` (longest common subsequence). */
export function wordDiff(before: string, after: string): DiffPart[] {
	const a = before.split(/\s+/).filter(Boolean);
	const b = after.split(/\s+/).filter(Boolean);
	// lcs[i][j]: common words of a[i..] and b[j..].
	const lcs: number[][] = Array.from({ length: a.length + 1 }, () =>
		new Array<number>(b.length + 1).fill(0)
	);
	for (let i = a.length - 1; i >= 0; i--) {
		for (let j = b.length - 1; j >= 0; j--) {
			lcs[i][j] = a[i] === b[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
		}
	}
	const out: DiffPart[] = [];
	const push = (kind: DiffPart['kind'], word: string) => {
		const last = out[out.length - 1];
		if (last && last.kind === kind) last.text += ' ' + word;
		else out.push({ kind, text: word });
	};
	let i = 0;
	let j = 0;
	while (i < a.length && j < b.length) {
		if (a[i] === b[j]) {
			push('same', a[i]);
			i++;
			j++;
		} else if (lcs[i + 1][j] >= lcs[i][j + 1]) {
			push('removed', a[i++]);
		} else {
			push('added', b[j++]);
		}
	}
	while (i < a.length) push('removed', a[i++]);
	while (j < b.length) push('added', b[j++]);
	return out;
}

/** Items only in `before` and only in `after` (case-insensitive). */
export function listDiff(
	before: readonly string[],
	after: readonly string[]
): { removed: string[]; added: string[] } {
	const key = (s: string) => s.trim().toLowerCase();
	const a = new Set(before.map(key));
	const b = new Set(after.map(key));
	return {
		removed: before.filter((s) => !b.has(key(s))),
		added: after.filter((s) => !a.has(key(s)))
	};
}

/** Whether a page's proposal changes anything. */
export function contentChanged(now: AiPageContent, next: AiPageContent): boolean {
	const k = listDiff(now.keywords, next.keywords);
	const q = listDiff(now.questions, next.questions);
	return (
		now.summary.trim() !== next.summary.trim() ||
		k.added.length + k.removed.length + q.added.length + q.removed.length > 0
	);
}

/** Whether an outline's proposal changes anything. */
export function outlineChanged(
	now: readonly AiOutlineSection[],
	next: readonly AiOutlineSection[]
): boolean {
	return (
		now.length !== next.length ||
		now.some(
			(s, i) =>
				s.title.trim() !== next[i].title.trim() || s.from !== next[i].from || s.to !== next[i].to
		)
	);
}

/** A review's proposals: those shown as changes and those that change nothing. */
export function reviewProposals(
	pages: readonly AiPageText[],
	outlines: readonly AiDocumentText[]
): {
	pages: AiPageText[];
	outlines: AiDocumentText[];
	untouchedPages: AiPageText[];
	untouchedOutlines: AiDocumentText[];
} {
	const withPage = pages.filter((p) => p.proposal);
	const withOutline = outlines.filter((o) => o.proposal);
	const pageChanged = (p: AiPageText) => contentChanged(p, p.proposal!.content);
	const outlineDiffers = (o: AiDocumentText) =>
		outlineChanged(o.outline, o.proposal!.content.outline);
	return {
		pages: withPage.filter(pageChanged),
		outlines: withOutline.filter(outlineDiffers),
		untouchedPages: withPage.filter((p) => !pageChanged(p)),
		untouchedOutlines: withOutline.filter((o) => !outlineDiffers(o))
	};
}

/**
 * The request body that resolves exactly these proposals, as shown: each
 * names its row and when it was generated, so a newer proposal for the
 * same row (any other `generated_at`) is left alone.
 */
export interface ProposalPick {
	page_texts: ShownProposal[];
	document_texts: ShownProposal[];
	figures: ShownProposal[];
}

/**
 * Names the proposals of `pages`, `outlines` and `figures` (rows without
 * one are left out), so the server resolves only what the reviewer saw.
 */
export function proposalPick(
	pages: readonly AiPageText[],
	outlines: readonly AiDocumentText[],
	figures: readonly AiFigure[] = []
): ProposalPick {
	const shown = (r: AiPageText | AiDocumentText | AiFigure): ShownProposal[] =>
		r.proposal ? [{ id: r.id, generated_at: r.proposal.generated_at }] : [];
	return {
		page_texts: pages.flatMap(shown),
		document_texts: outlines.flatMap(shown),
		figures: figures.flatMap(shown)
	};
}

/** "snowflake: Super freeze", one per legend entry. */
export function legendLines(legend: readonly AiLegendEntry[]): string[] {
	return legend.map((e) => `${e.symbol}: ${e.meaning}`);
}

/** Legend entries typed one per line as "symbol: meaning" (lines without a colon are left out). */
export function parseLegend(text: string): AiLegendEntry[] {
	const out: AiLegendEntry[] = [];
	for (const line of text.split('\n')) {
		const i = line.indexOf(':');
		if (i < 0) continue;
		const symbol = line.slice(0, i).replace(/\s+/g, ' ').trim();
		const meaning = line
			.slice(i + 1)
			.replace(/\s+/g, ' ')
			.trim();
		if (symbol && meaning && !out.some((e) => e.symbol === symbol && e.meaning === meaning))
			out.push({ symbol, meaning });
	}
	return out;
}

/** Whether a figure's proposal changes anything. */
export function figureChanged(now: AiFigureContent, next: AiFigureContent): boolean {
	const l = listDiff(now.labels, next.labels);
	const g = listDiff(legendLines(now.legend), legendLines(next.legend));
	return (
		now.description.trim() !== next.description.trim() ||
		l.added.length + l.removed.length + g.added.length + g.removed.length > 0
	);
}

/** Whether the classifier marked items of a figure to check carefully. */
export function hasRisky(f: Pick<AiFigure, 'risky'>): boolean {
	const r = f.risky;
	return !!r && (r.description.trim() !== '' || r.labels.length > 0 || r.legend.length > 0);
}

/** A described figure readers cannot see yet: AI text nobody approved. */
export function awaitsApproval(f: Pick<AiFigure, 'model' | 'status'>): boolean {
	return !!f.model && f.status === 'draft';
}

/**
 * The review queue's order: figures awaiting approval first, those
 * with items to check carefully before the rest; otherwise page order.
 */
export function reviewOrder(figures: readonly AiFigure[]): AiFigure[] {
	const rank = (f: AiFigure) => (awaitsApproval(f) ? (hasRisky(f) ? 0 : 1) : 2);
	return figures
		.map((f, i) => ({ f, i }))
		.sort((a, b) => rank(a.f) - rank(b.f) || a.i - b.i)
		.map((x) => x.f);
}

/** The figures "Approve all for this manual" approves, as shown. */
export function approvalPick(figures: readonly AiFigure[]): ShownProposal[] {
	return figures
		.filter((f) => awaitsApproval(f) && f.generated_at !== null)
		.map((f) => ({ id: f.id, generated_at: f.generated_at! }));
}

/** Figures with a proposal: those that change something, and the rest. */
export function figureProposals(figures: readonly AiFigure[]): {
	changed: AiFigure[];
	untouched: AiFigure[];
} {
	const withProposal = figures.filter((f) => f.proposal);
	const differs = (f: AiFigure) => figureChanged(f, f.proposal!.content);
	return {
		changed: withProposal.filter(differs),
		untouched: withProposal.filter((f) => !differs(f))
	};
}

/** One line per section: "Title (pp. 3–5)". */
export function outlineLines(outline: readonly AiOutlineSection[]): string[] {
	return outline.map((s) =>
		s.from === s.to
			? `${s.title} (${fmt(t.aiText.outlineRangeOne, { from: s.from })})`
			: `${s.title} (${fmt(t.aiText.outlineRange, { from: s.from, to: s.to })})`
	);
}

/** Keywords typed as "a, b, c" (or one per line), trimmed, without repeats. */
export function parseKeywords(text: string): string[] {
	return unique(text.split(/[,\n]/));
}

/** Questions typed one per line, trimmed, without repeats. */
export function parseQuestions(text: string): string[] {
	return unique(text.split('\n'));
}

function unique(items: string[]): string[] {
	const out: string[] = [];
	for (const raw of items) {
		const v = raw.replace(/\s+/g, ' ').trim();
		if (v && !out.some((o) => o.toLowerCase() === v.toLowerCase())) out.push(v);
	}
	return out;
}
