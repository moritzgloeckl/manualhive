import { describe, expect, it } from 'vitest';
import {
	becomesNeverRead,
	confirmRetype,
	guardedAccept,
	hasAiText,
	lookupAiText,
	warnAiTextLost
} from './retype';

const none = { pages: [], outlines: [], figures: [] };

describe('becomesNeverRead', () => {
	it('is a change to a receipt or warranty paper from another type', () => {
		expect(becomesNeverRead('manual', 'receipt')).toBe(true);
		expect(becomesNeverRead('other', 'warranty')).toBe(true);
		expect(becomesNeverRead(null, 'receipt')).toBe(true);
		expect(becomesNeverRead('receipt', 'warranty')).toBe(false);
		expect(becomesNeverRead('receipt', 'manual')).toBe(false);
		expect(becomesNeverRead('manual', 'quick_guide')).toBe(false);
	});
});

describe('warnAiTextLost (the edit dialog and the Inbox card)', () => {
	it('warns by default, before and while the lookup runs', () => {
		expect(warnAiTextLost('manual', 'receipt', null)).toBe(true);
	});
	it('keeps the warning when the document has AI text', () => {
		expect(warnAiTextLost('manual', 'warranty', true)).toBe(true);
	});
	it('hides it only once the lookup found no AI text', () => {
		expect(warnAiTextLost('manual', 'receipt', false)).toBe(false);
	});
	it('never warns for other types', () => {
		expect(warnAiTextLost('manual', 'service_manual', null)).toBe(false);
		expect(warnAiTextLost('receipt', 'warranty', null)).toBe(false);
	});
});

describe('lookupAiText', () => {
	it('finds AI page text, outlines and described figures', async () => {
		expect(await lookupAiText(() => Promise.resolve(none))).toBe(false);
		expect(hasAiText({ ...none, figures: [{ model: null }] } as never)).toBe(false);
		expect(hasAiText({ ...none, figures: [{ model: 'm' }] } as never)).toBe(true);
		expect(await lookupAiText(() => Promise.resolve({ ...none, pages: [{}] } as never))).toBe(true);
		expect(await lookupAiText(() => Promise.resolve({ ...none, outlines: [{}] } as never))).toBe(
			true
		);
	});
	it('says "not known" when the lookup fails, so the warning stays', async () => {
		const failed = await lookupAiText(() => Promise.reject(new Error('403')));
		expect(failed).toBeNull();
		expect(warnAiTextLost('manual', 'receipt', failed)).toBe(true);
	});
});

describe('confirmRetype (one-click filing from the Inbox)', () => {
	const never = () => {
		throw new Error('must not be called');
	};
	const answer = (v: boolean | null) => () => Promise.resolve(v);
	it('goes ahead for other types without a lookup or a question', async () => {
		expect(await confirmRetype('manual', 'quick_guide', never, never)).toBe(true);
		expect(await confirmRetype('receipt', 'warranty', never, never)).toBe(true);
	});
	it('goes ahead without a question when the document has no AI text', async () => {
		expect(await confirmRetype('manual', 'receipt', answer(false), never)).toBe(true);
	});
	it('asks when the document has AI text, and follows the answer', async () => {
		const yes = answer(true) as () => Promise<boolean>;
		const no = answer(false) as () => Promise<boolean>;
		expect(await confirmRetype('manual', 'receipt', answer(true), yes)).toBe(true);
		expect(await confirmRetype('manual', 'warranty', answer(true), no)).toBe(false);
	});
	it('asks when the lookup fails', async () => {
		let asked = false;
		const ok = await confirmRetype('other', 'receipt', answer(null), () => {
			asked = true;
			return Promise.resolve(false);
		});
		expect(asked).toBe(true);
		expect(ok).toBe(false);
	});
});

describe('guardedAccept (Inbox one-click filing)', () => {
	function flag() {
		let v = false;
		return { get: () => v, set: (x: boolean) => (v = x) };
	}

	it('ignores a second click while the lookup and question are pending', async () => {
		const busy = flag();
		let answer: (ok: boolean) => void = () => {};
		const confirm = () => new Promise<boolean>((r) => (answer = r));
		let runs = 0;
		const run = () => {
			runs++;
			return Promise.resolve();
		};
		const first = guardedAccept(busy, confirm, run);
		expect(busy.get()).toBe(true);
		expect(await guardedAccept(busy, confirm, run)).toBe(false);
		answer(true);
		expect(await first).toBe(true);
		expect(runs).toBe(1);
		expect(busy.get()).toBe(false);
	});

	it('clears the flag when the user cancels or the lookup fails', async () => {
		const busy = flag();
		let runs = 0;
		const run = () => {
			runs++;
			return Promise.resolve();
		};
		expect(await guardedAccept(busy, () => Promise.resolve(false), run)).toBe(false);
		expect(busy.get()).toBe(false);
		await expect(
			guardedAccept(busy, () => Promise.reject(new Error('offline')), run)
		).rejects.toThrow('offline');
		expect(busy.get()).toBe(false);
		expect(runs).toBe(0);
	});
});
