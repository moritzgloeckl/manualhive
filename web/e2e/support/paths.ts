import { fileURLToPath } from 'node:url';
import path from 'node:path';

export const WEB_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
export const REPO_DIR = path.resolve(WEB_DIR, '..');

/** The server binary (built by global setup unless MANUALHIVE_BIN is given). */
export function binaryPath(): string {
	return process.env.MANUALHIVE_BIN || path.join(REPO_DIR, 'target', 'debug', 'manualhive');
}

/** The fixture PDFs global setup writes (see crates/ingest/examples/e2e_fixture.rs). */
export const FIXTURES = [
	'dishwasher-manual.pdf',
	'washing-machine-manual.pdf',
	'coffee-machine-manual.pdf'
] as const;

/** Fixtures not part of the household library journeys (languages). */
export const EXTRA_FIXTURES = ['kettle-manual.pdf', 'codes/washer-display-codes.pdf'] as const;

/** Nameplate photos (gallery import). */
export const NAMEPLATE_FIXTURES = [
	'bosch-nameplate.jpg',
	'miele-nameplate.jpg',
	'siemens-nameplate.jpg',
	'samsung-nameplate.jpg',
	'aeg-nameplate.jpg'
] as const;

/** A photographed manual cover (drawer purge). */
export const COVER_FIXTURES = ['bosch-cover.jpg'] as const;

export type FixtureName =
	| (typeof FIXTURES)[number]
	| (typeof EXTRA_FIXTURES)[number]
	| (typeof NAMEPLATE_FIXTURES)[number]
	| (typeof COVER_FIXTURES)[number];

/** Path of a fixture file written by global setup (default: the dishwasher manual). */
export function fixturePdf(name: FixtureName = 'dishwasher-manual.pdf'): string {
	const dir = process.env.MANUALHIVE_E2E_FIXTURES;
	if (!dir) throw new Error('MANUALHIVE_E2E_FIXTURES is not set (global setup did not run)');
	return path.join(dir, name);
}
