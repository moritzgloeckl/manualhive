import prettier from 'eslint-config-prettier';
import path from 'node:path';
import js from '@eslint/js';
import svelte from 'eslint-plugin-svelte';
import { defineConfig, includeIgnoreFile } from 'eslint/config';
import globals from 'globals';
import ts from 'typescript-eslint';

const gitignorePath = path.resolve(import.meta.dirname, '.gitignore');

export default defineConfig(
	includeIgnoreFile(gitignorePath),
	// Stand-in packages (see package.json "overrides"), not app code.
	{ ignores: ['stubs/'] },
	js.configs.recommended,
	ts.configs.recommendedTypeChecked,
	svelte.configs.recommended,
	prettier,
	svelte.configs.prettier,
	{
		languageOptions: {
			parserOptions: { projectService: true },
			globals: { ...globals.browser, ...globals.node }
		},
		rules: {
			// typescript-eslint strongly recommend that you do not use the no-undef lint rule on TypeScript projects.
			// see: https://typescript-eslint.io/troubleshooting/faqs/eslint/#i-get-errors-from-the-no-undef-rule-about-global-variables-not-being-defined-even-though-there-are-no-typescript-errors
			'no-undef': 'off'
		}
	},
	{
		files: ['**/*.svelte', '**/*.svelte.ts', '**/*.svelte.js'],
		languageOptions: {
			parserOptions: {
				projectService: true,
				extraFileExtensions: ['.svelte'],
				parser: ts.parser
			}
		}
	},
	{
		// The service worker template: service-worker globals, and the names
		// scripts/build-sw.js prepends. Outside the TypeScript project (the DOM
		// typings would type `self` as a window), so no type-aware rules.
		files: ['sw/main.js'],
		extends: [ts.configs.disableTypeChecked],
		languageOptions: {
			globals: {
				...globals.serviceworker,
				VERSION: 'readonly',
				PRECACHE: 'readonly',
				route: 'readonly'
			}
		},
		rules: { 'no-undef': 'error', '@typescript-eslint/ban-ts-comment': 'off' }
	},
	{
		// Override or add rule settings here, such as:
		// 'svelte/button-has-type': 'error'
		rules: {
			// App links are built with resolve() inside small helpers that append the
			// viewer hash (`#page=N&search=Q`), which this rule cannot follow. Base-path
			// correctness is verified in a browser under an Ingress-style prefix
			// instead (e2e/ingress.spec.ts).
			'svelte/no-navigation-without-resolve': 'off'
		}
	}
);
