<script lang="ts">
	import { onMount } from 'svelte';
	import { api, ApiError } from '#lib/api/index.ts';
	import { languageName } from '#lib/languages.ts';
	import MyNotifications from '#lib/components/MyNotifications.svelte';
	import MySignIns from '#lib/components/MySignIns.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';
	import { MIN_PASSWORD, passwordLength } from '#lib/validate.ts';

	let current = $state('');
	let next = $state('');
	let repeat = $state('');
	let submitted = $state(false);
	let wrong = $state(false);
	let busy = $state(false);
	let alert = $state('');
	let done = $state(false);

	const errors = $derived({
		current: wrong ? t.account.wrong : current ? '' : t.account.currentRequired,
		next: passwordLength(next) >= MIN_PASSWORD ? '' : t.account.tooShort,
		repeat: repeat === next ? '' : t.account.mismatch
	});
	const shown = (k: keyof typeof errors) => (submitted ? errors[k] : '');

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		submitted = true;
		done = false;
		alert = '';
		const first = (['current', 'next', 'repeat'] as const).find((k) => errors[k]);
		if (first) {
			document.getElementById(`pw-${first}`)?.focus();
			return;
		}
		busy = true;
		try {
			await api().changePassword(current, next);
			done = true;
			current = next = repeat = '';
			submitted = false;
		} catch (err) {
			if (handleUnauthorized(err)) return;
			if (err instanceof ApiError && err.code === 'wrong_password') {
				wrong = true;
				document.getElementById('pw-current')?.focus();
			} else {
				alert = errorMessage(err);
			}
		} finally {
			busy = false;
		}
	}

	const user = $derived(session.user);

	// "My language only".
	let household = $state<string[] | null>(null);
	let langError = $state('');
	let langBusy = $state(false);
	let langSaved = $state(false);

	onMount(async () => {
		try {
			household = (await api().languages()).languages;
		} catch (e) {
			if (!handleUnauthorized(e)) langError = errorMessage(e);
		}
	});

	async function setLanguage(value: string) {
		langBusy = true;
		langSaved = false;
		langError = '';
		try {
			session.user = await api().setPreferences({ language_only: value || null });
			langSaved = true;
		} catch (e) {
			if (!handleUnauthorized(e)) langError = errorMessage(e);
		} finally {
			langBusy = false;
		}
	}
</script>

<svelte:head>
	<title>{t.account.title} · {t.app.name}</title>
</svelte:head>

<div class="container narrow">
	<h1>{t.account.title}</h1>
	{#if user}
		<p class="muted">
			{fmt(t.account.signedInAs, {
				name: user.display_name ?? user.username,
				role: t.users.roles[user.role]
			})}
		</p>
	{/if}

	<section class="section" aria-labelledby="lang-h">
		<h2 id="lang-h">{t.account.languageTitle}</h2>
		<div class="card">
			{#if langError}<p class="alert" role="alert">{langError}</p>{/if}
			<div class="field">
				<label for="lang-only">{t.account.languageOnly}</label>
				<select
					id="lang-only"
					aria-describedby="lang-only-help"
					value={user?.language_only ?? ''}
					disabled={langBusy || !household}
					onchange={(e) => setLanguage(e.currentTarget.value)}
				>
					<option value="">{t.account.languageAll}</option>
					{#each household ?? [] as code (code)}
						<option value={code}>{languageName(code)}</option>
					{/each}
				</select>
				<p class="help" id="lang-only-help">{t.account.languageHelp}</p>
			</div>
			{#if langSaved}<p class="saved" role="status">{t.account.languageSaved}</p>{/if}
		</div>
	</section>

	<MyNotifications />

	{#if session.readerDevice}
		<p class="notice" data-testid="reader-device">{t.account.readerDevice}</p>
	{:else if !session.lan}
		<MySignIns />

		<section class="section" aria-labelledby="pw-h">
			<h2 id="pw-h">{t.account.passwordTitle}</h2>
			<form class="card" onsubmit={submit} novalidate>
				{#if alert}<p class="alert" role="alert">{alert}</p>{/if}
				{#if done}<p class="notice" role="status">{t.account.done}</p>{/if}
				<TextField
					id="pw-current"
					type="password"
					label={t.account.current}
					bind:value={current}
					error={shown('current')}
					autocomplete="current-password"
					oninput={() => (wrong = false)}
				/>
				<TextField
					id="pw-next"
					type="password"
					label={t.account.new}
					help={t.account.newHelp}
					bind:value={next}
					error={shown('next')}
					autocomplete="new-password"
				/>
				<TextField
					id="pw-repeat"
					type="password"
					label={t.account.repeat}
					bind:value={repeat}
					error={shown('repeat')}
					autocomplete="new-password"
				/>
				<button type="submit" class="btn btn-primary btn-block" disabled={busy}>
					{busy ? t.app.saving : t.account.submit}
				</button>
			</form>
		</section>
	{/if}
</div>

<style>
	.saved {
		margin: 0;
		font-size: 13.5px;
		color: var(--mh-ok);
	}
</style>
