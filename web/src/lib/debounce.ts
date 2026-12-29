/** Callbacks of {@link debouncedSearch}. */
export interface SearchCallbacks<T> {
	/** Runs the search; `signal` is aborted when a newer query replaces it. */
	run: (q: string, signal: AbortSignal) => Promise<T>;
	/** A request for `q` starts (after the debounce delay). */
	onStart?: (q: string) => void;
	/** The newest request finished. Results of replaced requests never arrive. */
	onResult: (q: string, result: T) => void;
	onError: (q: string, error: unknown) => void;
	/** The query became empty: show the non-search view again. */
	onClear?: () => void;
}

export interface DebouncedSearch {
	/** The query changed (each keystroke). */
	update(q: string): void;
	/** Search the pending (or given) query now, e.g. on Enter. */
	flush(q?: string): void;
	/** Drop the pending timer and abort the running request. */
	cancel(): void;
}

/**
 * Search-as-you-type: waits `delay` ms after the last keystroke, aborts the
 * previous request when a new one starts and only reports the newest result,
 * so a slow old response can never overwrite a newer one.
 */
export function debouncedSearch<T>(delay: number, cb: SearchCallbacks<T>): DebouncedSearch {
	let timer: ReturnType<typeof setTimeout> | null = null;
	let controller: AbortController | null = null;
	let pending = '';
	let generation = 0;

	const clearTimer = () => {
		if (timer !== null) {
			clearTimeout(timer);
			timer = null;
		}
	};

	const abort = () => {
		controller?.abort();
		controller = null;
	};

	const start = (q: string) => {
		clearTimer();
		abort();
		const ctrl = new AbortController();
		controller = ctrl;
		const gen = ++generation;
		cb.onStart?.(q);
		cb.run(q, ctrl.signal).then(
			(result) => {
				if (gen === generation && !ctrl.signal.aborted) cb.onResult(q, result);
			},
			(error: unknown) => {
				if (gen === generation && !ctrl.signal.aborted) cb.onError(q, error);
			}
		);
	};

	return {
		update(q: string) {
			pending = q.trim();
			clearTimer();
			if (!pending) {
				abort();
				generation++;
				cb.onClear?.();
				return;
			}
			const q2 = pending;
			timer = setTimeout(() => start(q2), delay);
		},
		flush(q?: string) {
			if (q !== undefined) pending = q.trim();
			if (pending) start(pending);
		},
		cancel() {
			clearTimer();
			abort();
			generation++;
		}
	};
}
