<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api, ApiError } from '#lib/api/index.ts';
	import type { SessionResponse, SignInMethods } from '#lib/api/types.ts';
	import { claimOffline } from '#lib/offline.ts';
	import { errorMessage } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { safeNext, session } from '#lib/session.svelte.ts';
	import { signInError } from '#lib/signin.ts';
	import { assertionJson, isCancelled, passkeysUsableHere, requestOptions } from '#lib/webauthn.ts';

	let username = $state('');
	let password = $state('');
	let busy = $state(false);
	let passkeyBusy = $state(false);
	let error = $state('');
	let methods = $state<SignInMethods | null>(null);

	const next = $derived(safeNext(page.url.searchParams.get('next')));
	const provider = $derived(methods?.oidc?.name ?? '');
	const passkeys = $derived(
		methods !== null && passkeysUsableHere(methods.passkey_origin, page.url.origin)
	);

	onMount(async () => {
		try {
			methods = await api().signInMethods();
		} catch {
			methods = null;
		}
		const code = page.url.searchParams.get('sign_in_error');
		if (code !== null) error = signInError(code, provider);
	});

	async function finish(res: SessionResponse) {
		session.signedIn(res.user);
		// Offline copies of someone else on this browser go.
		await claimOffline(res.user.id);
		await goto(resolve('/') + next.slice(1), { replace: true });
	}

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		if (!username.trim() || !password) {
			error = t.login.missing;
			return;
		}
		busy = true;
		error = '';
		try {
			await finish(await api().login(username.trim(), password));
		} catch (err) {
			password = '';
			if (err instanceof ApiError && err.status === 401) error = t.login.wrong;
			else if (err instanceof ApiError && err.status === 429) error = t.login.throttled;
			else if (err instanceof ApiError && err.code === 'password_login_disabled')
				error = t.login.passwordAdminsOnly;
			else error = errorMessage(err);
		} finally {
			busy = false;
		}
	}

	async function withPasskey() {
		passkeyBusy = true;
		error = '';
		try {
			const a = api();
			const { ceremony, options } = await a.passkeyLoginOptions(username.trim() || undefined);
			const cred = (await navigator.credentials.get({
				publicKey: requestOptions(options.publicKey)
			})) as PublicKeyCredential | null;
			if (!cred) throw new DOMException('no credential', 'NotAllowedError');
			await finish(await a.passkeyLogin(ceremony, assertionJson(cred)));
		} catch (err) {
			if (isCancelled(err)) error = t.login.passkeyCancelled;
			else if (err instanceof ApiError && err.status === 401) error = t.login.passkeyRefused;
			else if (err instanceof ApiError && err.status === 429) error = t.login.throttled;
			else error = errorMessage(err);
		} finally {
			passkeyBusy = false;
		}
	}
</script>

<svelte:head>
	<title>{t.login.title} · {t.app.name}</title>
</svelte:head>

<div class="container narrow">
	<h1>{t.login.title}</h1>
	<p class="muted">{t.login.intro}</p>
	{#if error}
		<p class="alert" role="alert">{error}</p>
	{/if}
	{#if methods?.oidc || passkeys}
		<div class="card others" data-testid="sign-in-others">
			{#if methods?.oidc}
				<a
					class="btn btn-primary btn-block"
					href={api().oidcStartUrl(next)}
					data-sveltekit-reload
					data-testid="sign-in-provider"
				>
					{fmt(t.login.withProvider, { name: methods.oidc.name })}
				</a>
			{/if}
			{#if passkeys}
				<button
					type="button"
					class="btn btn-block"
					onclick={withPasskey}
					disabled={passkeyBusy}
					data-testid="sign-in-passkey"
				>
					{passkeyBusy ? t.login.passkeyBusy : t.login.withPasskey}
				</button>
			{/if}
		</div>
		<p class="or muted" aria-hidden="true">{t.login.or}</p>
	{/if}
	<form class="card" onsubmit={submit} novalidate>
		<div class="field">
			<label for="username">{t.login.username}</label>
			<input
				id="username"
				type="text"
				bind:value={username}
				autocomplete="username webauthn"
				autocapitalize="off"
				spellcheck="false"
			/>
		</div>
		<div class="field">
			<label for="password">{t.login.password}</label>
			<input id="password" type="password" bind:value={password} autocomplete="current-password" />
		</div>
		<button type="submit" class="btn btn-primary btn-block" disabled={busy}>
			{busy ? t.login.submitting : t.login.submit}
		</button>
	</form>
</div>

<style>
	.others {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.or {
		text-align: center;
		margin: 0.75rem 0;
	}
</style>
