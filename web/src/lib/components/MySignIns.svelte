<script lang="ts">
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { api, ApiError } from '#lib/api/index.ts';
	import type { LinkedIdentity, PasskeyInfo, SignInMethods } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { signInError } from '#lib/signin.ts';
	import {
		isCancelled,
		passkeysSupported,
		passkeysUsableHere,
		creationOptions,
		registrationJson
	} from '#lib/webauthn.ts';

	// The own passkeys and linked provider accounts (Your account). Reader
	// devices see neither: they cannot manage the account.

	let methods = $state<SignInMethods | null>(null);
	let keys = $state<PasskeyInfo[] | null>(null);
	let identities = $state<LinkedIdentity[] | null>(null);
	let loadError = $state('');
	let busy = $state(false);
	let error = $state('');
	let notice = $state('');

	let name = $state('');
	let readerDevice = $state(false);
	let nameError = $state('');

	let renaming = $state<number | null>(null);
	let newName = $state('');

	const usable = $derived(
		methods !== null && passkeysUsableHere(methods.passkey_origin, page.url.origin)
	);
	const provider = $derived(methods?.oidc?.name ?? null);

	const day = (ms: number) => new Date(ms).toLocaleDateString(undefined, { dateStyle: 'medium' });

	async function load() {
		loadError = '';
		try {
			const a = api();
			[methods, keys, identities] = await Promise.all([
				a.signInMethods(),
				a.myPasskeys(),
				a.myIdentities()
			]);
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e);
		}
	}

	onMount(() => {
		void load();
		if (page.url.searchParams.get('linked') === '1') notice = 'linked';
		const code = page.url.searchParams.get('sign_in_error');
		if (code !== null) error = signInError(code, provider ?? '');
	});

	/** Linking: a signed-in POST hands out the provider URL, then the browser goes there. */
	async function link() {
		error = notice = '';
		busy = true;
		try {
			const { url } = await api().oidcLink();
			window.location.assign(url);
		} catch (e) {
			busy = false;
			failed(e);
		}
	}

	function failed(e: unknown) {
		if (handleUnauthorized(e)) return;
		error =
			e instanceof ApiError && e.code === 'last_sign_in_method'
				? t.account.lastMethod
				: errorMessage(e);
	}

	async function add(e: SubmitEvent) {
		e.preventDefault();
		error = notice = '';
		nameError = '';
		const label = name.trim();
		if (!label) {
			nameError = t.account.passkeyNameRequired;
			document.getElementById('pk-name')?.focus();
			return;
		}
		busy = true;
		try {
			const a = api();
			const { ceremony, options } = await a.passkeyRegisterOptions(label, readerDevice);
			const cred = (await navigator.credentials.create({
				publicKey: creationOptions(options.publicKey)
			})) as PublicKeyCredential | null;
			if (!cred) throw new DOMException('no credential', 'NotAllowedError');
			await a.registerPasskey(ceremony, registrationJson(cred));
			name = '';
			readerDevice = false;
			notice = t.account.passkeyAdded;
			keys = await a.myPasskeys();
		} catch (err) {
			if (isCancelled(err)) error = t.account.passkeyCancelled;
			else failed(err);
		} finally {
			busy = false;
		}
	}

	async function rename(e: SubmitEvent, k: PasskeyInfo) {
		e.preventDefault();
		error = notice = '';
		busy = true;
		try {
			await api().renamePasskey(k.id, newName);
			renaming = null;
			keys = await api().myPasskeys();
			notice = t.app.saved;
		} catch (err) {
			failed(err);
		} finally {
			busy = false;
		}
	}

	async function remove(k: PasskeyInfo) {
		const text = k.reader_device ? t.account.passkeyDeleteReader : t.account.passkeyDeleteConfirm;
		if (!(await confirmDestructive(fmt(text, { name: k.name }), t.account.passkeyDelete))) return;
		error = notice = '';
		busy = true;
		try {
			await api().deletePasskey(k.id);
			keys = await api().myPasskeys();
		} catch (err) {
			failed(err);
		} finally {
			busy = false;
		}
	}

	async function unlink(i: LinkedIdentity) {
		const label = i.email ?? i.subject;
		if (
			!(await confirmDestructive(fmt(t.account.unlinkConfirm, { name: label }), t.account.unlink))
		)
			return;
		error = notice = '';
		busy = true;
		try {
			await api().unlinkIdentity(i.id);
			identities = await api().myIdentities();
		} catch (err) {
			failed(err);
		} finally {
			busy = false;
		}
	}
</script>

<section class="section" aria-labelledby="pk-h" data-testid="passkeys">
	<h2 id="pk-h">{t.account.passkeysTitle}</h2>
	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={load} />
	{:else if !methods || !keys || !identities}
		<StateMessage kind="loading" />
	{:else}
		<div class="card">
			<p class="muted">{t.account.passkeysIntro}</p>
			{#if error}<p class="alert" role="alert">{error}</p>{/if}
			{#if notice && notice !== 'linked'}<p class="notice" role="status">{notice}</p>{/if}
			{#if keys.length}
				<ul class="keys" data-testid="passkey-list">
					{#each keys as k (k.id)}
						<li class="key">
							<div class="who">
								<span class="row-title">
									{k.name}
									{#if k.reader_device}<span class="badge">
											{t.account.passkeyReaderBadge}
										</span>{/if}
								</span>
								<span class="row-sub">
									{fmt(t.account.passkeyCreated, { date: day(k.created_at) })} ·
									{k.last_used_at
										? fmt(t.account.passkeyUsed, { date: day(k.last_used_at) })
										: t.account.passkeyNeverUsed}
								</span>
							</div>
							<div class="controls">
								<button
									type="button"
									class="btn small"
									disabled={busy}
									aria-label={fmt(t.account.passkeyRenameLabel, { name: k.name })}
									onclick={() => {
										renaming = k.id;
										newName = k.name;
									}}
								>
									{t.account.passkeyRename}
								</button>
								<button
									type="button"
									class="btn small danger"
									disabled={busy}
									aria-label={fmt(t.account.passkeyDeleteLabel, { name: k.name })}
									onclick={() => remove(k)}
								>
									{t.account.passkeyDelete}
								</button>
							</div>
							{#if renaming === k.id}
								<form class="rename" onsubmit={(e) => rename(e, k)} novalidate>
									<TextField
										id="pk-rename-{k.id}"
										label={fmt(t.account.passkeyNewName, { name: k.name })}
										bind:value={newName}
										autocomplete="off"
									/>
									<div class="form-actions">
										<button type="submit" class="btn btn-primary" disabled={busy}>
											{t.app.save}
										</button>
										<button type="button" class="btn" onclick={() => (renaming = null)}>
											{t.app.cancel}
										</button>
									</div>
								</form>
							{/if}
						</li>
					{/each}
				</ul>
			{:else}
				<p class="muted">{t.account.passkeysEmpty}</p>
			{/if}

			{#if !methods.passkey_origin}
				<p class="muted">{t.account.passkeysNoAddress}</p>
			{:else if !passkeysSupported()}
				<p class="muted">{t.account.passkeysUnsupported}</p>
			{:else if !usable}
				<p class="muted">
					{fmt(t.account.passkeysUnavailable, { origin: methods.passkey_origin })}
				</p>
			{:else}
				<form class="add" onsubmit={add} novalidate data-testid="passkey-add">
					<TextField
						id="pk-name"
						label={t.account.passkeyName}
						help={t.account.passkeyNameHelp}
						bind:value={name}
						error={nameError}
						autocomplete="off"
					/>
					<label class="check">
						<input type="checkbox" bind:checked={readerDevice} aria-describedby="pk-reader-help" />
						<strong>{t.account.passkeyReaderDevice}</strong>
					</label>
					<p class="help muted" id="pk-reader-help">{t.account.passkeyReaderDeviceHelp}</p>
					<button type="submit" class="btn btn-primary" disabled={busy}>
						{busy ? t.account.passkeyAdding : t.account.passkeyAdd}
					</button>
				</form>
			{/if}
		</div>
	{/if}
</section>

{#if methods && identities && (provider || identities.length)}
	<section class="section" aria-labelledby="linked-h" data-testid="linked">
		<h2 id="linked-h">{t.account.linkedTitle}</h2>
		<div class="card">
			{#if provider}<p class="muted">{fmt(t.account.linkedIntro, { provider })}</p>{/if}
			{#if notice === 'linked'}
				<p class="notice" role="status">
					{fmt(t.account.linkedDone, { provider: provider ?? '' })}
				</p>
			{/if}
			{#if identities.length}
				<ul class="keys">
					{#each identities as i (i.id)}
						{@const label = i.email ?? i.subject}
						<li class="key">
							<div class="who">
								<span class="row-title">{label}</span>
								<span class="row-sub">
									{i.issuer} · {fmt(t.account.linkedAs, { date: day(i.created_at) })}
								</span>
							</div>
							<div class="controls">
								<button
									type="button"
									class="btn small danger"
									disabled={busy}
									aria-label={fmt(t.account.unlinkLabel, { name: label })}
									onclick={() => unlink(i)}
								>
									{t.account.unlink}
								</button>
							</div>
						</li>
					{/each}
				</ul>
			{:else}
				<p class="muted">{t.account.linkedEmpty}</p>
			{/if}
			{#if provider}
				<button type="button" class="btn" disabled={busy} onclick={link}>
					{fmt(t.account.link, { provider })}
				</button>
			{/if}
		</div>
	</section>
{/if}

<style>
	.keys {
		list-style: none;
		padding: 0;
		margin: 0 0 1rem;
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.key {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
		padding-bottom: 0.75rem;
		border-bottom: 1px solid var(--mh-line);
	}

	.who {
		display: flex;
		flex-direction: column;
		min-width: 0;
		overflow-wrap: anywhere;
	}

	.controls {
		display: flex;
		gap: 0.5rem;
		flex-wrap: wrap;
	}

	.rename {
		flex-basis: 100%;
	}

	.help {
		margin: 0 0 1rem;
		font-size: 0.9rem;
	}
</style>
