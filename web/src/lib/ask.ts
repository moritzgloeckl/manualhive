/**
 * "Ask your manuals": the event stream of `POST /api/ask` and the
 * state of one answer as its events arrive.
 *
 * The server sends the best pages first (`pages`), then each answer sentence
 * that passed its post-check (`sentence`, with the pages it cites), then the
 * verdict (`done`). Closing the stream (aborting the fetch) stops the model.
 */
import { ApiError, CSRF_HEADER, spaceHeaders } from './api/client';
import { apiUrl } from './api/health';
import type { SearchHit } from './api/types';

export type AskMode = 'answer' | 'pages_only';
export type AskVerdict = 'answered' | 'refused' | 'pages_only' | 'error' | 'cancelled';

export type AskScope = { kind: 'everything' } | { kind: 'device' | 'location'; id: number };

export interface AskStatus {
	available: boolean;
	mode: AskMode;
	reason: string | null;
}

export interface AskInput {
	question: string;
	device_id?: number;
	location_id?: number;
	follow_up_of?: number;
}

export interface AskPage extends SearchHit {
	/** The number the answer cites it by. */
	n: number;
}

export interface AskCitation {
	n: number;
	document_id: number;
	page: number;
	/** Words of the page to highlight in the viewer. */
	passage: string | null;
}

export interface AskSentence {
	text: string;
	citations: AskCitation[];
}

export interface PagesEvent {
	answer_id: number;
	mode: AskMode;
	scope: AskScope;
	pages: AskPage[];
}

export interface DoneEvent {
	answer_id: number;
	verdict: AskVerdict;
	reason: string | null;
	removed: number;
	message: string | null;
}

export type AskEvent =
	| { event: 'pages'; data: PagesEvent }
	| { event: 'sentence'; data: AskSentence }
	| { event: 'done'; data: DoneEvent };

const NAMES = new Set(['pages', 'sentence', 'done']);

/**
 * An incremental parser of `text/event-stream`: feed it chunks as they come,
 * it returns the complete events (unknown events and comments are skipped).
 */
export class SseParser {
	private buffer = '';

	push(chunk: string): AskEvent[] {
		this.buffer += chunk.replace(/\r\n?/g, '\n');
		const out: AskEvent[] = [];
		let cut: number;
		while ((cut = this.buffer.indexOf('\n\n')) >= 0) {
			const block = this.buffer.slice(0, cut);
			this.buffer = this.buffer.slice(cut + 2);
			const e = parseBlock(block);
			if (e) out.push(e);
		}
		return out;
	}
}

function parseBlock(block: string): AskEvent | null {
	let name = 'message';
	const data: string[] = [];
	for (const line of block.split('\n')) {
		if (line.startsWith(':')) continue;
		const colon = line.indexOf(':');
		const field = colon < 0 ? line : line.slice(0, colon);
		let value = colon < 0 ? '' : line.slice(colon + 1);
		if (value.startsWith(' ')) value = value.slice(1);
		if (field === 'event') name = value;
		else if (field === 'data') data.push(value);
	}
	if (!NAMES.has(name) || !data.length) return null;
	try {
		const parsed: unknown = JSON.parse(data.join('\n'));
		return { event: name, data: parsed } as AskEvent;
	} catch {
		return null;
	}
}

/**
 * Asks and calls `onEvent` for each event until the stream ends. Throws an
 * `ApiError` when the server refuses the question (before any event).
 */
export async function ask(
	base: string,
	input: AskInput,
	onEvent: (e: AskEvent) => void,
	signal?: AbortSignal,
	fetcher: typeof fetch = (...args) => fetch(...args)
): Promise<void> {
	let res: Response;
	try {
		res = await fetcher(apiUrl(base, '/ask'), {
			method: 'POST',
			headers: {
				accept: 'text/event-stream',
				'content-type': 'application/json',
				[CSRF_HEADER]: '1',
				...spaceHeaders()
			},
			body: JSON.stringify(input),
			credentials: 'same-origin',
			signal
		});
	} catch (e) {
		if (e instanceof DOMException && e.name === 'AbortError') throw e;
		throw new ApiError(0, 'network', e instanceof Error ? e.message : String(e));
	}
	if (!res.ok || !res.body) {
		let code = 'http_error';
		let message = `HTTP ${res.status}`;
		try {
			const err = (await res.json()) as { error?: unknown; message?: unknown };
			if (typeof err.error === 'string') code = err.error;
			if (typeof err.message === 'string') message = err.message;
		} catch {
			// Not JSON: keep the status.
		}
		throw new ApiError(res.status, code, message);
	}
	const reader = res.body.getReader();
	const decoder = new TextDecoder();
	const parser = new SseParser();
	for (;;) {
		const { value, done } = await reader.read();
		if (done) break;
		for (const e of parser.push(decoder.decode(value, { stream: true }))) onEvent(e);
	}
	for (const e of parser.push(decoder.decode() + '\n\n')) onEvent(e);
}

/** The `done` reason of an answer dropped because a source changed type. */
export const SOURCES_CHANGED = 'sources_changed';

/** One question and its answer as shown. */
export interface AskTurn {
	question: string;
	answerId: number | null;
	mode: AskMode | null;
	pages: AskPage[];
	sentences: AskSentence[];
	done: DoneEvent | null;
	/** Set when the question failed or the stream broke. */
	error: string;
	rating: boolean | null;
}

export function newTurn(question: string): AskTurn {
	return {
		question,
		answerId: null,
		mode: null,
		pages: [],
		sentences: [],
		done: null,
		error: '',
		rating: null
	};
}

/** `turn` with `e` applied. */
export function applyEvent(turn: AskTurn, e: AskEvent): AskTurn {
	switch (e.event) {
		case 'pages':
			return {
				...turn,
				answerId: e.data.answer_id,
				mode: e.data.mode,
				pages: e.data.pages
			};
		case 'sentence':
			return { ...turn, sentences: [...turn.sentences, e.data] };
		case 'done':
			// A source became a receipt or warranty paper while the answer was
			// written: the server kept none of it, so none of it stays shown.
			return e.data.reason === SOURCES_CHANGED
				? { ...turn, answerId: e.data.answer_id, done: e.data, sentences: [] }
				: { ...turn, answerId: e.data.answer_id, done: e.data };
	}
}

/** What the answer area shows for a turn. */
export type TurnState =
	'waiting' | 'pages' | 'answering' | 'answered' | 'refused' | 'pages_only' | 'error' | 'cancelled';

export function turnState(turn: AskTurn, streaming: boolean): TurnState {
	if (turn.error) return 'error';
	if (!turn.done) {
		if (!streaming) return turn.mode ? 'cancelled' : 'waiting';
		if (turn.mode === null) return 'waiting';
		return turn.mode === 'answer' ? 'answering' : 'pages';
	}
	switch (turn.done.verdict) {
		case 'answered':
			return 'answered';
		case 'pages_only':
			return 'pages_only';
		case 'error':
			return 'error';
		case 'cancelled':
			return 'cancelled';
		default:
			return 'refused';
	}
}

/** The viewer search that highlights a citation's words (a phrase). */
export function citationSearch(c: AskCitation): string {
	const p = (c.passage ?? '').replace(/"/g, ' ').replace(/\s+/g, ' ').trim();
	return p ? `"${p}"` : '';
}

/** A sentence's words and its closing punctuation, so citations go before the full stop. */
export function sentenceParts(text: string): { body: string; end: string } {
	const m = /^(.*?)\s*([.!?…:;]+["'”’)]*)$/su.exec(text);
	return m ? { body: m[1], end: m[2] } : { body: text, end: '' };
}
