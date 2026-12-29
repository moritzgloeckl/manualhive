<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { api, ApiError } from '#lib/api/index.ts';
	import { claimOffline } from '#lib/offline.ts';
	import { errorMessage } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';

	const MIN_PASSWORD = 8;
	const LANGS = Object.keys(t.languages) as (keyof typeof t.languages)[];

	function browserLanguage(): string | null {
		const l = (navigator.language || '').slice(0, 2).toLowerCase();
		return (LANGS as string[]).includes(l) ? l : null;
	}

	let step = $state<1 | 2>(1);
	let username = $state('');
	let displayName = $state('');
	let password = $state('');
	let confirm = $state('');
	const initial = new Set(['en', browserLanguage()].filter((l): l is string => l !== null));
	let languages = $state<string[]>([...initial]);
	let submitted = $state(false);
	let busy = $state(false);
	let serverError = $state('');
	let heading = $state<HTMLHeadingElement>();

	const errors = $derived({
		username: username.trim() ? '' : t.setup.usernameRequired,
		password: [...password].length >= MIN_PASSWORD ? '' : t.setup.passwordTooShort,
		confirm: confirm === password ? '' : t.setup.passwordMismatch
	});
	const accountValid = $derived(!errors.username && !errors.password && !errors.confirm);

	function next(e: SubmitEvent) {
		e.preventDefault();
		submitted = true;
		if (!accountValid) {
			const first = errors.username ? 'username' : errors.password ? 'password' : 'confirm';
			document.getElementById(first)?.focus();
			return;
		}
		serverError = '';
		step = 2;
		queueMicrotask(() => heading?.focus());
	}

	function back() {
		step = 1;
		queueMicrotask(() => heading?.focus());
	}

	async function finish(e: SubmitEvent) {
		e.preventDefault();
		if (!languages.length) {
			serverError = t.setup.languageRequired;
			return;
		}
		busy = true;
		serverError = '';
		try {
			const res = await api().setup({
				username: username.trim(),
				password,
				display_name: displayName.trim() || undefined,
				languages
			});
			session.signedIn(res.user);
			// Offline copies of someone else on this browser go.
			await claimOffline(res.user.id);
			await goto(resolve('/'));
		} catch (err) {
			if (err instanceof ApiError && err.code === 'setup_done') {
				session.needsSetup = false;
				session.signedOut();
				await goto(resolve('/login'));
				return;
			}
			serverError = errorMessage(err);
			// Account problems (e.g. a rejected username) are fixed on step 1.
			if (err instanceof ApiError && err.status === 400 && !/language/i.test(err.message)) {
				step = 1;
			}
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head>
	<title>{t.setup.title} · {t.app.name}</title>
</svelte:head>

<div class="container narrow">
	<h1>{t.setup.title}</h1>
	<p class="muted">{t.setup.intro}</p>

	<div class="card">
		<p class="step muted">{fmt(t.setup.step, { n: step, total: 2 })}</p>
		{#if serverError}
			<p class="alert" role="alert">{serverError}</p>
		{/if}

		{#if step === 1}
			<form onsubmit={next} novalidate>
				<h2 tabindex="-1" bind:this={heading}>{t.setup.accountTitle}</h2>
				<p class="muted">{t.setup.accountHelp}</p>
				<div class="field">
					<label for="username">{t.setup.username}</label>
					<input
						id="username"
						type="text"
						bind:value={username}
						autocomplete="username"
						autocapitalize="off"
						spellcheck="false"
						aria-invalid={submitted && !!errors.username}
						aria-describedby={submitted && errors.username ? 'username-error' : undefined}
					/>
					{#if submitted && errors.username}
						<span class="field-error" id="username-error">{errors.username}</span>
					{/if}
				</div>
				<div class="field">
					<label for="display-name">{t.setup.displayName}</label>
					<input id="display-name" type="text" bind:value={displayName} autocomplete="name" />
				</div>
				<div class="field">
					<label for="password">{t.setup.password}</label>
					<input
						id="password"
						type="password"
						bind:value={password}
						autocomplete="new-password"
						aria-invalid={submitted && !!errors.password}
						aria-describedby="password-help{submitted && errors.password ? ' password-error' : ''}"
					/>
					<span class="help" id="password-help">{t.setup.passwordHelp}</span>
					{#if submitted && errors.password}
						<span class="field-error" id="password-error">{errors.password}</span>
					{/if}
				</div>
				<div class="field">
					<label for="confirm">{t.setup.confirmPassword}</label>
					<input
						id="confirm"
						type="password"
						bind:value={confirm}
						autocomplete="new-password"
						aria-invalid={submitted && !!errors.confirm}
						aria-describedby={submitted && errors.confirm ? 'confirm-error' : undefined}
					/>
					{#if submitted && errors.confirm}
						<span class="field-error" id="confirm-error">{errors.confirm}</span>
					{/if}
				</div>
				<button type="submit" class="btn btn-primary btn-block">{t.setup.next}</button>
			</form>
		{:else}
			<form onsubmit={finish}>
				<h2 tabindex="-1" bind:this={heading}>{t.setup.languagesTitle}</h2>
				<fieldset>
					<legend class="muted">{t.setup.languagesHelp}</legend>
					<div class="langs">
						{#each LANGS as code (code)}
							<label class="lang">
								<input type="checkbox" value={code} bind:group={languages} />
								<span>{t.languages[code]}</span>
							</label>
						{/each}
					</div>
				</fieldset>
				<div class="actions">
					<button type="button" class="btn" onclick={back} disabled={busy}>{t.setup.back}</button>
					<button type="submit" class="btn btn-primary grow" disabled={busy}>
						{busy ? t.setup.finishing : t.setup.finish}
					</button>
				</div>
			</form>
		{/if}
	</div>
</div>

<style>
	.step {
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.05em;
		font-size: 0.85rem;
		margin-top: 0;
	}

	h2:focus {
		outline: none;
	}

	fieldset {
		border: none;
		margin: 0 0 1.25rem;
		padding: 0;
	}

	legend {
		margin-bottom: 0.75rem;
	}

	.langs {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(8rem, 1fr));
		gap: 0.5rem;
	}

	.lang {
		display: flex;
		align-items: center;
		gap: 0.6rem;
		min-height: var(--mh-tap);
		padding: 0 0.75rem;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-sm);
		cursor: pointer;
		background: var(--mh-surface);
	}

	.lang:has(input:checked) {
		border-color: var(--mh-text);
		background: var(--mh-honey-soft);
	}

	.lang input {
		width: 1.35rem;
		height: 1.35rem;
		accent-color: var(--mh-text);
	}

	.actions {
		display: flex;
		gap: 0.75rem;
	}

	.grow {
		flex: 1;
	}
</style>
