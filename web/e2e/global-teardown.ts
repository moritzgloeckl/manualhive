import { RESULTS_DIR, summarize } from './support/timing';

/** Prints the measured journey times (see journeys.spec.ts) as a table. */
export default function globalTeardown() {
	const md = summarize();
	if (md) console.log(`\n${md}\n(written to ${RESULTS_DIR}/journeys.md)`);
}
