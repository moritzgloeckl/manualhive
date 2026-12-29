import { describe, expect, it } from 'vitest';
import type { DocumentStatus } from './api/types';
import { nextDelay, poll } from './poll';
import { isSettled, statusChanged, viewStatus } from './processing';

const B = { initial: 100, factor: 2, max: 1000 };

/** A sleep that records the waits and returns at once. */
function recorder() {
	const waits: number[] = [];
	return { waits, sleep: (ms: number) => (waits.push(ms), Promise.resolve()) };
}

describe('nextDelay', () => {
	it('grows by the factor up to the cap', () => {
		expect(nextDelay(100, B)).toBe(200);
		expect(nextDelay(600, B)).toBe(1000);
		expect(nextDelay(1000, B)).toBe(1000);
		expect(nextDelay(0, B)).toBe(100);
	});
});

describe('poll', () => {
	it('stops when done and backs off while nothing changes', async () => {
		const values = [1, 1, 1, 1, 2, 2, 3];
		let i = 0;
		const seen: number[] = [];
		const { waits, sleep } = recorder();
		const last = await poll<number>({
			fetch: () => Promise.resolve(values[i++]),
			done: (v) => v === 3,
			changed: (a, b) => a !== b,
			onUpdate: (v) => seen.push(v),
			backoff: B,
			sleep
		});
		expect(last).toBe(3);
		expect(seen).toEqual(values);
		// first, then unchanged ×3 (growing), change → reset, unchanged, done.
		expect(waits).toEqual([100, 200, 400, 800, 100, 200]);
	});

	it('retries failures with backoff, then gives up', async () => {
		let calls = 0;
		const { waits, sleep } = recorder();
		const ok = await poll<string>({
			fetch: () => {
				calls++;
				return calls < 3 ? Promise.reject(new Error('offline')) : Promise.resolve('ready');
			},
			done: () => true,
			onUpdate: () => {},
			backoff: B,
			sleep
		});
		expect(ok).toBe('ready');
		expect(waits).toEqual([100, 200]);

		await expect(
			poll({
				fetch: () => Promise.reject(new Error('down')),
				done: () => true,
				onUpdate: () => {},
				backoff: B,
				maxErrors: 3,
				sleep
			})
		).rejects.toThrow('down');
	});

	it('stops when aborted', async () => {
		const c = new AbortController();
		let calls = 0;
		const p = poll<number>({
			fetch: () => {
				calls++;
				if (calls === 2) c.abort();
				return Promise.resolve(calls);
			},
			done: () => false,
			onUpdate: () => {},
			signal: c.signal,
			backoff: { initial: 1, factor: 1, max: 1 }
		});
		await expect(p).rejects.toMatchObject({ name: 'AbortError' });
		expect(calls).toBe(2);
	});
});

const progress = (done = 0, running = 0, queued = 0, failed = 0) => ({
	done,
	running,
	queued,
	failed
});

function status(change: Partial<DocumentStatus>): DocumentStatus {
	return {
		document_id: 1,
		status: 'processing',
		error: null,
		page_count: 4,
		pages: 0,
		jobs: progress(),
		stages: {},
		pdfium_available: true,
		ocr_available: true,
		...change
	};
}

describe('viewStatus', () => {
	it('names the phase under way with page counts', () => {
		expect(viewStatus(status({ page_count: null })).phase).toBe('waiting');
		const reading = viewStatus(
			status({ stages: { prepare: progress(1), page_text: progress(2, 1, 1) } })
		);
		expect(reading).toMatchObject({ phase: 'reading', done: 2, total: 4 });
		expect(reading.fraction).toBeCloseTo(3 / 13);
		const ocr = viewStatus(
			status({
				stages: { prepare: progress(1), page_text: progress(4), ocr: progress(1, 1, 2) }
			})
		);
		expect(ocr).toMatchObject({ phase: 'ocr', done: 1, total: 4 });
		const analyzing = viewStatus(
			status({
				stages: {
					prepare: progress(1),
					page_text: progress(4),
					ocr: progress(4),
					analyze: progress(2, 0, 2)
				}
			})
		);
		expect(analyzing).toMatchObject({ phase: 'analyzing', done: 2, total: 4 });
		expect(analyzing.fraction).toBeCloseTo(11 / 13);
	});

	it('reports finished, failed and missing-engine states', () => {
		expect(viewStatus(status({ status: 'ready' }))).toMatchObject({ phase: 'ready', fraction: 1 });
		expect(viewStatus(status({ status: 'failed' })).phase).toBe('failed');
		expect(viewStatus(status({ pdfium_available: false })).phase).toBe('no_engine');
		expect(isSettled(status({ status: 'ready' }))).toBe(true);
		expect(isSettled(status({ status: 'pending' }))).toBe(false);
	});

	it('detects progress for the poll backoff', () => {
		const a = status({ jobs: progress(3, 1) });
		expect(statusChanged(a, status({ jobs: progress(3, 1) }))).toBe(false);
		expect(statusChanged(a, status({ jobs: progress(4, 1) }))).toBe(true);
		expect(statusChanged(a, status({ jobs: progress(3, 1), status: 'ready' }))).toBe(true);
	});
});
