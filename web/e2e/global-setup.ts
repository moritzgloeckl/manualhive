import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import {
	binaryPath,
	COVER_FIXTURES,
	EXTRA_FIXTURES,
	FIXTURES,
	NAMEPLATE_FIXTURES,
	REPO_DIR,
	WEB_DIR
} from './support/paths';
import { clearResults } from './support/timing';

function run(cmd: string, args: string[], cwd: string) {
	console.log(`e2e setup: ${cmd} ${args.join(' ')}`);
	execFileSync(cmd, args, { cwd, stdio: 'inherit' });
}

/**
 * Builds the web UI and the `manualhive` binary (which embeds it), and writes
 * the fixture PDFs with the Rust fixture generator.
 *
 * - MANUALHIVE_E2E_SKIP_BUILD=1 skips both builds (CI builds them first).
 * - MANUALHIVE_BIN points at a prebuilt binary (implies no cargo build).
 */
export default function globalSetup() {
	clearResults();
	const skip = process.env.MANUALHIVE_E2E_SKIP_BUILD === '1';
	if (!skip) {
		run('npm', ['run', 'build'], WEB_DIR);
		if (!process.env.MANUALHIVE_BIN) run('cargo', ['build', '--bin', 'manualhive'], REPO_DIR);
	}
	if (!existsSync(binaryPath())) {
		throw new Error(`manualhive binary not found at ${binaryPath()}`);
	}
	const dir = mkdtempSync(path.join(tmpdir(), 'manualhive-e2e-'));
	run(
		'cargo',
		['run', '--quiet', '-p', 'manualhive-ingest', '--example', 'e2e_fixture', '--', dir],
		REPO_DIR
	);
	for (const name of [...FIXTURES, ...EXTRA_FIXTURES, ...NAMEPLATE_FIXTURES, ...COVER_FIXTURES]) {
		if (!existsSync(path.join(dir, name))) throw new Error(`fixture ${name} was not written`);
	}
	// Environment set here is inherited by the test workers.
	process.env.MANUALHIVE_E2E_FIXTURES = dir;
}
