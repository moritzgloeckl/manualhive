import { spawn, type ChildProcess } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { binaryPath, REPO_DIR } from './paths';

export interface Server {
	/** e.g. `http://127.0.0.1:41234` (no trailing slash). */
	url: string;
	dataDir: string;
	stop(): Promise<void>;
}

/**
 * Starts the real `manualhive` binary on a free port with a fresh data
 * directory (or `dataDir`, e.g. one `manualhive restore` filled; it is
 * deleted on stop like a fresh one). Runs from the repository root so a dev
 * checkout's PDFium in `.deps/` is found.
 */
export async function startServer(
	opts: { env?: Record<string, string>; dataDir?: string } = {}
): Promise<Server> {
	const dataDir = opts.dataDir ?? mkdtempSync(path.join(tmpdir(), 'manualhive-e2e-data-'));
	const child = spawn(binaryPath(), ['serve'], {
		cwd: REPO_DIR,
		env: {
			...process.env,
			MANUALHIVE_DATA: dataDir,
			MANUALHIVE_PORT: '0',
			MANUALHIVE_BIND: '127.0.0.1',
			RUST_LOG: process.env.RUST_LOG ?? 'warn',
			...opts.env
		},
		stdio: ['ignore', 'pipe', 'pipe']
	});
	let log = '';
	child.stderr.on('data', (d: Buffer) => {
		log += d.toString();
	});
	const url = await new Promise<string>((resolve, reject) => {
		const timer = setTimeout(() => reject(new Error(`server did not start:\n${log}`)), 30_000);
		let out = '';
		child.stdout.on('data', (d: Buffer) => {
			out += d.toString();
			const m = /manualhive listening on (\S+)/.exec(out);
			if (m) {
				clearTimeout(timer);
				resolve(`http://${m[1]}`);
			}
		});
		child.once('exit', (code) => {
			clearTimeout(timer);
			reject(new Error(`server exited with ${code}:\n${log}`));
		});
	});
	return {
		url,
		dataDir,
		stop: () => stop(child, dataDir)
	};
}

async function stop(child: ChildProcess, dataDir: string) {
	if (child.exitCode === null) {
		const exited = new Promise((r) => child.once('exit', r));
		child.kill('SIGTERM');
		const timeout = new Promise((r) => setTimeout(r, 15_000));
		await Promise.race([exited, timeout]);
		if (child.exitCode === null) child.kill('SIGKILL');
	}
	rmSync(dataDir, { recursive: true, force: true });
}
