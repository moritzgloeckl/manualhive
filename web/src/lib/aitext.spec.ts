import { describe, expect, it } from 'vitest';
import {
	aiOriginLabel,
	contentChanged,
	listDiff,
	outlineChanged,
	outlineLines,
	parseKeywords,
	parseQuestions,
	approvalPick,
	awaitsApproval,
	figureChanged,
	figureProposals,
	hasRisky,
	legendLines,
	parseLegend,
	proposalPick,
	reviewOrder,
	reviewProposals,
	wordDiff
} from './aitext';
import type { AiDocumentText, AiFigure, AiPageContent, AiPageText } from './api/types';

describe('aiOriginLabel', () => {
	it('names the AI text and the page', () => {
		expect(aiOriginLabel({ page: 34, ai: { kind: 'summary', lang: 'en' } })).toBe(
			'Found in the AI summary of p. 34'
		);
		expect(aiOriginLabel({ page: 2, ai: { kind: 'question', lang: 'de' } })).toBe(
			'Found in an AI question about p. 2'
		);
		// Found by meaning in the page's AI text as a whole.
		expect(aiOriginLabel({ page: 5, ai: { kind: 'text', lang: '' } })).toBe(
			'Found in the AI text of p. 5'
		);
	});

	it('names pictures and photos', () => {
		expect(
			aiOriginLabel({
				page: 2,
				ai: { kind: 'figure', lang: 'en', figure: { id: 1, x: 0, y: 0, w: 1, h: 1 } }
			})
		).toBe('Found in the AI description of a picture on p. 2');
		expect(aiOriginLabel({ page: 1, ai: { kind: 'photo', lang: 'en' } })).toBe(
			'Found in the AI description of this photo'
		);
	});

	it('is null for a hit in the page text', () => {
		expect(aiOriginLabel({ page: 3, ai: null })).toBeNull();
		expect(aiOriginLabel({ page: 3 })).toBeNull();
	});
});

describe('wordDiff', () => {
	it('marks removed and added words', () => {
		expect(wordDiff('How to descale the machine.', 'How to descale the machine again.')).toEqual([
			{ kind: 'same', text: 'How to descale the' },
			{ kind: 'removed', text: 'machine.' },
			{ kind: 'added', text: 'machine again.' }
		]);
	});

	it('handles empty sides', () => {
		expect(wordDiff('', 'new text')).toEqual([{ kind: 'added', text: 'new text' }]);
		expect(wordDiff('old', '')).toEqual([{ kind: 'removed', text: 'old' }]);
		expect(wordDiff('', '')).toEqual([]);
	});

	it('keeps identical text as one part', () => {
		expect(wordDiff('a b  c', 'a b c')).toEqual([{ kind: 'same', text: 'a b c' }]);
	});
});

describe('listDiff and contentChanged', () => {
	it('compares lists without case', () => {
		expect(listDiff(['Descaling', 'E24'], ['descaling', 'Filter'])).toEqual({
			removed: ['E24'],
			added: ['Filter']
		});
	});

	it('tells whether a proposal changes anything', () => {
		const now = { summary: 'A.', keywords: ['x'], questions: ['Q?'] };
		expect(contentChanged(now, { ...now, keywords: ['X'] })).toBe(false);
		expect(contentChanged(now, { ...now, summary: 'B.' })).toBe(true);
		expect(contentChanged(now, { ...now, questions: [] })).toBe(true);
	});
});

describe('editing helpers', () => {
	it('parses keywords and questions', () => {
		expect(parseKeywords(' descaling, E24 ,,descaling\nfilter ')).toEqual([
			'descaling',
			'E24',
			'filter'
		]);
		expect(parseQuestions('How?\n\n  Why   now? \nhow?')).toEqual(['How?', 'Why now?']);
	});

	it('writes outline ranges', () => {
		expect(
			outlineLines([
				{ title: 'Setup', from: 1, to: 3 },
				{ title: 'Codes', from: 4, to: 4 }
			])
		).toEqual(['Setup (pp. 1–3)', 'Codes (p. 4)']);
	});
});

function pageRow(id: number, now: AiPageContent, next: AiPageContent | null, at = 100): AiPageText {
	return {
		id,
		page_id: id,
		document_id: 1,
		page_no: id,
		lang: 'en',
		...now,
		status: 'approved',
		model: '1/a',
		prompt_version: 1,
		generated_at: 1,
		dropped: 0,
		edited_by: null,
		edited_at: null,
		proposal: next && {
			model: '1/b',
			prompt_version: 1,
			generated_at: at,
			dropped: 0,
			content: next
		}
	};
}

function outlineRow(id: number, title: string, next: string | null, at = 100): AiDocumentText {
	return {
		id,
		document_id: 1,
		lang: 'en',
		outline: [{ title, from: 1, to: 2 }],
		status: 'draft',
		model: '1/a',
		prompt_version: 1,
		generated_at: 1,
		dropped: 0,
		edited_by: null,
		edited_at: null,
		proposal:
			next === null
				? null
				: {
						model: '1/b',
						prompt_version: 1,
						generated_at: at,
						dropped: 0,
						content: { outline: [{ title: next, from: 1, to: 2 }] }
					}
	};
}

describe('review proposals', () => {
	const a = { summary: 'A.', keywords: ['x'], questions: ['Q?'] };
	const b = { summary: 'B.', keywords: ['x'], questions: ['Q?'] };

	it('tells changed proposals from the ones that change nothing', () => {
		const pages = [pageRow(1, a, b), pageRow(2, a, a), pageRow(3, a, null)];
		const outlines = [outlineRow(7, 'Setup', 'Setup'), outlineRow(8, 'Setup', 'Install')];
		const r = reviewProposals(pages, outlines);
		expect(r.pages.map((p) => p.id)).toEqual([1]);
		expect(r.untouchedPages.map((p) => p.id)).toEqual([2]);
		expect(r.outlines.map((o) => o.id)).toEqual([8]);
		expect(r.untouchedOutlines.map((o) => o.id)).toEqual([7]);
		expect(outlineChanged([{ title: 'S', from: 1, to: 2 }], [{ title: 'S', from: 1, to: 3 }])).toBe(
			true
		);
	});

	it('names exactly the proposals shown, each with when it was generated', () => {
		const shown = reviewProposals(
			[pageRow(1, a, b, 100), pageRow(2, a, a, 120), pageRow(3, a, b, 140)],
			[outlineRow(8, 'Setup', 'Install', 130)]
		);
		// Accept all: the changed ones only; the approved row 2 is not named.
		expect(proposalPick(shown.pages, shown.outlines)).toEqual({
			page_texts: [
				{ id: 1, generated_at: 100 },
				{ id: 3, generated_at: 140 }
			],
			document_texts: [{ id: 8, generated_at: 130 }],
			figures: []
		});
		expect(proposalPick([pageRow(4, a, null)], [])).toEqual({
			page_texts: [],
			document_texts: [],
			figures: []
		});
	});
});

describe('figures', () => {
	const fig = (
		id: number,
		description: string,
		next: string | null,
		legend = [{ symbol: 'snowflake', meaning: 'Super freeze' }]
	): AiFigure => ({
		id,
		page_id: 1,
		document_id: 1,
		page_no: 2,
		ord: id,
		kind: 'image',
		box: { x0: 0.1, y0: 0.2, x1: 0.4, y1: 0.25 },
		ocr_text: '',
		lang: 'en',
		description,
		labels: [],
		legend,
		status: 'draft',
		model: '1/vision',
		prompt_version: 1,
		generated_at: 10,
		dropped: 0,
		failed: false,
		edited_by: null,
		edited_at: null,
		printed: [],
		risky: null,
		proposal:
			next === null
				? null
				: {
						model: '1/vision-b',
						prompt_version: 1,
						generated_at: 20 + id,
						dropped: 0,
						content: { lang: 'en', description: next, labels: [], legend }
					}
	});

	it('parses and prints legends as "symbol: meaning" lines', () => {
		const legend = parseLegend('snowflake: Super freeze\n\n leaf :  Eco  mode \nno colon\n: x');
		expect(legend).toEqual([
			{ symbol: 'snowflake', meaning: 'Super freeze' },
			{ symbol: 'leaf', meaning: 'Eco mode' }
		]);
		expect(legendLines(legend)).toEqual(['snowflake: Super freeze', 'leaf: Eco mode']);
	});

	it('splits proposals into changes and the rest, and names them', () => {
		const figures = [
			fig(1, 'A snowflake.', 'A snowflake icon.'),
			fig(2, 'A leaf.', 'A leaf.'),
			fig(3, 'x', null)
		];
		const r = figureProposals(figures);
		expect(r.changed.map((f) => f.id)).toEqual([1]);
		expect(r.untouched.map((f) => f.id)).toEqual([2]);
		expect(figureChanged(figures[1], { ...figures[1], legend: [] })).toBe(true);
		expect(proposalPick([], [], r.changed).figures).toEqual([{ id: 1, generated_at: 21 }]);
	});

	it('puts unreviewed figures first, those to check carefully first of all', () => {
		const risky = {
			description: 'Press START.',
			labels: [],
			legend: [{ symbol: 'hand', meaning: 'Do not open the door' }]
		};
		const approved = { ...fig(1, 'A.', null), status: 'approved' as const };
		const plain = fig(2, 'B.', null);
		const careful = { ...fig(3, 'C.', null), risky };
		const waiting = { ...fig(4, '', null), model: null, generated_at: null };
		const hidden = { ...fig(5, 'E.', null), status: 'hidden' as const, risky };
		expect(hasRisky(careful)).toBe(true);
		expect(hasRisky(plain)).toBe(false);
		expect(hasRisky({ risky: { description: ' ', labels: [], legend: [] } })).toBe(false);
		expect(awaitsApproval(plain)).toBe(true);
		expect(awaitsApproval(approved)).toBe(false);
		expect(awaitsApproval(waiting)).toBe(false);
		const all = [approved, plain, careful, waiting, hidden];
		expect(reviewOrder(all).map((f) => f.id)).toEqual([3, 2, 1, 4, 5]);
		// Approve all: exactly the unreviewed ones, as shown.
		expect(approvalPick(all)).toEqual([
			{ id: 2, generated_at: 10 },
			{ id: 3, generated_at: 10 }
		]);
	});
});
