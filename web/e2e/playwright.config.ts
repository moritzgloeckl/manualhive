import { existsSync } from 'node:fs';
import { defineConfig } from '@playwright/test';

// Use a pre-installed Chromium when the one matching this Playwright version
// is not installed (e.g. sandboxes with PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD).
const PREINSTALLED = '/opt/pw-browsers/chromium';
const executablePath =
	process.env.MANUALHIVE_E2E_CHROMIUM ||
	(!process.env.CI && existsSync(PREINSTALLED) ? PREINSTALLED : undefined);

export default defineConfig({
	testDir: '.',
	testMatch: '*.spec.ts',
	outputDir: './test-results',
	globalSetup: './global-setup.ts',
	globalTeardown: './global-teardown.ts',
	timeout: 90_000,
	expect: { timeout: 15_000 },
	fullyParallel: false,
	forbidOnly: !!process.env.CI,
	retries: 0,
	reporter: process.env.CI ? [['list'], ['github']] : 'list',
	use: {
		trace: 'off',
		screenshot: 'only-on-failure',
		// page.route() cannot see requests from pages a service worker
		// controls, and many specs stub API calls; pwa.spec.ts opts back in.
		serviceWorkers: 'block',
		launchOptions: executablePath ? { executablePath } : {}
	},
	projects: [
		{ name: 'desktop', use: { viewport: { width: 1440, height: 900 } } },
		{
			name: 'mobile',
			use: {
				viewport: { width: 390, height: 844 },
				isMobile: true,
				hasTouch: true,
				deviceScaleFactor: 3
			}
		}
	]
});
