import { readdirSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import type { Plugin } from 'vite';
import { defineConfig } from 'vitest/config';
import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';

const PDFJS_DIR = path.dirname(createRequire(import.meta.url).resolve('pdfjs-dist/package.json'));

/**
 * pdf.js data files served same-origin under `pdfjs/`: the Foxit
 * standard fonts (BSD-3-Clause, for PDFs that use non-embedded Symbol or
 * ZapfDingbats) and the CMaps (BSD-3-Clause, for CJK text), each with its
 * license file. The Liberation fonts pdfjs-dist also ships are left out
 * (GPLv2 with font exception: copyleft, outside ADR 0002); pdf.js then uses
 * system fonts for non-embedded Helvetica, as it does by default anyway.
 */
export function pdfjsDataFiles(): { file: string; source: string }[] {
	const pick = (dir: string, keep: (f: string) => boolean) =>
		readdirSync(path.join(PDFJS_DIR, dir))
			.filter(keep)
			.map((f) => ({ file: `pdfjs/${dir}/${f}`, source: path.join(PDFJS_DIR, dir, f) }));
	return [...pick('standard_fonts', (f) => !/liberation/i.test(f)), ...pick('cmaps', () => true)];
}

function pdfjsData(): Plugin {
	return {
		name: 'manualhive-pdfjs-data',
		applyToEnvironment: (env) => env.name === 'client',
		generateBundle() {
			for (const { file, source } of pdfjsDataFiles()) {
				this.emitFile({ type: 'asset', fileName: file, source: readFileSync(source) });
			}
		},
		configureServer(server) {
			const files = new Map(pdfjsDataFiles().map((f) => [`/${f.file}`, f.source]));
			server.middlewares.use((req, res, next) => {
				const source = files.get((req.url ?? '').split('?')[0]);
				if (!source) return next();
				res.setHeader('content-type', 'application/octet-stream');
				res.end(readFileSync(source));
			});
		}
	};
}

/**
 * `THIRD_PARTY_LICENSES.txt`: the licence texts of the npm packages whose
 * code is in the build, read from the bundle itself. The image and the
 * release tarball carry it under `licenses/web/`.
 */
function webLicenses(): Plugin {
	return {
		name: 'manualhive-web-licenses',
		applyToEnvironment: (env) => env.name === 'client',
		generateBundle(_, bundle) {
			// pdf.js's worker is copied as a file, so it is not among the modules.
			const dirs = new Set([PDFJS_DIR]);
			for (const chunk of Object.values(bundle)) {
				if (chunk.type !== 'chunk') continue;
				for (const id of Object.keys(chunk.modules)) {
					const m = /^\0?(.*\/node_modules\/(?:@[^/]+\/)?[^/]+)\//.exec(id);
					if (m) dirs.add(m[1]);
				}
			}
			const texts = [...dirs]
				.map((dir) => {
					const { name, version, license } = JSON.parse(
						readFileSync(path.join(dir, 'package.json'), 'utf8')
					) as { name: string; version: string; license: string };
					const files = readdirSync(dir).filter((f) => /^(licen[cs]e|copying|notice)/i.test(f));
					if (!files.length) this.error(`${name} ships no licence file`);
					const body = files.map((f) => readFileSync(path.join(dir, f), 'utf8').trim());
					return `${'='.repeat(80)}\n${name} ${version} (${license})\n${'='.repeat(80)}\n\n${body.join('\n\n')}\n`;
				})
				.sort();
			this.emitFile({
				type: 'asset',
				fileName: 'THIRD_PARTY_LICENSES.txt',
				source: `Third-party licences of the npm packages in Manual Hive's web UI.\nManual Hive itself is MIT licensed.\n\n${texts.join('\n')}`
			});
		}
	};
}

export default defineConfig({
	plugins: [
		pdfjsData(),
		webLicenses(),
		sveltekit({
			compilerOptions: {
				// Force runes mode for the project, except for libraries. Can be removed in svelte 6.
				runes: ({ filename }) =>
					filename.split(/[/\\]/).includes('node_modules') ? undefined : true
			},
			// SPA: the root page is prerendered as an empty shell (index.html, relative asset
			// paths so it works under a Home Assistant Ingress prefix). `200.html` is the
			// SvelteKit fallback (absolute paths); the Rust server serves index.html for
			// client routes instead and rewrites its relative paths for the route depth.
			adapter: adapter({ fallback: '200.html', strict: true }),
			paths: { relative: true }
		})
	],
	test: {
		expect: { requireAssertions: true },
		projects: [
			{
				extends: './vite.config.ts',
				test: {
					name: 'server',
					environment: 'node',
					include: ['src/**/*.{test,spec}.{js,ts}', 'sw/**/*.spec.js'],
					exclude: ['src/**/*.svelte.{test,spec}.{js,ts}']
				}
			}
		]
	}
});
