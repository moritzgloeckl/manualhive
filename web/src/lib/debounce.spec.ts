import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { debouncedSearch } from './debounce';

/** A run() whose requests the test resolves by hand. */
function controllable() {
	const requests: { q: string; signal: AbortSignal; resolve: (v: string) => void }[] = [];
	const run = vi.fn(
		(q: string, signal: AbortSignal) =>
			new Promise<string>((resolve) => requests.push({ q, signal, resolve }))
	);
	return { requests, run };
}

describe('debouncedSearch', () => {
	beforeEach(() => {
		vi.useFakeTimers();
	});
	afterEach(() => {
		vi.useRealTimers();
	});

	it('searches once after typing pauses', async () => {
		const { requests, run } = controllable();
		const results: [string, string][] = [];
		const s = debouncedSearch(200, {
			run,
			onResult: (q, r) => results.push([q, r]),
			onError: () => {}
		});
		for (const q of ['d', 'de', 'des', 'desc', 'descale']) {
			s.update(q);
			vi.advanceTimersByTime(100);
		}
		expect(run).not.toHaveBeenCalled();
		vi.advanceTimersByTime(100);
		expect(run).toHaveBeenCalledTimes(1);
		expect(run.mock.calls[0][0]).toBe('descale');
		requests[0].resolve('page 2');
		await vi.runAllTimersAsync();
		expect(results).toEqual([['descale', 'page 2']]);
	});

	it('aborts the previous request and ignores its late result', async () => {
		const { requests, run } = controllable();
		const results: string[] = [];
		const s = debouncedSearch(200, {
			run,
			onResult: (_q, r) => results.push(r),
			onError: () => {}
		});
		s.update('E2');
		vi.advanceTimersByTime(200);
		s.update('E24');
		vi.advanceTimersByTime(200);
		expect(requests).toHaveLength(2);
		expect(requests[0].signal.aborted).toBe(true);
		expect(requests[1].signal.aborted).toBe(false);
		// The newer answer arrives first, the stale one later: only the newer counts.
		requests[1].resolve('E24 results');
		requests[0].resolve('E2 results');
		await vi.runAllTimersAsync();
		expect(results).toEqual(['E24 results']);
	});

	it('trims, clears on empty input and drops pending work', async () => {
		const { requests, run } = controllable();
		const onClear = vi.fn();
		const results: string[] = [];
		const s = debouncedSearch(200, {
			run,
			onResult: (_q, r) => results.push(r),
			onError: () => {},
			onClear
		});
		s.update('  filter ');
		vi.advanceTimersByTime(200);
		expect(run.mock.calls[0][0]).toBe('filter');
		s.update('   ');
		expect(onClear).toHaveBeenCalledTimes(1);
		expect(requests[0].signal.aborted).toBe(true);
		requests[0].resolve('late');
		await vi.runAllTimersAsync();
		expect(results).toEqual([]);
		expect(run).toHaveBeenCalledTimes(1);
	});

	it('flush searches immediately and reports errors of the newest request', async () => {
		const onStart = vi.fn();
		const errors: unknown[] = [];
		const s = debouncedSearch<string>(200, {
			run: () => Promise.reject(new Error('boom')),
			onStart,
			onResult: () => {},
			onError: (_q, e) => errors.push(e)
		});
		s.update('descale');
		s.flush();
		expect(onStart).toHaveBeenCalledWith('descale');
		await vi.runAllTimersAsync();
		expect(errors).toHaveLength(1);
		// The debounce timer was cancelled by flush: no second request.
		expect(onStart).toHaveBeenCalledTimes(1);
	});

	it('cancel stops everything', async () => {
		const { requests, run } = controllable();
		const results: string[] = [];
		const s = debouncedSearch(200, {
			run,
			onResult: (_q, r) => results.push(r),
			onError: () => {}
		});
		s.update('a');
		s.cancel();
		vi.advanceTimersByTime(500);
		expect(run).not.toHaveBeenCalled();
		s.flush('b');
		s.cancel();
		requests[0].resolve('b results');
		await vi.runAllTimersAsync();
		expect(results).toEqual([]);
	});
});
