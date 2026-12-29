import { mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import type { TestInfo } from '@playwright/test';
import { WEB_DIR } from './paths';

/** Where measured journey times go (gitignored). */
export const RESULTS_DIR = path.join(WEB_DIR, 'e2e', 'results');

export interface JourneyTiming {
	journey: string;
	project: string;
	viewport: string;
	/** Wall-clock time of the whole journey, ms. */
	totalMs: number;
	/** Time of each step, ms, in order. */
	steps: { step: string; ms: number }[];
	at: string;
}

/**
 * Measures the steps of a user journey with wall-clock time. Times are
 * recorded (console, results/*.json, a summary table after the run), not
 * asserted against thresholds: they depend on the machine.
 */
export class Stopwatch {
	private readonly start = performance.now();
	private last = this.start;
	readonly steps: { step: string; ms: number }[] = [];

	constructor(
		private readonly journey: string,
		private readonly info: TestInfo
	) {}

	/** Ends the current step (started at the previous `lap` or construction). */
	lap(step: string): void {
		const now = performance.now();
		this.steps.push({ step, ms: Math.round(now - this.last) });
		this.last = now;
	}

	/** Records the journey: console line, JSON file and a test annotation. */
	done(): JourneyTiming {
		const vp = this.info.project.use.viewport;
		const timing: JourneyTiming = {
			journey: this.journey,
			project: this.info.project.name,
			viewport: vp ? `${vp.width}x${vp.height}` : 'default',
			totalMs: Math.round(performance.now() - this.start),
			steps: this.steps,
			at: new Date().toISOString()
		};
		mkdirSync(RESULTS_DIR, { recursive: true });
		const slug = `${timing.journey}-${timing.project}`.replace(/[^a-z0-9]+/gi, '-').toLowerCase();
		writeFileSync(path.join(RESULTS_DIR, `${slug}.json`), JSON.stringify(timing, null, 2) + '\n');
		const steps = timing.steps.map((s) => `${s.step} ${s.ms} ms`).join(', ');
		console.log(
			`journey "${timing.journey}" @ ${timing.viewport}: ${timing.totalMs} ms (${steps})`
		);
		this.info.annotations.push({
			type: 'journey-time',
			description: `${timing.totalMs} ms`
		});
		return timing;
	}
}

/** Removes results of an earlier run (global setup). */
export function clearResults(): void {
	rmSync(RESULTS_DIR, { recursive: true, force: true });
}

/** Writes results/journeys.md from the JSON files and returns it (global teardown). */
export function summarize(): string | null {
	let files: string[];
	try {
		files = readdirSync(RESULTS_DIR).filter((f) => f.endsWith('.json'));
	} catch {
		return null;
	}
	if (!files.length) return null;
	const rows = files
		.map((f) => JSON.parse(readFileSync(path.join(RESULTS_DIR, f), 'utf8')) as JourneyTiming)
		.sort((a, b) => a.journey.localeCompare(b.journey) || a.viewport.localeCompare(b.viewport));
	const lines = [
		'# Journey times',
		'',
		'| Journey | Viewport | Total | Steps |',
		'| --- | --- | ---: | --- |',
		...rows.map(
			(r) =>
				`| ${r.journey} | ${r.viewport} | ${(r.totalMs / 1000).toFixed(2)} s | ${r.steps
					.map((s) => `${s.step}: ${(s.ms / 1000).toFixed(2)} s`)
					.join('; ')} |`
		),
		''
	];
	const md = lines.join('\n');
	writeFileSync(path.join(RESULTS_DIR, 'journeys.md'), md);
	return md;
}
