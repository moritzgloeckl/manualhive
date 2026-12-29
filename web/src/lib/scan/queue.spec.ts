import { describe, expect, it } from 'vitest';
import { serialQueue } from './queue';

const tick = () => new Promise((r) => setTimeout(r, 1));

describe('serialQueue', () => {
	it('never runs two tasks at once, in the order they were queued', async () => {
		const run = serialQueue();
		let active = 0;
		let most = 0;
		const order: number[] = [];
		const task = (n: number) => async () => {
			active++;
			most = Math.max(most, active);
			await tick();
			order.push(n);
			active--;
			return n;
		};
		// Two "selections" queued while the first is still running.
		const first = [1, 2, 3].map((n) => run(task(n)));
		await tick();
		const second = [4, 5].map((n) => run(task(n)));
		expect(await Promise.all([...first, ...second])).toEqual([1, 2, 3, 4, 5]);
		expect(order).toEqual([1, 2, 3, 4, 5]);
		expect(most).toBe(1);
	});

	it('keeps going after a task fails', async () => {
		const run = serialQueue();
		const failed = run(() => Promise.reject(new Error('cannot decode')));
		await expect(failed).rejects.toThrow('cannot decode');
		expect(await run(() => Promise.resolve('next'))).toBe('next');
	});
});
