/** Backoff settings: the first wait, its growth per unchanged poll, the cap. */
export interface Backoff {
	initial: number;
	factor: number;
	max: number;
}

export const DEFAULT_BACKOFF: Backoff = { initial: 800, factor: 1.6, max: 10_000 };

/** The wait after `prev` (ms): grows by `factor` up to `max`. */
export function nextDelay(prev: number, b: Backoff = DEFAULT_BACKOFF): number {
	return Math.min(b.max, Math.max(b.initial, Math.round(prev * b.factor)));
}

export interface PollOptions<T> {
	/** One status request. */
	fetch: (signal: AbortSignal) => Promise<T>;
	/** True when polling can stop (e.g. processing finished). */
	done: (value: T) => boolean;
	onUpdate: (value: T) => void;
	/**
	 * Whether `next` shows progress over `prev`; progress resets the wait to
	 * `initial`, so a busy document is followed closely and an idle one is
	 * asked less and less often.
	 */
	changed?: (prev: T, next: T) => boolean;
	signal?: AbortSignal;
	backoff?: Backoff;
	/** Consecutive failed requests tolerated before giving up (default 5). */
	maxErrors?: number;
	/** Waits `ms` (or rejects when aborted). Replaceable in tests. */
	sleep?: (ms: number, signal: AbortSignal) => Promise<void>;
}

export function sleep(ms: number, signal: AbortSignal): Promise<void> {
	return new Promise((resolve, reject) => {
		if (signal.aborted) {
			reject(new DOMException('aborted', 'AbortError'));
			return;
		}
		const timer = setTimeout(() => {
			signal.removeEventListener('abort', onAbort);
			resolve();
		}, ms);
		const onAbort = () => {
			clearTimeout(timer);
			reject(new DOMException('aborted', 'AbortError'));
		};
		signal.addEventListener('abort', onAbort, { once: true });
	});
}

/**
 * Polls until `done` holds (resolves with the last value), with backoff.
 * Failed requests are retried with backoff up to `maxErrors` in a row, then
 * the last error is thrown. Aborting rejects with an `AbortError`.
 */
export async function poll<T>(opts: PollOptions<T>): Promise<T> {
	const signal = opts.signal ?? new AbortController().signal;
	const backoff = opts.backoff ?? DEFAULT_BACKOFF;
	const wait = opts.sleep ?? sleep;
	const maxErrors = opts.maxErrors ?? 5;
	let delay = backoff.initial;
	let prev: T | undefined;
	let errors = 0;
	for (;;) {
		if (signal.aborted) throw new DOMException('aborted', 'AbortError');
		let value: T;
		try {
			value = await opts.fetch(signal);
		} catch (e) {
			if (signal.aborted || (e instanceof DOMException && e.name === 'AbortError')) throw e;
			errors++;
			if (errors >= maxErrors) throw e;
			await wait(delay, signal);
			delay = nextDelay(delay, backoff);
			continue;
		}
		errors = 0;
		opts.onUpdate(value);
		if (opts.done(value)) return value;
		const progressed = prev === undefined || (opts.changed ? opts.changed(prev, value) : false);
		delay = progressed ? backoff.initial : nextDelay(delay, backoff);
		prev = value;
		await wait(delay, signal);
	}
}
