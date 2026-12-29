import { describe, expect, it } from 'vitest';
import { ApiError } from './api/client';
import {
	ask,
	applyEvent,
	citationSearch,
	newTurn,
	sentenceParts,
	SOURCES_CHANGED,
	SseParser,
	turnState,
	type AskEvent,
	type AskSentence,
	type DoneEvent,
	type PagesEvent
} from './ask';

const pages: PagesEvent = {
	answer_id: 7,
	mode: 'answer',
	scope: { kind: 'device', id: 3 },
	pages: [
		{
			n: 1,
			document: { id: 4, title: 'Washer manual' },
			devices: [],
			page: 2,
			lang: 'en',
			score: 1,
			snippet: { text: 'Error E24', highlights: [] },
			codes: [],
			source: 'text'
		}
	]
};
const sentence: AskSentence = {
	text: 'Error E24 means the pump is blocked.',
	citations: [{ n: 1, document_id: 4, page: 2, passage: 'the drain "pump" is blocked' }]
};
const done: DoneEvent = {
	answer_id: 7,
	verdict: 'answered',
	reason: null,
	removed: 1,
	message: null
};

function stream(events: [string, unknown][]): string {
	return events.map(([e, d]) => `event: ${e}\ndata: ${JSON.stringify(d)}\n\n`).join('');
}

describe('SSE parser', () => {
	it('returns events only once complete, across chunk boundaries', () => {
		const text = stream([
			['pages', pages],
			['sentence', sentence],
			['done', done]
		]);
		const p = new SseParser();
		const got: AskEvent[] = [];
		for (let i = 0; i < text.length; i += 7) got.push(...p.push(text.slice(i, i + 7)));
		expect(got.map((e) => e.event)).toEqual(['pages', 'sentence', 'done']);
		expect(got[1].data).toEqual(sentence);
	});

	it('skips keep-alive comments, unknown events and broken data; accepts CRLF', () => {
		const p = new SseParser();
		const got = p.push(
			': keep-alive\n\nevent: other\ndata: {}\n\nevent: done\ndata: {nope\n\n' +
				`event: done\r\ndata: ${JSON.stringify(done)}\r\n\r\n`
		);
		expect(got).toEqual([{ event: 'done', data: done }]);
	});
});

describe('ask', () => {
	it('posts with the CSRF header under the app base and streams the events', async () => {
		const seen: { url: string; init: RequestInit }[] = [];
		const body = stream([
			['pages', pages],
			['sentence', sentence],
			['done', done]
		]);
		const fetcher = ((url: string, init: RequestInit) => {
			seen.push({ url, init });
			return Promise.resolve(
				new Response(body, { headers: { 'content-type': 'text/event-stream' } })
			);
		}) as unknown as typeof fetch;
		const got: AskEvent[] = [];
		await ask(
			'/prefix/',
			{ question: 'E24?', device_id: 3 },
			(e) => got.push(e),
			undefined,
			fetcher
		);
		expect(seen[0].url).toBe('/prefix/api/ask');
		expect((seen[0].init.headers as Record<string, string>)['X-ManualHive-CSRF']).toBe('1');
		expect(JSON.parse(seen[0].init.body as string)).toEqual({ question: 'E24?', device_id: 3 });
		expect(got.map((e) => e.event)).toEqual(['pages', 'sentence', 'done']);
	});

	it('throws the server error before any event', async () => {
		const fetcher = (() =>
			Promise.resolve(
				new Response(JSON.stringify({ error: 'conflict', message: 'Ask is switched off' }), {
					status: 409
				})
			)) as unknown as typeof fetch;
		const err: unknown = await ask('/', { question: 'x' }, () => {}, undefined, fetcher).catch(
			(e: unknown) => e
		);
		expect(err).toBeInstanceOf(ApiError);
		expect((err as ApiError).status).toBe(409);
		expect((err as ApiError).message).toBe('Ask is switched off');
	});
});

describe('turn state', () => {
	it('goes from waiting to pages, answering and the verdict', () => {
		let turn = newTurn('E24?');
		expect(turnState(turn, true)).toBe('waiting');
		turn = applyEvent(turn, { event: 'pages', data: pages });
		expect(turnState(turn, true)).toBe('answering');
		expect(turn.answerId).toBe(7);
		turn = applyEvent(turn, { event: 'sentence', data: sentence });
		expect(turn.sentences).toHaveLength(1);
		turn = applyEvent(turn, { event: 'done', data: done });
		expect(turnState(turn, false)).toBe('answered');
	});

	it('shows refusals, pages-only answers and stops', () => {
		const t = applyEvent(newTurn('x'), {
			event: 'pages',
			data: { ...pages, mode: 'pages_only' }
		});
		expect(turnState(t, true)).toBe('pages');
		expect(turnState(t, false)).toBe('cancelled');
		const refused = applyEvent(t, {
			event: 'done',
			data: { ...done, verdict: 'refused', reason: 'low_retrieval' }
		});
		expect(turnState(refused, false)).toBe('refused');
		const only = applyEvent(t, {
			event: 'done',
			data: { ...done, verdict: 'pages_only', reason: 'small_model' }
		});
		expect(turnState(only, false)).toBe('pages_only');
		expect(turnState({ ...t, error: 'boom' }, false)).toBe('error');
	});

	it('drops the shown sentences when a source changed type while answering', () => {
		let turn = applyEvent(newTurn('E24?'), { event: 'pages', data: pages });
		turn = applyEvent(turn, { event: 'sentence', data: sentence });
		turn = applyEvent(turn, {
			event: 'done',
			data: { ...done, verdict: 'error', reason: SOURCES_CHANGED }
		});
		expect(turn.sentences).toHaveLength(0);
		expect(turnState(turn, false)).toBe('error');
	});
});

describe('citationSearch', () => {
	it('highlights the cited words as one phrase', () => {
		expect(citationSearch(sentence.citations[0])).toBe('"the drain pump is blocked"');
		expect(citationSearch({ n: 1, document_id: 1, page: 1, passage: null })).toBe('');
	});
});

describe('sentenceParts', () => {
	it('splits off the closing punctuation', () => {
		expect(sentenceParts('Clean the filter.')).toEqual({ body: 'Clean the filter', end: '.' });
		expect(sentenceParts('Is it E24?!')).toEqual({ body: 'Is it E24', end: '?!' });
		expect(sentenceParts('No stop')).toEqual({ body: 'No stop', end: '' });
	});
});
